//! Daily-driver composer assists on [`DesktopAppState`]: the `/` and `@` popovers, mention chips,
//! skills (`Query::SkillsList`, cached per project, local fallback), the context meter with
//! `/compact` and S21 handoff, the dossier's branch / worktree choice, and the thread directory
//! openers. Pure matching lives in [`super::composer_assist`].

use super::composer_assist::{
    ComposerMention, ContextMeter, MentionCandidate, SlashAction, SlashCandidate,
    WORKSPACE_SCAN_LIMIT, compose_with_mentions, discover_local_skills, file_mention,
    file_mention_candidates, kb_mention_candidates, mention_query, scan_workspace_files,
    slash_candidates, slash_query, wrap_selection,
};
use super::*;
use ut_protocol::api::Query;
use ut_protocol::api::views::{SkillsListReply, WorkdirView};

/// Which composer the `/` and `@` popovers act on: the route's one visible composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssistTarget {
    /// The thread / `主对话` composer (`DesktopAppState::composer`).
    Lane,
    /// The dossier's floating `派活开线程` composer.
    Dossier,
}

/// `(current branch, local branches)` of a project's local directory.
pub type GitBranches = (Option<String>, Vec<String>);

#[derive(Debug, Clone, Default)]
struct DossierDraft {
    text: String,
    mentions: Vec<ComposerMention>,
    worktree: bool,
    branch: Option<String>,
    mode: DossierComposerMode,
}

/// Composer-assist state. In memory only, reset with the rest of the per-hub UI state.
#[derive(Debug, Clone, Default)]
pub struct ComposerAssistState {
    pub slash_selected: usize,
    /// Opened with the composer's `/` button over a draft that is not a bare `/word`.
    pub slash_forced: bool,
    /// `Esc` closed the popover for exactly this draft; typing reopens it.
    slash_dismissed: Option<String>,
    pub mention_selected: usize,
    mention_dismissed: Option<String>,
    /// Chips of the active lane's composer.
    pub mentions: Vec<ComposerMention>,
    lane_mentions: BTreeMap<LaneId, Vec<ComposerMention>>,
    pub dossier_mentions: Vec<ComposerMention>,
    /// Relative file lists keyed by the scanned root.
    pub workspace_files: BTreeMap<PathBuf, Vec<String>>,
    pub mention_kb_query: String,
    pub mention_kb_hits: Vec<KbHitView>,
    pub mention_kb_source: String,
    pub mention_kb_loading: bool,
    /// `Query::SkillsList` replies keyed by project (`None` = no project).
    pub skills: BTreeMap<Option<ProjectId>, SkillsListReply>,
    pub skills_loading: bool,
    /// Set when the hub could not answer and the list came from this machine instead.
    pub skills_error: Option<String>,
    pub skills_filter: String,
    pub context_popover_open: bool,
    pub compacting: bool,
    /// The dossier composer's draft and IME state.
    dossier_owner: Option<ProjectId>,
    dossier_drafts: BTreeMap<ProjectId, DossierDraft>,
    pub dossier_draft: String,
    pub dossier_composing: bool,
    /// `独立 worktree` and the branch picked for the next thread spawned from the dossier.
    pub dossier_worktree: bool,
    pub dossier_branch: Option<String>,
    pub dossier_branches: BTreeMap<ProjectId, GitBranches>,
}

/// `⎇ feat/x · worktree`, `⎇ main`, `⎇ 独立 worktree`; `None` when the thread names neither.
pub fn workdir_pill_label(w: &WorkdirView) -> Option<String> {
    let branch = w.branch.as_deref().map(str::trim).filter(|b| !b.is_empty());
    match (branch, w.worktree) {
        (Some(b), true) => Some(format!("⎇ {b} · worktree")),
        (Some(b), false) => Some(format!("⎇ {b}")),
        (None, true) => Some("⎇ 独立 worktree".to_owned()),
        (None, false) => None,
    }
}

impl DesktopAppState {
    // ---------------------------------------------------------------- Target composer

    pub fn assist_target(&self) -> AssistTarget {
        match self.route {
            DesktopRoute::Project {
                mode: ProjectMode::Dossier,
                ..
            } => AssistTarget::Dossier,
            _ => AssistTarget::Lane,
        }
    }

