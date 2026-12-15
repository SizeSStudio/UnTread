//! Outbox transport for `github_comment` and `gitlab_comment` (Issue #464 P0).
//!
//! Reuses the host's configured `gh` / `glab` CLI (with optional `sources.yaml` `git.gh_bin` /
//! `git.glab_bin` overrides), passes the comment body solely over stdin JSON (`--method POST
//! --input -`) so body text can never be interpreted as CLI flags or `@file` expansions, and maps
//! CLI / HTTP failures into the canonical [`SendError`] classes (`Auth` / `Transient` / `Permanent`
//! / `Unknown`).

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use ut_protocol::api::views::{ChannelKind, Identity};

use crate::feishu::internal_id::contains_internal_id;
use crate::feishu::openapi::BoxFut;
use crate::feishu::redact::Redactor;
use crate::outbox::transport::{AuthProblem, AuthState, OutboundMessage, SendError, Transport};
use crate::sources::config::SourcesConfig;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Parsed GitHub Issue or PR comment destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubCommentTarget {
    pub repo: String,
    pub number: u64,
}

/// Whether a GitLab comment targets an Issue (`#N`) or a Merge Request (`!N`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitlabTargetKind {
    Issue,
    MergeRequest,
}

impl GitlabTargetKind {
    pub fn api_segment(self) -> &'static str {
        match self {
            Self::Issue => "issues",
            Self::MergeRequest => "merge_requests",
        }
    }

    pub fn sigil(self) -> char {
        match self {
            Self::Issue => '#',
            Self::MergeRequest => '!',
        }
    }
}

/// Parsed GitLab Issue or Merge Request comment destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitlabCommentTarget {
    pub host: String,
    pub project: String,
    pub kind: GitlabTargetKind,
    pub iid: u64,
}

/// Parses a GitHub comment target from `target_ref` and `meta.reply_to`.
///
/// Accepts:
/// - `target_ref = "owner/repo"` + `reply_to = Some("issue#9" | "pr#42" | "#9" | "9")`
/// - `target_ref = "owner/repo#9"` (optionally also matching `reply_to`)
pub fn parse_github_comment_target(
    target_ref: &str,
    reply_to: Option<&str>,
) -> Result<GithubCommentTarget, String> {
    let raw = target_ref.trim();
    if raw.is_empty() || contains_internal_id(raw) {
        return Err("GitHub 目标为空或包含内部 ID".into());
    }
    let (repo_raw, inline_num) = match raw.rsplit_once('#') {
        Some((repo_part, num_part)) => {
            let n = parse_positive_u64(num_part).ok_or_else(|| {
                format!("GitHub 目标编号无效：{raw}")
            })?;
            (repo_part.trim(), Some(n))
        }
        None => (raw, None),
    };
    validate_github_repo_slug(repo_raw)?;

    let reply_num = match reply_to.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => Some(parse_github_reply_to(r)?),
        None => None,
    };

    let number = match (inline_num, reply_num) {
        (Some(a), Some(b)) if a != b => {
            return Err(format!("GitHub 目标编号（#{a}）与 reply_to（#{b}）不一致"));
        }
        (Some(n), _) | (_, Some(n)) => n,
        (None, None) => {
            return Err(
                "GitHub 评论缺少议题/PR 编号，请在 reply_to 填写 issue#N 或 pr#N".into(),
            );
        }
    };

    Ok(GithubCommentTarget {
        repo: repo_raw.to_owned(),
        number,
    })
}

