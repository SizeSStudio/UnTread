//! Git activity: GitHub PRs/issues (`gh`), GitLab MRs (`glab api`), and recent commits of active
//! projects' local repos (`git log`). Repos come from project files (`sources:` → tied to that project)
//! plus `sources.yaml` extras (attributed only if their text names one project). Every call has a short
//! timeout, so an unreachable intranet host costs seconds, not the loop.
//!
//! Local repos become one rolling `git_activity` artifact per repo plus at most
//! [`COMMIT_EVENTS_PER_REPO`] `git_commit` events (event-only), all on the project's KB domain, so the
//! project timeline shows them without flooding it.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::config::project::{ProjectFile, SourceSpec};

use super::exec::{CmdError, CmdSpec, run as run_cmd};
use super::kb_writer::{ProjectIndex, SourceItem};
use super::{
    GIT_STATUS_KEY, GitSourcesConfig, SourceDomain, SourceStatus, SourcesContext, SyncLine,
};
use crate::kb::timeline::parse_ts;

pub const COMMIT_EVENTS_PER_REPO: usize = 10;
const LIST_LIMIT: &str = "15";
const LOG_TIMEOUT: Duration = Duration::from_secs(10);
/// Error messages kept per run (one bad repo of fifty must not make the status unreadable).
const ERRORS_KEPT: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GithubTarget {
    pub repo: String,
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GitlabTarget {
    pub host: Option<String>,
    pub project: String,
    pub project_id: Option<String>,
}

/// Repos from project files first (they carry their project), then `sources.yaml` extras not already
/// listed.
pub fn targets(
    projects: &ProjectIndex,
    cfg: &GitSourcesConfig,
) -> (Vec<GithubTarget>, Vec<GitlabTarget>) {
    let mut gh: Vec<GithubTarget> = Vec::new();
    let mut gl: Vec<GitlabTarget> = Vec::new();
    for p in &projects.projects {
        let Some(file) = p
            .config_json
            .as_deref()
            .and_then(|j| serde_json::from_str::<ProjectFile>(j).ok())
        else {
            continue;
        };
        for s in file.sources {
            match s {
                SourceSpec::Github { repo, .. } if !repo.trim().is_empty() => {
                    gh.push(GithubTarget {
                        repo: repo.trim().to_owned(),
                        project_id: Some(p.id.clone()),
                    });
                }
                SourceSpec::Gitlab { host, project, .. } if !project.trim().is_empty() => {
                    gl.push(GitlabTarget {
                        host: host.filter(|h| !h.trim().is_empty()),
                        project: project.trim().to_owned(),
                        project_id: Some(p.id.clone()),
                    });
                }
                _ => {}
            }
        }
    }
    for r in &cfg.github_repos {
        let r = r.trim();
        if !r.is_empty() && !gh.iter().any(|t| t.repo.eq_ignore_ascii_case(r)) {
            gh.push(GithubTarget {
                repo: r.to_owned(),
                project_id: None,
            });
        }
    }
    for r in &cfg.gitlab_repos {
        let p = r.project.trim();
        if !p.is_empty()
            && !gl
                .iter()
                .any(|t| t.project.eq_ignore_ascii_case(p) && t.host == r.host)
        {
            gl.push(GitlabTarget {
                host: r.host.clone().filter(|h| !h.trim().is_empty()),
                project: p.to_owned(),
                project_id: None,
            });
        }
    }
    // The same repo in two projects: first one wins (attribution must be unique).
    let mut seen = BTreeSet::new();
    gh.retain(|t| seen.insert(t.repo.to_lowercase()));
    let mut seen = BTreeSet::new();
    gl.retain(|t| seen.insert((t.host.clone(), t.project.to_lowercase())));
    (gh, gl)
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn login(v: &Value) -> String {
    match v.get("author") {
        Some(Value::Object(o)) => ["login", "username", "name"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .to_owned(),
        Some(Value::String(x)) => x.clone(),
        _ => String::new(),
    }
}

struct Change<'a> {
    id: String,
    kind: &'a str,
    label: &'a str,
    repo: &'a str,
    number: String,
    title: String,
    state: String,
    author: String,
    branch: String,
    url: String,
    updated: String,
    hint: Option<&'a str>,
}

fn change_item(c: Change<'_>) -> SourceItem {
    let mut summary = format!(
        "{} {}{} · {}",
        c.label,
        c.repo,
        c.number,
        c.state.to_lowercase()
    );
    if !c.author.is_empty() {
        summary.push_str(&format!(" · by {}", c.author));
    }
    if !c.branch.is_empty() {
        summary.push_str(&format!(" · {}", c.branch));
    }
    let mut body = format!("# {}\n\n", c.title);
    for (k, v) in [
        ("Repo", c.repo.to_owned()),
        (c.label, c.number.clone()),
        ("State", c.state.clone()),
        ("Author", c.author.clone()),
        ("Branch", c.branch.clone()),
        ("Updated", c.updated.clone()),
        ("Link", c.url.clone()),
    ] {
        if !v.is_empty() {
            body.push_str(&format!("{k}: {v}\n"));
        }
    }
    SourceItem {
        id: c.id,
        kind: c.kind.into(),
        title: c.title,
        summary,
        body,
        url: (!c.url.is_empty()).then_some(c.url),
        ts_ms: parse_ts(&c.updated),
        domain: SourceDomain::Work,
        // A project file's repo is that project's; an extra repo is matched by its name like any text.
        project_hint: Some(c.hint.unwrap_or(c.repo).to_owned()),
        category: None,
        emit_project_event: false,
        sender_name: (!c.author.is_empty()).then_some(c.author),
        ..Default::default()
    }
}

/// `gh pr list --json number,title,state,url,author,updatedAt,headRefName` (or `gh issue list`).
pub fn parse_gh(
    repo: &str,
    kind: &str,
    stdout: &str,
    hint: Option<&str>,
) -> Result<Vec<SourceItem>, String> {
    let list: Vec<Value> = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("gh {repo}: not a JSON list ({e})"))?;
    let (label, prefix) = if kind == "git_pr" {
        ("PR", "pr")
    } else {
        ("Issue", "issue")
    };
    Ok(list
        .iter()
        .filter_map(|v| {
            let n = s(v, "number");
            let title = s(v, "title");
            (!n.is_empty() && !title.is_empty()).then(|| {
                change_item(Change {
                    id: format!("github:{prefix}:{repo}#{n}"),
                    kind,
                    label,
                    repo,
                    number: format!("#{n}"),
                    title,
                    state: s(v, "state"),
                    author: login(v),
                    branch: s(v, "headRefName"),
                    url: s(v, "url"),
                    updated: s(v, "updatedAt"),
                    hint,
                })
            })
        })
        .collect())
}

/// `glab api projects/<id>/merge_requests` JSON.
pub fn parse_glab(
    project: &str,
    stdout: &str,
    hint: Option<&str>,
) -> Result<Vec<SourceItem>, String> {
    let list: Vec<Value> = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("glab {project}: not a JSON list ({e})"))?;
    Ok(list
        .iter()
        .filter_map(|v| {
            let n = s(v, "iid");
            let title = s(v, "title");
            (!n.is_empty() && !title.is_empty()).then(|| {
                change_item(Change {
                    id: format!("gitlab:mr:{project}!{n}"),
                    kind: "git_pr",
                    label: "MR",
                    repo: project,
                    number: format!("!{n}"),
                    title,
                    state: s(v, "state"),
                    author: login(v),
                    branch: s(v, "source_branch"),
                    url: s(v, "web_url"),
                    updated: s(v, "updated_at"),
                    hint,
                })
            })
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    pub ts_ms: Option<i64>,
    pub author: String,
    pub subject: String,
}

/// `git log --format=%H%x1f%cI%x1f%an%x1f%s` output.
pub fn parse_git_log(stdout: &str) -> Vec<Commit> {
    stdout
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\x1f');
            let sha = f.next()?.trim();
            let ts = f.next()?.trim();
            let author = f.next()?.trim();
            let subject = f.next().unwrap_or("").trim();
            (sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit())).then(|| Commit {
                sha: sha.to_owned(),
                ts_ms: parse_ts(ts),
                author: author.to_owned(),
                subject: subject.to_owned(),
            })
        })
        .collect()
}