    pub fn assist_draft(&self) -> &str {
        match self.assist_target() {
            AssistTarget::Lane => &self.composer.draft,
            AssistTarget::Dossier => &self.assist.dossier_draft,
        }
    }

    fn set_assist_draft(&mut self, text: String) {
        match self.assist_target() {
            AssistTarget::Lane => self.composer.set_draft(text),
            AssistTarget::Dossier => self.assist.dossier_draft = text,
        }
        self.on_assist_draft_changed();
    }

    /// IME composition is under way in the target composer: popover keys stand down.
    pub fn assist_composing(&self) -> bool {
        match self.assist_target() {
            AssistTarget::Lane => self.composer.composing,
            AssistTarget::Dossier => self.assist.dossier_composing,
        }
    }

    /// The lane composer's draft changed (typing): keeps the popovers in step.
    pub fn set_composer_draft(&mut self, text: String) {
        self.composer.set_draft(text);
        if self.assist_target() == AssistTarget::Lane {
            self.on_assist_draft_changed();
        }
    }

    pub(super) fn switch_dossier_draft(&mut self, project: &ProjectId) {
        let a = &mut self.assist;
        if a.dossier_owner.as_ref() == Some(project) {
            return;
        }
        if let Some(previous) = a.dossier_owner.replace(project.clone()) {
            a.dossier_drafts.insert(
                previous,
                DossierDraft {
                    text: std::mem::take(&mut a.dossier_draft),
                    mentions: std::mem::take(&mut a.dossier_mentions),
                    branch: a.dossier_branch.take(),
                    worktree: a.dossier_worktree,
                    mode: self.dossier_composer_mode,
                },
            );
        }
        let draft = a.dossier_drafts.remove(project).unwrap_or_default();
        a.dossier_draft = draft.text;
        a.dossier_mentions = draft.mentions;
        a.dossier_branch = draft.branch;
        a.dossier_worktree = draft.worktree;
        self.dossier_composer_mode = draft.mode;
        a.dossier_composing = false;
        a.slash_forced = false;
        a.slash_dismissed = None;
        a.mention_dismissed = None;
        a.slash_selected = 0;
        a.mention_selected = 0;
    }

    pub fn set_dossier_draft(&mut self, text: String) {
        self.assist.dossier_draft = text;
        if self.assist_target() == AssistTarget::Dossier {
            self.on_assist_draft_changed();
        }
    }

    pub fn set_dossier_composition(&mut self, composing: bool) {
        self.assist.dossier_composing = composing;
    }

    fn on_assist_draft_changed(&mut self) {
        self.assist.slash_selected = 0;
        self.assist.mention_selected = 0;
        let draft = self.assist_draft().to_owned();
        if self
            .assist
            .slash_dismissed
            .as_ref()
            .is_some_and(|d| d != &draft)
        {
            self.assist.slash_dismissed = None;
        }
        if self
            .assist
            .mention_dismissed
            .as_ref()
            .is_some_and(|d| d != &draft)
        {
            self.assist.mention_dismissed = None;
        }
        if slash_query(&draft).is_some() {
            self.assist.slash_forced = false;
        }
        if let Some((_, q)) = mention_query(&draft) {
            let q = q.to_owned();
            self.ensure_workspace_scanned();
            self.search_mention_kb(&q);
        }
    }

    // ---------------------------------------------------------------- `/` popover

    /// The `/` popover's query while it is open.
    pub fn slash_popover_query(&self) -> Option<String> {
        let draft = self.assist_draft();
        if self.assist.slash_dismissed.as_deref() == Some(draft) {
            return None;
        }
        match slash_query(draft) {
            Some(q) => Some(q.to_owned()),
            None => self.assist.slash_forced.then(String::new),
        }
    }

    pub fn slash_popover_open(&self) -> bool {
        self.slash_popover_query().is_some()
    }

    /// Commands the active thread's agent announced (`available_commands_update`).
    pub fn active_agent_commands(&self) -> Vec<String> {
        if self.assist_target() == AssistTarget::Dossier {
            return Vec::new();
        }
        self.active_thread()
            .map(|t| t.available_commands.clone())
            .unwrap_or_default()
    }