/// Parses a GitLab comment target from `target_ref` and `meta.reply_to`.
///
/// Accepts:
/// - `target_ref = "host/group/project"` (or `"group/project"`, defaulting host to `gitlab.com`)
///   + `reply_to = Some("issue#9" | "mr!2" | "#9" | "!2")`
/// - `target_ref = "host/group/project#9"` or `"host/group/project!2"` (matching `reply_to` if set)
pub fn parse_gitlab_comment_target(
    target_ref: &str,
    reply_to: Option<&str>,
) -> Result<GitlabCommentTarget, String> {
    let raw = target_ref.trim();
    if raw.is_empty() || contains_internal_id(raw) {
        return Err("GitLab 目标为空或包含内部 ID".into());
    }

    let (base_raw, inline) = if let Some((base, num)) = raw.rsplit_once('!') {
        let iid = parse_positive_u64(num)
            .ok_or_else(|| format!("GitLab MR 编号无效：{raw}"))?;
        (base.trim(), Some((GitlabTargetKind::MergeRequest, iid)))
    } else if let Some((base, num)) = raw.rsplit_once('#') {
        let iid = parse_positive_u64(num)
            .ok_or_else(|| format!("GitLab Issue 编号无效：{raw}"))?;
        (base.trim(), Some((GitlabTargetKind::Issue, iid)))
    } else {
        (raw, None)
    };

    let (host, project) = split_gitlab_host_and_project(base_raw)?;

    let reply_parsed = match reply_to.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => Some(parse_gitlab_reply_to(r)?),
        None => None,
    };

    let (kind, iid) = match (inline, reply_parsed) {
        (Some(a), Some(b)) if a != b => {
            return Err("GitLab 目标编号与 reply_to 不一致".into());
        }
        (Some(x), _) | (_, Some(x)) => x,
        (None, None) => {
            return Err(
                "GitLab 评论缺少议题/MR 编号，请在 reply_to 填写 issue#N 或 mr!N".into(),
            );
        }
    };

    Ok(GitlabCommentTarget {
        host,
        project,
        kind,
        iid,
    })
}

fn parse_positive_u64(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<u64>().ok().filter(|n| *n > 0)
}

fn parse_github_reply_to(raw: &str) -> Result<u64, String> {
    if contains_internal_id(raw) {
        return Err("reply_to 不能包含内部 ID".into());
    }
    let lower = raw.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("issue#")
        .or_else(|| lower.strip_prefix("pr#"))
        .or_else(|| lower.strip_prefix('#'))
        .unwrap_or(&lower);
    parse_positive_u64(rest)
        .ok_or_else(|| format!("GitHub reply_to 格式无效（需 issue#N 或 pr#N）：{raw}"))
}

fn parse_gitlab_reply_to(raw: &str) -> Result<(GitlabTargetKind, u64), String> {
    if contains_internal_id(raw) {
        return Err("reply_to 不能包含内部 ID".into());
    }
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("mr!")
        .or_else(|| lower.strip_prefix("merge_request!"))
        .or_else(|| lower.strip_prefix('!'))
    {
        let iid = parse_positive_u64(rest)
            .ok_or_else(|| format!("GitLab MR reply_to 编号无效：{raw}"))?;
        return Ok((GitlabTargetKind::MergeRequest, iid));
    }
    if let Some(rest) = lower
        .strip_prefix("issue#")
        .or_else(|| lower.strip_prefix('#'))
    {
        let iid = parse_positive_u64(rest)
            .ok_or_else(|| format!("GitLab Issue reply_to 编号无效：{raw}"))?;
        return Ok((GitlabTargetKind::Issue, iid));
    }
    Err(format!(
        "GitLab reply_to 格式无效（需 issue#N 或 mr!N）：{raw}"
    ))
}

fn validate_github_repo_slug(repo: &str) -> Result<(), String> {
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2 {
        return Err(format!("GitHub 仓库需为 owner/repo：{repo}"));
    }
    for p in parts {
        if !valid_slug_segment(p) {
            return Err(format!("GitHub 仓库路径含非法字符：{repo}"));
        }
    }
    Ok(())
}

fn split_gitlab_host_and_project(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw
        .trim()
        .strip_prefix("https://")
        .or_else(|| raw.trim().strip_prefix("http://"))
        .unwrap_or(raw.trim())
        .trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() < 2 {
        return Err(format!("GitLab 目标路径无效：{raw}"));
    }
    let first = parts[0];
    let looks_like_host = first.contains('.') || first.contains(':');
    let (host, proj_parts) = if looks_like_host {
        if parts.len() < 3 {
            return Err(format!("GitLab 目标缺少项目路径：{raw}"));
        }
        let h = crate::mcp::normalize_gitlab_host(Some(first))?;
        (h, &parts[1..])
    } else {
        ("gitlab.com".to_owned(), &parts[..])
    };
    if !(2..=12).contains(&proj_parts.len()) {
        return Err(format!("GitLab 项目路径层级非法：{raw}"));
    }
    for p in proj_parts {
        if !valid_slug_segment(p) {
            return Err(format!("GitLab 项目路径含非法字符：{raw}"));
        }
    }
    Ok((host, proj_parts.join("/")))
}