/// One rolling `git_activity` artifact for the repo plus its newest commits as events.
pub fn local_items(
    project_id: &str,
    dir_name: &str,
    lookback_days: u32,
    commits: &[Commit],
) -> Vec<SourceItem> {
    if commits.is_empty() {
        return Vec::new();
    }
    let mut body = format!("# {dir_name}: recent commits\n\n");
    for c in commits {
        let day = c
            .ts_ms
            .and_then(|t| jiff::Timestamp::from_millisecond(t).ok())
            .map(|t| t.strftime("%Y-%m-%d").to_string())
            .unwrap_or_default();
        body.push_str(&format!(
            "- {day} {} {}: {}\n",
            &c.sha[..c.sha.len().min(10)],
            c.author,
            c.subject
        ));
    }
    let newest = commits.iter().filter_map(|c| c.ts_ms).max();
    let mut out = vec![SourceItem {
        id: format!("git:local:{project_id}:{dir_name}"),
        kind: "git_activity".into(),
        title: format!(
            "{dir_name}: {} commit{} in the last {lookback_days} days",
            commits.len(),
            if commits.len() == 1 { "" } else { "s" }
        ),
        summary: commits[0].subject.clone(),
        body,
        url: None,
        ts_ms: newest,
        domain: SourceDomain::Work,
        project_hint: Some(project_id.to_owned()),
        category: None,
        emit_project_event: false,
        ..Default::default()
    }];
    out.extend(
        commits
            .iter()
            .take(COMMIT_EVENTS_PER_REPO)
            .map(|c| SourceItem {
                id: format!("git:commit:{project_id}:{}", &c.sha[..c.sha.len().min(12)]),
                kind: "git_commit".into(),
                title: if c.subject.is_empty() {
                    format!("{dir_name}: commit {}", &c.sha[..7])
                } else {
                    format!("{dir_name}: {}", c.subject)
                },
                summary: format!("{}: {}", c.author, c.subject),
                // Event only: the activity artifact holds the text.
                body: String::new(),
                url: None,
                ts_ms: c.ts_ms,
                domain: SourceDomain::Work,
                project_hint: Some(project_id.to_owned()),
                category: None,
                emit_project_event: false,
                sender_name: (!c.author.is_empty()).then(|| c.author.clone()),
                ..Default::default()
            }),
    );
    out
}