    /// Rows of the open `/` popover (empty when closed).
    pub fn slash_popover_candidates(&self) -> Vec<SlashCandidate> {
        let Some(q) = self.slash_popover_query() else {
            return Vec::new();
        };
        let skills = self
            .active_skills()
            .map(|r| r.skills.clone())
            .unwrap_or_default();
        slash_candidates(
            &q,
            &self.active_agent_commands(),
            &skills,
            self.assist_target() == AssistTarget::Lane,
        )
    }

    pub fn slash_selected_index(&self) -> usize {
        let n = self.slash_popover_candidates().len();
        self.assist.slash_selected.min(n.saturating_sub(1))
    }

    /// `↑` / `↓` in the `/` popover; ignored mid-IME.
    pub fn move_slash_selection(&mut self, delta: isize) -> bool {
        if self.assist_composing() || !self.slash_popover_open() {
            return false;
        }
        let n = self.slash_popover_candidates().len();
        self.assist.slash_selected = wrap_selection(self.assist.slash_selected, delta, n);
        true
    }

    /// `Enter` / `Tab` on the highlighted `/` row; ignored mid-IME.
    pub fn confirm_slash_selection(&mut self) -> bool {
        if self.assist_composing() {
            return false;
        }
        let cands = self.slash_popover_candidates();
        let Some(c) = cands.get(self.slash_selected_index()).cloned() else {
            return false;
        };
        self.apply_slash_candidate(&c);
        true
    }

    /// Runs a session control, or puts `/<name> ` in the draft.
    pub fn apply_slash_candidate(&mut self, cand: &SlashCandidate) {
        let draft = self.assist_draft().to_owned();
        let rest = if slash_query(&draft).is_some() {
            String::new()
        } else {
            draft.trim().to_owned()
        };
        self.assist.slash_forced = false;
        self.assist.slash_dismissed = None;
        match &cand.action {
            SlashAction::Insert(name) => {
                let text = if rest.is_empty() {
                    format!("/{name} ")
                } else {
                    format!("/{name} {rest}")
                };
                self.set_assist_draft(text);
            }
            action => {
                self.set_assist_draft(rest);
                match action {
                    SlashAction::Compact => {
                        self.compact_active_thread(None);
                    }
                    SlashAction::Handoff => {
                        self.handoff_active_thread(None);
                    }
                    SlashAction::Stop => self.stop_active_run(),
                    SlashAction::New => self.new_thread_from_slash(),
                    SlashAction::Insert(_) => {}
                }
            }
        }
    }

    /// The composer's `/` button: opens the popover (or closes it).
    pub fn toggle_slash_popover(&mut self) {
        if self.slash_popover_open() {
            self.dismiss_slash_popover();
            return;
        }
        self.assist.slash_dismissed = None;
        if self.assist_draft().trim().is_empty() {
            self.set_assist_draft("/".to_owned());
        } else {
            self.assist.slash_forced = true;
            self.assist.slash_selected = 0;
        }
        self.ensure_skills_loaded();
    }

    fn dismiss_slash_popover(&mut self) {
        self.assist.slash_forced = false;
        self.assist.slash_dismissed = Some(self.assist_draft().to_owned());
    }

    /// `/new`: a fresh thread in the current project.
    fn new_thread_from_slash(&mut self) {
        if self.active_project_id().is_none() {
            self.push_toast(
                "主对话不属于项目：请在项目里用 /new 开线程",
                ToastTone::Neutral,
            );
            return;
        }
        let _ = self.create_thread_in_active_project(Some("新线程".to_owned()));
    }

    // ---------------------------------------------------------------- `@` popover

    pub fn mention_popover_query(&self) -> Option<String> {
        let draft = self.assist_draft();
        if self.assist.mention_dismissed.as_deref() == Some(draft) {
            return None;
        }
        mention_query(draft).map(|(_, q)| q.to_owned())
    }

    pub fn mention_popover_open(&self) -> bool {
        self.mention_popover_query().is_some()
    }

    /// The directory `@` files are picked from: the context's first local directory.
    pub fn workspace_root(&self) -> Option<PathBuf> {
        self.artifact_bases().into_iter().next()
    }

    fn ensure_workspace_scanned(&mut self) {
        if let Some(root) = self.workspace_root()
            && !self.assist.workspace_files.contains_key(&root)
        {
            let files = scan_workspace_files(&root, WORKSPACE_SCAN_LIMIT);
            self.assist.workspace_files.insert(root, files);
        }
    }