fn valid_slug_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.starts_with('-')
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Validates a `github_comment` or `gitlab_comment` target + `reply_to` pair for preflight checks.
pub fn validate_comment_target(
    channel: ChannelKind,
    target_ref: &str,
    reply_to: Option<&str>,
) -> Result<String, String> {
    match channel {
        ChannelKind::GithubComment => {
            let t = parse_github_comment_target(target_ref, reply_to)?;
            Ok(format!("GitHub {}#{}", t.repo, t.number))
        }
        ChannelKind::GitlabComment => {
            let t = parse_gitlab_comment_target(target_ref, reply_to)?;
            Ok(format!(
                "GitLab {}/{}{}{}",
                t.host,
                t.project,
                t.kind.sigil(),
                t.iid
            ))
        }
        other => Err(format!("非 Git 评论渠道：{other:?}")),
    }
}

/// Subprocess invocation contract so unit tests can mock `gh` / `glab` deterministically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliRequest {
    pub bin: String,
    pub args: Vec<String>,
    pub envs: Vec<(String, String)>,
    pub stdin_json: String,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliExecError {
    NotFound(String),
    Timeout,
    Io(String),
}

pub trait GitCliRunner: Send + Sync {
    fn run<'a>(&'a self, req: CliRequest) -> BoxFut<'a, Result<CliOutput, CliExecError>>;
}

/// Real subprocess runner with cleared environment (keeping only safe runtime/auth vars).
#[derive(Debug, Default)]
pub struct SystemGitCliRunner;

impl GitCliRunner for SystemGitCliRunner {
    fn run<'a>(&'a self, req: CliRequest) -> BoxFut<'a, Result<CliOutput, CliExecError>> {
        Box::pin(async move {
            let mut cmd = Command::new(&req.bin);
            cmd.args(&req.args);
            cmd.env_clear();
            for key in [
                "PATH",
                "HOME",
                "USER",
                "LANG",
                "LC_ALL",
                "TMPDIR",
                "XDG_CONFIG_HOME",
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "GH_HOST",
                "GH_CONFIG_DIR",
                "GITLAB_TOKEN",
                "GITLAB_HOST",
                "GLAB_CONFIG_DIR",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "NO_PROXY",
                "http_proxy",
                "https_proxy",
                "no_proxy",
            ] {
                if let Ok(v) = std::env::var(key) {
                    cmd.env(key, v);
                }
            }
            for (k, v) in &req.envs {
                cmd.env(k, v);
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(CliExecError::NotFound(req.bin));
                }
                Err(e) => return Err(CliExecError::Io(e.to_string())),
            };

            if let Some(mut stdin) = child.stdin.take() {
                if let Err(e) = stdin.write_all(req.stdin_json.as_bytes()).await {
                    return Err(CliExecError::Io(format!("write stdin: {e}")));
                }
                drop(stdin);
            }

            let out = tokio::time::timeout(req.timeout, child.wait_with_output())
                .await
                .map_err(|_| CliExecError::Timeout)?
                .map_err(|e| CliExecError::Io(e.to_string()))?;

            Ok(CliOutput {
                exit_code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        })
    }
}

/// Outbox transport handling `ChannelKind::GithubComment` and `ChannelKind::GitlabComment`.
pub struct GitCommentTransport {
    home: PathBuf,
    timeout: Duration,
    runner: Arc<dyn GitCliRunner>,
    redactor: Redactor,
}

impl GitCommentTransport {
    pub fn new(home: PathBuf, redactor: Redactor) -> Self {
        Self {
            home,
            timeout: DEFAULT_TIMEOUT,
            runner: Arc::new(SystemGitCliRunner),
            redactor,
        }
    }