fn cli_env(spec: CmdSpec) -> CmdSpec {
    [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_HOST",
        "GH_CONFIG_DIR",
        "GITLAB_TOKEN",
        "GITLAB_HOST",
        "GLAB_CONFIG_DIR",
        "XDG_CONFIG_HOME",
    ]
    .iter()
    .fold(spec, |s, k| s.inherit(k))
    .env("GH_PROMPT_DISABLED", "1")
    .env("NO_COLOR", "1")
    .env("GIT_TERMINAL_PROMPT", "0")
}

/// Attempts per GitLab project when the failure looks like a flaky network (intranet DNS/VPN).
const GLAB_ATTEMPTS: u32 = 3;
#[cfg(not(test))]
const GLAB_BACKOFF: Duration = Duration::from_secs(2);
#[cfg(test)]
const GLAB_BACKOFF: Duration = Duration::from_millis(10);

/// Go-net style transient failures `glab` prints when an intranet host's DNS/route blips. A real
/// 4xx/auth error or a missing project is not retried.
fn is_transient_net_error(e: &CmdError) -> bool {
    let CmdError::Failed { stderr, .. } = e else {
        return false;
    };
    let s = stderr.to_ascii_lowercase();
    [
        "i/o timeout",
        "tls handshake timeout",
        "connection reset by peer",
        "temporary failure in name resolution",
        "server misbehaving",
        "no route to host",
        "network is unreachable",
    ]
    .iter()
    .any(|m| s.contains(m))
}