    /// Re-scans the workspace (files the agent just wrote).
    pub fn refresh_workspace_files(&mut self) {
        if let Some(root) = self.workspace_root() {
            self.assist.workspace_files.remove(&root);
        }
        self.ensure_workspace_scanned();
    }

    fn search_mention_kb(&mut self, query: &str) {
        let q = query.trim().to_owned();
        if q == self.assist.mention_kb_query {
            return;
        }
        self.assist.mention_kb_query = q.clone();
        self.assist.mention_kb_hits.clear();
        self.assist.mention_kb_loading = false;
        if q.chars().count() < KB_SEARCH_MIN_CHARS
            || !self.session.connection.state().is_connected()
        {
            return;
        }
        self.assist.mention_kb_loading = true;
        if self
            .session
            .query(Query::KbSearch {
                query: q,
                domain: None,
                limit: Some(8),
            })
            .is_err()
        {
            self.assist.mention_kb_loading = false;
            return;
        }
        self.ingest_view_replies();
    }

    /// A `KbSearch` reply for the `@` popover's query.
    pub(crate) fn apply_mention_kb_reply(&mut self, query: &str, reply: &KbSearchReply) {
        if query == self.assist.mention_kb_query {
            self.assist.mention_kb_hits = reply.hits.clone();
            self.assist.mention_kb_source = reply.source.clone();
            self.assist.mention_kb_loading = false;
        }
    }

    /// Rows of the open `@` popover: workspace files, then (2+ chars) knowledge-base hits.
    pub fn mention_popover_candidates(&self) -> Vec<MentionCandidate> {
        let Some(q) = self.mention_popover_query() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(root) = self.workspace_root()
            && let Some(files) = self.assist.workspace_files.get(&root)
        {
            out.extend(file_mention_candidates(&q, &root, files));
        }
        if q.trim().chars().count() >= KB_SEARCH_MIN_CHARS
            && q.trim() == self.assist.mention_kb_query
        {
            out.extend(kb_mention_candidates(
                &self.assist.mention_kb_hits,
                &self.assist.mention_kb_source,
            ));
        }
        let taken: BTreeSet<String> = self
            .active_mentions()
            .iter()
            .map(ComposerMention::key)
            .collect();
        out.retain(|c| !taken.contains(&c.mention.key()));
        out
    }

    pub fn mention_selected_index(&self) -> usize {
        let n = self.mention_popover_candidates().len();
        self.assist.mention_selected.min(n.saturating_sub(1))
    }

    pub fn move_mention_selection(&mut self, delta: isize) -> bool {
        if self.assist_composing() || !self.mention_popover_open() {
            return false;
        }
        let n = self.mention_popover_candidates().len();
        self.assist.mention_selected = wrap_selection(self.assist.mention_selected, delta, n);
        true
    }

    pub fn confirm_mention_selection(&mut self) -> bool {
        if self.assist_composing() {
            return false;
        }
        let cands = self.mention_popover_candidates();
        let Some(c) = cands.get(self.mention_selected_index()).cloned() else {
            return false;
        };
        self.apply_mention_candidate(c.mention);
        true
    }

    /// Drops the trailing `@query` from the draft and adds the chip.
    pub fn apply_mention_candidate(&mut self, mention: ComposerMention) {
        let draft = self.assist_draft().to_owned();
        if let Some((at, _)) = mention_query(&draft) {
            self.set_assist_draft(draft[..at].to_owned());
        }
        self.assist.mention_dismissed = None;
        self.push_mention(mention);
    }

    /// The composer's `@` button: starts an `@` token (or closes the popover).
    pub fn toggle_mention_popover(&mut self) {
        if self.mention_popover_open() {
            self.assist.mention_dismissed = Some(self.assist_draft().to_owned());
            return;
        }
        let draft = self.assist_draft().to_owned();
        let next = if draft.is_empty() || draft.ends_with(char::is_whitespace) {
            format!("{draft}@")
        } else {
            format!("{draft} @")
        };
        self.assist.mention_dismissed = None;
        self.set_assist_draft(next);
        self.ensure_workspace_scanned();
    }