    #[cfg(test)]
    pub fn with_runner(home: PathBuf, runner: Arc<dyn GitCliRunner>) -> Self {
        Self {
            home,
            timeout: DEFAULT_TIMEOUT,
            runner,
            redactor: Redactor::new(Vec::<String>::new()),
        }
    }

    fn resolve_bins(&self) -> (String, String) {
        let cfg = SourcesConfig::load(&self.home)
            .ok()
            .flatten()
            .unwrap_or_default();
        (cfg.git.gh().to_owned(), cfg.git.glab().to_owned())
    }

    fn build_request(&self, msg: &OutboundMessage) -> Result<(CliRequest, String), SendError> {
        let (gh_bin, glab_bin) = self.resolve_bins();
        let stdin_json = json!({ "body": msg.body }).to_string();
        match msg.channel {
            ChannelKind::GithubComment => {
                let target =
                    parse_github_comment_target(&msg.target_ref, msg.meta.reply_to.as_deref())
                        .map_err(SendError::Permanent)?;
                let endpoint = format!("repos/{}/issues/{}/comments", target.repo, target.number);
                let req = CliRequest {
                    bin: gh_bin,
                    args: vec![
                        "api".into(),
                        "--method".into(),
                        "POST".into(),
                        endpoint,
                        "--input".into(),
                        "-".into(),
                    ],
                    envs: Vec::new(),
                    stdin_json,
                    timeout: self.timeout,
                };
                let prefix = format!("gh:{}#{}", target.repo, target.number);
                Ok((req, prefix))
            }
            ChannelKind::GitlabComment => {
                let target =
                    parse_gitlab_comment_target(&msg.target_ref, msg.meta.reply_to.as_deref())
                        .map_err(SendError::Permanent)?;
                let enc: String =
                    url::form_urlencoded::byte_serialize(target.project.as_bytes()).collect();
                let endpoint = format!(
                    "projects/{enc}/{}/{}/notes",
                    target.kind.api_segment(),
                    target.iid
                );
                let req = CliRequest {
                    bin: glab_bin,
                    args: vec![
                        "api".into(),
                        "--method".into(),
                        "POST".into(),
                        endpoint,
                        "-H".into(),
                        "Content-Type: application/json".into(),
                        "--input".into(),
                        "-".into(),
                    ],
                    envs: vec![("GITLAB_HOST".into(), target.host.clone())],
                    stdin_json,
                    timeout: self.timeout,
                };
                let prefix = format!(
                    "gl:{}/{}{}{}",
                    target.host,
                    target.project,
                    target.kind.sigil(),
                    target.iid
                );
                Ok((req, prefix))
            }
            other => Err(SendError::Permanent(format!(
                "git comment transport cannot send on {other:?}"
            ))),
        }
    }

    fn map_cli_error(&self, err: CliExecError) -> SendError {
        match err {
            CliExecError::NotFound(bin) => SendError::Auth {
                problem: AuthProblem::GitCliMissing,
                detail: format!("command not found: {bin}"),
            },
            CliExecError::Timeout => {
                SendError::Unknown("git comment command timed out before replying".into())
            }
            CliExecError::Io(e) => SendError::Transient(self.redactor.redact(&e)),
        }
    }

    fn map_nonzero_output(&self, out: &CliOutput) -> SendError {
        let combined = format!("{} {}", out.stderr, out.stdout);
        let redacted = self.redactor.redact(combined.trim());
        let lower = combined.to_ascii_lowercase();
        if lower.contains("401")
            || lower.contains("unauthorized")
            || lower.contains("not logged")
            || lower.contains("authentication")
            || lower.contains("gh auth login")
            || lower.contains("glab auth login")
            || lower.contains("token expired")
            || lower.contains("invalid_token")
            || lower.contains("no token")
        {
            return SendError::Auth {
                problem: AuthProblem::GitAuthExpired,
                detail: redacted,
            };
        }
        if lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("500")
            || lower.contains("502")
            || lower.contains("503")
            || lower.contains("504")
            || lower.contains("timed out")
            || lower.contains("connection refused")
            || lower.contains("connection reset")
            || lower.contains("temporary failure")
            || lower.contains("eof")
        {
            return SendError::Transient(redacted);
        }
        SendError::Permanent(redacted)
    }
}