fn err_text(what: &str, e: &CmdError) -> String {
    match e {
        CmdError::Failed { code, stderr } => format!(
            "{what}: exited with {code:?}: {}",
            stderr
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        ),
        other => format!("{what}: {other}"),
    }
}

pub async fn run(ctx: &SourcesContext, cfg: &GitSourcesConfig) -> SyncLine {
    let mut status = SourceStatus::started();
    let mut errors: Vec<String> = Vec::new();
    let mut items: Vec<SourceItem> = Vec::new();
    let timeout = Duration::from_secs(cfg.timeout_secs.clamp(1, 300));
    let home = ctx.home.clone();
    let hub = ctx.hub.clone();
    let projects = tokio::task::spawn_blocking(move || {
        ProjectIndex::load_for_home(&home, hub.as_ref(), None)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r)
    .unwrap_or_else(|e| {
        errors.push(format!("reading projects: {e}"));
        ProjectIndex::default()
    });
    let (gh, gl) = targets(&projects, cfg);

    let mut gh_missing = false;
    for t in &gh {
        for (kind, sub, fields, state) in [
            (
                "git_pr",
                "pr",
                "number,title,state,url,author,updatedAt,headRefName",
                "all",
            ),
            (
                "git_issue",
                "issue",
                "number,title,state,url,author,updatedAt",
                "open",
            ),
        ] {
            if gh_missing {
                break;
            }
            let args = [
                sub, "list", "--repo", &t.repo, "--state", state, "--limit", LIST_LIMIT, "--json",
                fields,
            ]
            .iter()
            .map(|x| (*x).to_owned())
            .collect();
            match run_cmd(&cli_env(CmdSpec::new(cfg.gh(), args, timeout))).await {
                Ok(o) => match parse_gh(
                    &t.repo,
                    kind,
                    &String::from_utf8_lossy(&o.stdout),
                    t.project_id.as_deref(),
                ) {
                    Ok(v) => items.extend(v),
                    Err(e) => errors.push(e),
                },
                Err(e) => {
                    gh_missing = matches!(e, CmdError::NotFound(_));
                    errors.push(err_text(&format!("gh {sub} {}", t.repo), &e));
                }
            }
        }
    }
    // Hosts that stayed unreachable after retries this run: later projects on them are skipped so
    // one dead VPN route costs one project's retries, not every project's.
    let mut dead_hosts: HashSet<String> = HashSet::new();
    let mut glab_missing = false;
    for t in &gl {
        if glab_missing {
            break;
        }
        let host_key = t.host.as_deref().map(str::trim).unwrap_or("").to_owned();
        if dead_hosts.contains(&host_key) {
            errors.push(format!(
                "glab {}: skipped, host {} unreachable this run",
                t.project,
                if host_key.is_empty() {
                    "(default)"
                } else {
                    &host_key
                }
            ));
            continue;
        }
        let enc: String = url::form_urlencoded::byte_serialize(t.project.as_bytes()).collect();
        let args = vec![
            "api".to_owned(),
            format!(
                "projects/{enc}/merge_requests?per_page={LIST_LIMIT}&order_by=updated_at&sort=desc"
            ),
        ];
        let mut spec = cli_env(CmdSpec::new(cfg.glab(), args, timeout));
        if let Some(h) = &t.host {
            spec = spec.env("GITLAB_HOST", h.trim());
        }
        let mut attempt = 1;
        let result = loop {
            let r = run_cmd(&spec).await;
            match &r {
                Err(e) if attempt < GLAB_ATTEMPTS && is_transient_net_error(e) => {
                    tokio::time::sleep(GLAB_BACKOFF * attempt).await;
                    attempt += 1;
                }
                _ => break r,
            }
        };
        match result {
            Ok(o) => match parse_glab(
                &t.project,
                &String::from_utf8_lossy(&o.stdout),
                t.project_id.as_deref(),
            ) {
                Ok(v) => items.extend(v),
                Err(e) => errors.push(e),
            },
            Err(e) => {
                glab_missing = matches!(e, CmdError::NotFound(_));
                if is_transient_net_error(&e) {
                    dead_hosts.insert(host_key);
                }
                let mut msg = err_text(&format!("glab {}", t.project), &e);
                if attempt > 1 {
                    msg.push_str(&format!(" (after {attempt} attempts)"));
                }
                errors.push(msg);
            }
        }
    }

    if cfg.scan_local_projects {
        for p in &projects.projects {
            let mut names = BTreeSet::new();
            for dir in crate::kb::sync::resolve_project_dirs(&p.root_path, p.config_json.as_deref())
            {
                if !dir.join(".git").exists() {
                    continue;
                }
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "repo".into());
                if !names.insert(name.clone()) {
                    continue;
                }
                match git_log(&dir, cfg.lookback_days).await {
                    Ok(commits) => {
                        items.extend(local_items(&p.id, &name, cfg.lookback_days, &commits))
                    }
                    Err(e) => errors.push(err_text(&format!("git log {name}"), &e)),
                }
            }
        }
    }

    status.fetched = items.len() as u64;
    match ctx.apply(items).await {
        Ok(r) => status.written(&r),
        Err(e) => errors.push(format!("write: {e}")),
    }
    let total = errors.len();
    errors.truncate(ERRORS_KEPT);
    if total > ERRORS_KEPT {
        errors.push(format!("+{} more", total - ERRORS_KEPT));
    }
    let status = status.finish(&errors);
    ctx.save_status(GIT_STATUS_KEY, &status).await;
    SyncLine {
        source: "git".into(),
        status,
    }
}