    /// `Esc`: closes whichever popover is open. `true` when one was.
    pub fn dismiss_assist_popovers(&mut self) -> bool {
        let mut closed = false;
        if self.context_popover_open() {
            self.assist.context_popover_open = false;
            closed = true;
        }
        if self.slash_popover_open() {
            self.dismiss_slash_popover();
            closed = true;
        }
        if self.mention_popover_open() {
            self.assist.mention_dismissed = Some(self.assist_draft().to_owned());
            closed = true;
        }
        closed
    }

    pub fn active_mentions(&self) -> &[ComposerMention] {
        match self.assist_target() {
            AssistTarget::Lane => &self.assist.mentions,
            AssistTarget::Dossier => &self.assist.dossier_mentions,
        }
    }

    fn active_mentions_mut(&mut self) -> &mut Vec<ComposerMention> {
        match self.assist_target() {
            AssistTarget::Lane => &mut self.assist.mentions,
            AssistTarget::Dossier => &mut self.assist.dossier_mentions,
        }
    }

    fn push_mention(&mut self, mention: ComposerMention) -> bool {
        let key = mention.key();
        let list = self.active_mentions_mut();
        if list.iter().any(|m| m.key() == key) {
            return false;
        }
        list.push(mention);
        true
    }

    pub fn remove_composer_mention(&mut self, idx: usize) {
        let list = self.active_mentions_mut();
        if idx < list.len() {
            list.remove(idx);
        }
    }

    /// `@` on a `活页` file row: the file becomes a chip in the visible composer.
    pub fn mention_file(&mut self, path: &str) -> bool {
        let p = Path::new(path);
        if !p.is_absolute() || !p.is_file() {
            self.push_toast(format!("本机找不到文件：{path}"), ToastTone::Danger);
            return false;
        }
        let base = self
            .active_thread()
            .filter(|_| self.assist_target() == AssistTarget::Lane)
            .and_then(|t| t.workdir.as_ref())
            .map(|w| PathBuf::from(&w.path))
            .filter(|b| p.starts_with(b))
            .or_else(|| self.workspace_root().filter(|r| p.starts_with(r)));
        let mention = file_mention(p, base.as_deref());
        let label = mention.chip_label();
        self.push_mention(mention);
        self.push_toast(format!("已引用 {label}"), ToastTone::Positive);
        true
    }

    /// The lane composer can send: text, attachments, or chips (never mid-IME).
    pub fn composer_can_submit(&self) -> bool {
        self.composer.can_submit() || (!self.composer.composing && !self.assist.mentions.is_empty())
    }

    /// Prepends the chips to the draft before a send; returns what to put back if it fails.
    pub(crate) fn take_mentions_into_draft(&mut self) -> Option<(String, Vec<ComposerMention>)> {
        if self.assist.mentions.is_empty() || self.composer.composing {
            return None;
        }
        let original = self.composer.draft.clone();
        let mentions = std::mem::take(&mut self.assist.mentions);
        self.composer
            .set_draft(compose_with_mentions(&original, &mentions));
        Some((original, mentions))
    }

    /// A send that failed on the spot put the composed text back: show the chips again instead.
    pub(crate) fn restore_mentions_after_failed_send(
        &mut self,
        lane: &LaneId,
        saved: (String, Vec<ComposerMention>),
    ) {
        let (original, mentions) = saved;
        if &self.active_lane != lane {
            return;
        }
        let composed = compose_with_mentions(&original, &mentions);
        if self.composer.draft.trim() == composed.trim() {
            self.composer.set_draft(original.clone());
            self.session.store.set_draft(lane.clone(), original);
            self.assist.mentions = mentions;
        } else if self.composer.draft.is_empty() && self.assist.mentions.is_empty() {
            self.composer.set_draft(original);
            self.assist.mentions = mentions;
        }
    }

    /// The dossier draft with its chips, cleared for the next one.
    pub fn take_dossier_submission(&mut self) -> Option<String> {
        if self.assist.dossier_composing
            || !matches!(&self.route, DesktopRoute::Project { project_id, mode: ProjectMode::Dossier }
                if self.assist.dossier_owner.as_ref() == Some(project_id))
        {
            return None;
        }
        let text = compose_with_mentions(&self.assist.dossier_draft, &self.assist.dossier_mentions);
        if text.trim().is_empty() {
            return None;
        }
        self.assist.dossier_draft.clear();
        self.assist.dossier_mentions.clear();
        self.assist.slash_dismissed = None;
        self.assist.mention_dismissed = None;
        Some(text.trim().to_owned())
    }