fn extract_comment_ref(prefix: &str, stdout: &str, idem_key: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(stdout.trim()) {
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            return format!("{prefix}:comment:{id}");
        }
        if let Some(id) = v.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return format!("{prefix}:comment:{id}");
        }
        if let Some(url) = v
            .get("html_url")
            .or_else(|| v.get("web_url"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return url.to_owned();
        }
    }
    format!("{prefix}:sent:{idem_key}")
}

impl Transport for GitCommentTransport {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async move {
            let (req, prefix) = self.build_request(msg)?;
            let out = self
                .runner
                .run(req)
                .await
                .map_err(|e| self.map_cli_error(e))?;
            if out.exit_code == Some(0) {
                Ok(extract_comment_ref(&prefix, &out.stdout, &msg.idem_key))
            } else {
                Err(self.map_nonzero_output(&out))
            }
        })
    }

    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        // Git CLI auth is managed externally (`gh auth login` / `glab auth login`); return Ready
        // when the owner invokes auth_restored so parked rows can retry.
        Box::pin(async { AuthState::Ready })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use ut_protocol::api::views::OutboxMeta;

    struct FakeRunner {
        seen: Mutex<Vec<CliRequest>>,
        result: Mutex<Result<CliOutput, CliExecError>>,
    }

    impl FakeRunner {
        fn ok(stdout: &str) -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                result: Mutex::new(Ok(CliOutput {
                    exit_code: Some(0),
                    stdout: stdout.to_owned(),
                    stderr: String::new(),
                })),
            })
        }

        fn err_out(stderr: &str) -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                result: Mutex::new(Ok(CliOutput {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: stderr.to_owned(),
                })),
            })
        }

        fn exec_err(err: CliExecError) -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                result: Mutex::new(Err(err)),
            })
        }
    }

    impl GitCliRunner for FakeRunner {
        fn run<'a>(&'a self, req: CliRequest) -> BoxFut<'a, Result<CliOutput, CliExecError>> {
            self.seen.lock().unwrap().push(req);
            let res = self.result.lock().unwrap().clone();
            Box::pin(async move { res })
        }
    }

    fn msg(
        channel: ChannelKind,
        target_ref: &str,
        reply_to: Option<&str>,
        body: &str,
    ) -> OutboundMessage {
        OutboundMessage {
            outbox_id: "ob_1".into(),
            identity: Identity::Owner,
            channel,
            target_ref: target_ref.into(),
            meta: OutboxMeta {
                reply_to: reply_to.map(str::to_owned),
                ..OutboxMeta::default()
            },
            body: body.into(),
            idem_key: "idem_1".into(),
        }
    }

    #[test]
    fn parses_github_and_gitlab_targets_strictly() {
        assert_eq!(
            parse_github_comment_target("demo-org/harbor", Some("issue#12")).unwrap(),
            GithubCommentTarget {
                repo: "demo-org/harbor".into(),
                number: 12
            }
        );
        assert_eq!(
            parse_github_comment_target("demo-org/harbor", Some("pr#42")).unwrap(),
            GithubCommentTarget {
                repo: "demo-org/harbor".into(),
                number: 42
            }
        );
        assert_eq!(
            parse_github_comment_target("demo-org/harbor#9", None).unwrap(),
            GithubCommentTarget {
                repo: "demo-org/harbor".into(),
                number: 9
            }
        );
        assert!(parse_github_comment_target("demo-org/harbor#9", Some("issue#10")).is_err());
        assert!(parse_github_comment_target("-flag/harbor", Some("issue#1")).is_err());
        assert!(parse_github_comment_target("demo-org/harbor", None).is_err());

        assert_eq!(
            parse_gitlab_comment_target("gitlab.example.com/infra/sub/app", Some("mr!7")).unwrap(),
            GitlabCommentTarget {
                host: "gitlab.example.com".into(),
                project: "infra/sub/app".into(),
                kind: GitlabTargetKind::MergeRequest,
                iid: 7
            }
        );
        assert_eq!(
            parse_gitlab_comment_target("team/app#3", None).unwrap(),
            GitlabCommentTarget {
                host: "gitlab.com".into(),
                project: "team/app".into(),
                kind: GitlabTargetKind::Issue,
                iid: 3
            }
        );
        assert!(parse_gitlab_comment_target("team/app", Some("bad-ref")).is_err());
        assert!(parse_gitlab_comment_target("team/../app", Some("issue#1")).is_err());
    }

    #[tokio::test]
    async fn github_and_gitlab_send_pipe_body_over_stdin_json_and_classify_errors() {
        let dir = tempfile::tempdir().unwrap();
        let runner = FakeRunner::ok(r#"{"id": 98765, "html_url": "https://example.com/c/98765"}"#);
        let transport = GitCommentTransport::with_runner(dir.path().to_path_buf(), runner.clone());

        // Body starting with CLI flags passes safely in stdin JSON, never in argv.
        let res = transport
            .send(&msg(
                ChannelKind::GithubComment,
                "demo-org/harbor",
                Some("pr#18"),
                "--flag-like-body\n第二行",
            ))
            .await
            .unwrap();
        assert_eq!(res, "gh:demo-org/harbor#18:comment:98765");
        {
            let seen = runner.seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].bin, "gh");
            assert!(seen[0].args.contains(&"repos/demo-org/harbor/issues/18/comments".to_owned()));
            assert!(!seen[0].args.iter().any(|a| a.contains("flag-like-body")));
            assert!(seen[0].stdin_json.contains("--flag-like-body"));
        }

        // GitLab MR note sets GITLAB_HOST and URL-encodes nested project path.
        let gl_runner = FakeRunner::ok(r#"{"id": 54321}"#);
        let gl_transport =
            GitCommentTransport::with_runner(dir.path().to_path_buf(), gl_runner.clone());
        let gl_res = gl_transport
            .send(&msg(
                ChannelKind::GitlabComment,
                "gitlab.example.com/infra/sub/plan",
                Some("mr!2"),
                "已核对完成度",
            ))
            .await
            .unwrap();
        assert_eq!(
            gl_res,
            "gl:gitlab.example.com/infra/sub/plan!2:comment:54321"
        );
        {
            let gl_seen = gl_runner.seen.lock().unwrap();
            assert_eq!(gl_seen[0].bin, "glab");
            assert!(
                gl_seen[0]
                    .args
                    .contains(&"projects/infra%2Fsub%2Fplan/merge_requests/2/notes".to_owned())
            );
            assert_eq!(
                gl_seen[0].envs,
                vec![("GITLAB_HOST".to_owned(), "gitlab.example.com".to_owned())]
            );
        }

        // Error classifications.
        let missing = GitCommentTransport::with_runner(
            dir.path().to_path_buf(),
            FakeRunner::exec_err(CliExecError::NotFound("glab".into())),
        );
        assert!(matches!(
            missing
                .send(&msg(
                    ChannelKind::GitlabComment,
                    "team/app",
                    Some("issue#1"),
                    "hi"
                ))
                .await,
            Err(SendError::Auth {
                problem: AuthProblem::GitCliMissing,
                ..
            })
        ));

        let unauth = GitCommentTransport::with_runner(
            dir.path().to_path_buf(),
            FakeRunner::err_out("HTTP 401: Unauthorized; run `gh auth login`"),
        );
        assert!(matches!(
            unauth
                .send(&msg(
                    ChannelKind::GithubComment,
                    "demo-org/harbor",
                    Some("issue#1"),
                    "hi"
                ))
                .await,
            Err(SendError::Auth {
                problem: AuthProblem::GitAuthExpired,
                ..
            })
        ));

        let rate_limited = GitCommentTransport::with_runner(
            dir.path().to_path_buf(),
            FakeRunner::err_out("HTTP 429 rate limit exceeded"),
        );
        assert!(matches!(
            rate_limited
                .send(&msg(
                    ChannelKind::GithubComment,
                    "demo-org/harbor",
                    Some("issue#1"),
                    "hi"
                ))
                .await,
            Err(SendError::Transient(_))
        ));
    }
}