async fn git_log(dir: &Path, lookback_days: u32) -> Result<Vec<Commit>, CmdError> {
    let args = vec![
        "-C".to_owned(),
        dir.display().to_string(),
        "log".into(),
        "-n".into(),
        "20".into(),
        format!("--since={} days ago", lookback_days.max(1)),
        "--format=%H%x1f%cI%x1f%an%x1f%s".into(),
    ];
    let out =
        run_cmd(&CmdSpec::new("git", args, LOG_TIMEOUT).env("GIT_TERMINAL_PROMPT", "0")).await?;
    Ok(parse_git_log(&String::from_utf8_lossy(&out.stdout)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::sources::SourcesConfig;
    use crate::sources::testutil::{hub_with_projects, kb_count, script};
    use ut_kb::model::AccessScope;

    const GH_PRS: &str = r#"[{"number":12,"title":"Add berth roster export","state":"OPEN","url":"https://github.example.test/example-org/harbor-roster/pull/12","author":{"login":"alice"},"updatedAt":"2026-12-02T08:00:00Z","headRefName":"feat/export"}]"#;
    const GH_ISSUES: &str = r#"[{"number":7,"title":"Crane schedule overlaps","state":"OPEN","url":"https://github.example.test/example-org/harbor-roster/issues/7","author":{"login":"bob"},"updatedAt":"2026-12-03T08:00:00Z"}]"#;
    const GLAB_MRS: &str = r#"[{"iid":5,"title":"Dock board heatmap","state":"opened","web_url":"https://git.example.test/harbor/dock-board/-/merge_requests/5","author":{"username":"carol"},"updated_at":"2026-12-04T08:00:00Z","source_branch":"heatmap"}]"#;

    #[test]
    fn parses_cli_json_and_git_log() {
        let prs = parse_gh(
            "example-org/harbor-roster",
            "git_pr",
            GH_PRS,
            Some("pj_harbor"),
        )
        .unwrap();
        assert_eq!(prs[0].id, "github:pr:example-org/harbor-roster#12");
        assert_eq!(prs[0].ts_ms, parse_ts("2026-12-02T08:00:00Z"));
        assert!(prs[0].summary.contains("by alice"));
        let issues = parse_gh("example-org/harbor-roster", "git_issue", GH_ISSUES, None).unwrap();
        assert_eq!(issues[0].id, "github:issue:example-org/harbor-roster#7");
        assert_eq!(
            issues[0].project_hint.as_deref(),
            Some("example-org/harbor-roster")
        );
        let mrs = parse_glab("harbor/dock-board", GLAB_MRS, None).unwrap();
        assert_eq!(mrs[0].id, "gitlab:mr:harbor/dock-board!5");
        assert!(parse_gh("r", "git_pr", "not json", None).is_err());
        let log = parse_git_log(
            "0123456789abcdef0123456789abcdef01234567\x1f2026-12-01T10:00:00+08:00\x1fAlice\x1fFix crane lock\nbogus line\n",
        );
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].subject, "Fix crane lock");
        let items = local_items("pj_harbor", "harbor", 7, &log);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].id, "git:commit:pj_harbor:0123456789ab");
        assert!(items[1].body.is_empty());
        // Distinct projects referencing the same commit produce distinct keys (zero churn).
        let other = local_items("pj_dock", "harbor", 7, &log);
        assert_ne!(items[1].id, other[1].id);
        assert_eq!(other[1].id, "git:commit:pj_dock:0123456789ab");
    }

    #[tokio::test]
    async fn targets_merge_project_sources_and_extras() {
        let (_d, hub) = hub_with_projects().await;
        let idx = hub.read(ProjectIndex::load).unwrap();
        let cfg = SourcesConfig::parse(
            "git:\n  github_repos: [example-org/harbor-roster, example-org/yard-tools]\n  gitlab_repos:\n    - project: harbor/dock-board\n      host: git.example.test\n",
        )
        .unwrap()
        .unwrap()
        .git;
        let (gh, gl) = targets(&idx, &cfg);
        assert_eq!(gh.len(), 2);
        assert_eq!(gh[0].project_id.as_deref(), Some("pj_harbor"));
        assert_eq!(gh[1].project_id, None);
        assert_eq!(gl.len(), 1);
        assert_eq!(gl[0].project_id.as_deref(), Some("pj_dock"));
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Alice",
                "-c",
                "user.email=alice@localhost",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[tokio::test]
    async fn git_run_collects_cli_and_local_repos_per_project() {
        let (dir, hub) = hub_with_projects().await;
        let d = dir.path().display();
        let gh = script(
            dir.path(),
            "gh",
            &format!(
                "echo \"$*\" >> {d}/gh.log\ncase \"$1\" in\n  pr) echo '{GH_PRS}' ;;\n  issue) echo '{GH_ISSUES}' ;;\nesac"
            ),
        );
        let glab = script(
            dir.path(),
            "glab",
            &format!("echo \"$GITLAB_HOST $*\" >> {d}/glab.log\necho '{GLAB_MRS}'"),
        );
        let harbor = dir.path().join("harbor");
        git(&harbor, &["init", "-q"]);
        std::fs::write(harbor.join("a.txt"), "x").unwrap();
        git(&harbor, &["add", "a.txt"]);
        git(&harbor, &["commit", "-q", "-m", "Tune crane lock timing"]);
        let cfg = SourcesConfig::parse(&format!(
            "git:\n  enabled: true\n  gh_bin: {gh}\n  glab_bin: {glab}\n"
        ))
        .unwrap()
        .unwrap()
        .git;
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let line = run(&ctx, &cfg).await;
        assert!(line.status.ok, "{:?}", line.status);
        // PR + issue + MR + activity + one commit event.
        assert_eq!((line.status.fetched, line.status.added), (5, 5));
        let gh_log = std::fs::read_to_string(dir.path().join("gh.log")).unwrap();
        assert!(gh_log.contains("pr list --repo example-org/harbor-roster --state all --limit 15 --json number,title,state,url,author,updatedAt,headRefName"), "{gh_log}");
        let glab_log = std::fs::read_to_string(dir.path().join("glab.log")).unwrap();
        assert!(glab_log.contains("git.example.test api projects/harbor%2Fdock-board/merge_requests?per_page=15&order_by=updated_at&sort=desc"), "{glab_log}");

        let pool = ut_kb::store::ReadPool::open(&ctx.kb_db).unwrap();
        let conn = pool.connection().unwrap();
        let dom = |id: &str| -> String {
            conn.query_row("SELECT domain FROM artifacts WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(
            dom("github:pr:example-org/harbor-roster#12"),
            "work:project:harbor-roster"
        );
        assert_eq!(
            dom("gitlab:mr:harbor/dock-board!5"),
            "work:project:dock-board"
        );
        let activity = "git:local:pj_harbor:harbor";
        assert_eq!(dom(activity), "work:project:harbor-roster");
        let commit_events: i64 = conn
            .query_row(
                "SELECT count(*) FROM events WHERE event_key LIKE 'src:git:commit:%' AND domain='work:project:harbor-roster' AND artifact_id IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(commit_events, 1);
        let hits = ut_kb::search::search(
            &pool,
            AccessScope::WorkOnly,
            "crane lock timing",
            None,
            10,
            0,
        )
        .unwrap();
        assert!(!hits.hits.is_empty());
        assert_eq!(kb_count(&ctx.kb_db, "claims"), 0);

        // Again: nothing changed.
        let line = run(&ctx, &cfg).await;
        assert_eq!(
            (
                line.status.added,
                line.status.updated,
                line.status.unchanged
            ),
            (0, 0, 5)
        );
    }
    #[tokio::test]
    async fn glab_retries_transient_dns_then_skips_the_dead_host() {
        let (dir, hub) = hub_with_projects().await;
        let d = dir.path().display();
        // First call per project fails like an intranet DNS blip, the retry succeeds.
        let flaky = script(
            dir.path(),
            "glab",
            &format!(
                "n=$(cat {d}/n 2>/dev/null || echo 0); n=$((n+1)); echo $n > {d}/n\n\
                 if [ $n -eq 1 ]; then echo 'ERROR Get \"https://git.example.test/api\": dial tcp: lookup git.example.test: i/o timeout' >&2; exit 1; fi\n\
                 echo '{GLAB_MRS}'"
            ),
        );
        let cfg = SourcesConfig::parse(&format!(
            "git:\n  enabled: true\n  scan_local_projects: false\n  gh_bin: /nonexistent/gh\n  glab_bin: {flaky}\n"
        ))
        .unwrap()
        .unwrap()
        .git;
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let line = run(&ctx, &cfg).await;
        let err = line.status.error.unwrap_or_default();
        assert!(!err.contains("glab harbor/dock-board"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("n"))
                .unwrap()
                .trim(),
            "2"
        );

        // A host that never answers: retried GLAB_ATTEMPTS times, then reported once with the count.
        let dead = script(
            dir.path(),
            "glab-dead",
            &format!(
                "echo x >> {d}/dead.log\necho 'ERROR dial tcp 10.0.0.1:443: i/o timeout' >&2; exit 1"
            ),
        );
        let cfg = SourcesConfig::parse(&format!(
            "git:\n  enabled: true\n  scan_local_projects: false\n  gh_bin: /nonexistent/gh\n  glab_bin: {dead}\n"
        ))
        .unwrap()
        .unwrap()
        .git;
        let line = run(&ctx, &cfg).await;
        let err = line.status.error.unwrap();
        assert!(err.contains("(after 3 attempts)"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("dead.log"))
                .unwrap()
                .lines()
                .count(),
            3
        );
    }


    #[tokio::test]
    async fn missing_clis_and_hanging_hosts_are_errors_not_stalls() {
        let (dir, hub) = hub_with_projects().await;
        let slow = script(dir.path(), "glab", "sleep 30");
        let cfg = SourcesConfig::parse(&format!(
            "git:\n  enabled: true\n  scan_local_projects: false\n  timeout_secs: 1\n  gh_bin: /nonexistent/gh\n  glab_bin: {slow}\n"
        ))
        .unwrap()
        .unwrap()
        .git;
        let ctx = SourcesContext {
            hub: Some(hub),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let started = std::time::Instant::now();
        let line = run(&ctx, &cfg).await;
        assert!(started.elapsed() < Duration::from_secs(10));
        let err = line.status.error.unwrap();
        assert!(
            err.contains("gh pr example-org/harbor-roster: /nonexistent/gh not installed"),
            "{err}"
        );
        assert!(
            err.contains("glab harbor/dock-board: timed out after 1 s"),
            "{err}"
        );
        // gh is not retried for the issue list once it is known missing.
        assert!(!err.contains("gh issue"), "{err}");
    }
}