    pub(crate) fn save_lane_mentions(&mut self) {
        let lane = self.active_lane.clone();
        if self.assist.mentions.is_empty() {
            self.assist.lane_mentions.remove(&lane);
        } else {
            self.assist
                .lane_mentions
                .insert(lane, self.assist.mentions.clone());
        }
    }

    pub(crate) fn restore_lane_mentions(&mut self, lane: &LaneId) {
        self.assist.mentions = self
            .assist
            .lane_mentions
            .get(lane)
            .cloned()
            .unwrap_or_default();
        self.assist.slash_forced = false;
        self.assist.slash_dismissed = None;
        self.assist.mention_dismissed = None;
        self.assist.context_popover_open = false;
    }

    // ---------------------------------------------------------------- Skills & MCP

    fn skills_key(&self) -> Option<ProjectId> {
        self.active_project_id().or_else(|| {
            self.active_thread()
                .filter(|_| matches!(self.route, DesktopRoute::Project { .. }))
                .and_then(|t| t.project_id.clone())
        })
    }

    /// Skills for the active project (else the no-project list).
    pub fn active_skills(&self) -> Option<&SkillsListReply> {
        let key = self.skills_key();
        self.assist
            .skills
            .get(&key)
            .or_else(|| self.assist.skills.get(&None))
    }

    /// Re-reads skills and MCP servers (`Query::SkillsList`); offline, from this machine.
    pub fn refresh_skills(&mut self) {
        let project = self.skills_key();
        if !self.session.connection.state().is_connected() {
            self.load_local_skills(project, "未连接到主");
            return;
        }
        self.assist.skills_loading = true;
        if let Err(err) = self.session.query(Query::SkillsList { project }) {
            self.assist.skills_loading = false;
            let project = self.skills_key();
            self.load_local_skills(project, &err.to_string());
            return;
        }
        self.ingest_view_replies();
    }

    /// Loads skills for the active project once (switching back is instant).
    pub fn ensure_skills_loaded(&mut self) {
        let key = self.skills_key();
        if !self.assist.skills.contains_key(&key) && !self.assist.skills_loading {
            self.refresh_skills();
        }
    }

    fn load_local_skills(&mut self, project: Option<ProjectId>, why: &str) {
        let dirs: Vec<PathBuf> = project
            .as_ref()
            .and_then(|p| self.session.store.projects.get(p))
            .map(|p| {
                p.dirs
                    .iter()
                    .map(|d| PathBuf::from(&d.path))
                    .filter(|d| d.is_absolute() && d.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let skills = discover_local_skills(home.as_deref(), &dirs);
        self.assist.skills_error = Some(format!("{why}：已改读本机技能"));
        self.assist.skills.insert(
            project,
            SkillsListReply {
                skills,
                mcp_servers: Vec::new(),
            },
        );
    }

    pub(crate) fn apply_skills_reply(
        &mut self,
        project: Option<ProjectId>,
        reply: SkillsListReply,
    ) {
        self.assist.skills_loading = false;
        self.assist.skills_error = None;
        self.assist.skills.insert(project, reply);
    }

    pub(crate) fn apply_skills_error(&mut self, project: Option<ProjectId>, message: &str) {
        self.assist.skills_loading = false;
        self.load_local_skills(project, &format!("主没有回技能列表（{message}）"));
    }

    pub fn set_skills_filter(&mut self, filter: String) {
        self.assist.skills_filter = filter;
    }

    /// Skills in the settings tab, filtered by name / description / scope / source.
    pub fn filtered_skills(&self) -> Vec<SkillEntry> {
        let f = self.assist.skills_filter.trim().to_lowercase();
        let mut list: Vec<SkillEntry> = self
            .active_skills()
            .map(|r| r.skills.clone())
            .unwrap_or_default();
        list.sort_by_key(|s| s.scope != "project");
        list.into_iter()
            .filter(|s| {
                f.is_empty()
                    || [
                        s.name.as_str(),
                        s.description.as_str(),
                        s.scope.as_str(),
                        s.source.as_deref().unwrap_or(""),
                    ]
                    .iter()
                    .any(|x| x.to_lowercase().contains(&f))
            })
            .collect()
    }

    /// `使用` in the settings tab: `/<name> ` into the visible composer, modal closed.
    pub fn use_skill(&mut self, name: &str) {
        self.close_seat_modal();
        let draft = self.assist_draft().trim().to_owned();
        let text = if draft.is_empty() || slash_query(&draft).is_some() {
            format!("/{name} ")
        } else {
            format!("/{name} {draft}")
        };
        self.set_assist_draft(text);
        self.assist.slash_dismissed = Some(self.assist_draft().to_owned());
    }

    // ---------------------------------------------------------------- Context, compact, handoff

    pub fn active_context_meter(&self) -> ContextMeter {
        let t = self.active_thread();
        ContextMeter::new(
            t.and_then(|t| t.context_used),
            t.and_then(|t| t.context_size),
        )
    }

    pub fn context_popover_open(&self) -> bool {
        self.assist.context_popover_open
    }

    pub fn toggle_context_popover(&mut self) {
        self.assist.context_popover_open = !self.assist.context_popover_open;
    }

    fn active_thread_is_running(&self) -> bool {
        self.active_thread()
            .is_some_and(|t| t.current_run.is_some() || t.status == ThreadStatus::Running)
    }

    pub fn can_compact_active_thread(&self) -> bool {
        !self.assist.compacting
            && !self.is_unpaired()
            && self.active_thread().is_some()
            && !self.active_thread_is_running()
    }

    /// `/compact` (`Command::ThreadCompact`).
    pub fn compact_active_thread(&mut self, instructions: Option<String>) -> bool {
        self.assist.context_popover_open = false;
        if self.assist.compacting || !self.require_paired_for_write() {
            return false;
        }
        let Some(lane) = self.active_thread().map(|t| t.id.clone()) else {
            self.push_toast("没有可压缩的线程", ToastTone::Danger);
            return false;
        };
        if self.active_thread_is_running() {
            self.push_toast("这一轮还在跑，结束后再压缩", ToastTone::Danger);
            return false;
        }
        self.assist.compacting = true;
        match self.session.send_command(Command::ThreadCompact {
            lane,
            instructions: instructions.filter(|i| !i.trim().is_empty()),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::CompactThread);
                self.push_toast("正在压缩上下文…", ToastTone::Pending);
                self.poll_events();
                true
            }
            Err(err) => {
                self.assist.compacting = false;
                self.push_toast(format!("压缩失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// S21 handoff (`Command::ThreadHandoff`): the new sibling thread opens when it is created.
    pub fn handoff_active_thread(&mut self, title: Option<String>) -> bool {
        self.assist.context_popover_open = false;
        if !self.require_paired_for_write() {
            return false;
        }
        let Some(lane) = self.active_thread().map(|t| t.id.clone()) else {
            self.push_toast("没有可交接的线程", ToastTone::Danger);
            return false;
        };
        match self.session.send_command(Command::ThreadHandoff {
            lane,
            title: title.filter(|t| !t.trim().is_empty()),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::HandoffThread);
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(format!("交接失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    pub(crate) fn on_compact_failed(&mut self, code: ErrorCode, message: &str) {
        self.assist.compacting = false;
        let why = match code {
            ErrorCode::Conflict => "这一轮还在跑，结束后再压缩",
            ErrorCode::Unavailable => "这条线程现在没有活着的 agent 会话",
            _ => "主拒绝了压缩",
        };
        self.push_toast(format!("压缩失败：{why}（{message}）"), ToastTone::Danger);
    }

    // ---------------------------------------------------------------- Dossier branch & worktree

    /// Local branches of the active project's first local directory (read once per project).
    pub fn ensure_dossier_branches(&mut self) {
        let Some(pid) = self.active_project_id() else {
            return;
        };
        if self.assist.dossier_branches.contains_key(&pid) {
            return;
        }
        let dir = self
            .session
            .store
            .projects
            .get(&pid)
            .and_then(|p| p.dirs.first())
            .map(|d| PathBuf::from(&d.path));
        let found = dir
            .as_deref()
            .map(crate::git_local::list_local_git_branches)
            .unwrap_or_default();
        self.assist.dossier_branches.insert(pid, found);
    }

    pub fn dossier_branches(&self) -> GitBranches {
        self.active_project_id()
            .and_then(|p| self.assist.dossier_branches.get(&p).cloned())
            .unwrap_or_default()
    }

    pub fn toggle_dossier_worktree(&mut self) {
        self.assist.dossier_worktree = !self.assist.dossier_worktree;
    }

    /// `None` = the directory's current branch.
    pub fn set_dossier_branch(&mut self, branch: Option<String>) {
        self.assist.dossier_branch = branch.filter(|b| !b.trim().is_empty());
    }

    /// Creates a thread in the active project on `branch` / in its own worktree.
    pub fn create_thread_in_active_project_with(
        &mut self,
        title: Option<String>,
        branch: Option<String>,
        worktree: bool,
    ) -> Option<LaneId> {
        let project_id = self.active_project_id()?;
        let prev_lane = self.active_lane.clone();
        if let Ok(op_id) = self.session.send_command(Command::ThreadCreate {
            project: Some(project_id),
            title,
            role: None,
            agent: None,
            workdir: None,
            branch,
            worktree,
        }) {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenCreatedThread);
            self.poll_events();
        }
        (self.active_lane != prev_lane).then(|| self.active_lane.clone())
    }

    /// The dossier's pending `(branch, worktree)` for the next spawned thread, reset once used.
    pub fn take_dossier_thread_options(&mut self) -> (Option<String>, bool) {
        (
            self.assist.dossier_branch.take(),
            std::mem::take(&mut self.assist.dossier_worktree),
        )
    }

    // ---------------------------------------------------------------- Thread directory & files

    /// The active thread's working directory when it exists on this machine.
    pub fn active_thread_local_workdir(&self) -> Option<String> {
        self.active_thread()
            .and_then(|t| t.workdir.as_ref())
            .map(|w| w.path.clone())
            .filter(|p| Path::new(p).is_absolute() && Path::new(p).is_dir())
    }

    pub fn active_thread_workdir_pill(&self) -> Option<String> {
        self.active_thread()
            .and_then(|t| t.workdir.as_ref())
            .and_then(workdir_pill_label)
    }

    /// `在终端打开` (recorded without spawning under tests).
    pub fn open_directory_in_terminal(&mut self, path: &str, spawn_os_process: bool) -> bool {
        let dir = Path::new(path);
        if let Err(err) = platform::validate_directory_target(dir) {
            self.push_toast(err.to_string(), ToastTone::Danger);
            return false;
        }
        if spawn_os_process && let Err(err) = platform::open_directory_in_terminal(dir) {
            self.push_toast(err.to_string(), ToastTone::Danger);
            return false;
        }
        self.push_toast(format!("已在终端打开：{path}"), ToastTone::Positive);
        true
    }

    /// A path named in the chat or a tool call, opened in `活页 · 产物与文件`.
    pub fn open_file_in_inspector(&mut self, raw: &str) -> bool {
        let bases = self.artifact_bases();
        match resolve_mention(raw.trim(), &bases) {
            Some(path) => {
                self.open_file_preview(path.to_string_lossy().into_owned());
                true
            }
            None => {
                self.push_toast(format!("本机找不到文件：{raw}"), ToastTone::Danger);
                false
            }
        }
    }

    /// `raw` (absolute, `~/…`, or relative to the context's directories) as an existing local file.
    pub fn resolve_local_file(&self, raw: &str) -> Option<String> {
        resolve_mention(raw.trim(), &self.artifact_bases())
            .map(|p| p.to_string_lossy().into_owned())
    }

    /// Files named in `text` that exist on this machine, as `(raw, absolute)`.
    pub fn local_file_mentions(&self, text: &str, limit: usize) -> Vec<(String, String)> {
        let bases = self.artifact_bases();
        let mut seen = BTreeSet::new();
        extract_path_mentions(text)
            .into_iter()
            .filter_map(|raw| {
                let p = resolve_mention(&raw, &bases)?;
                seen.insert(p.clone())
                    .then(|| (raw, p.to_string_lossy().into_owned()))
            })
            .take(limit)
            .collect()
    }
}
