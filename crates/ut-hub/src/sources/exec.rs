//! Running a source's command: no shell, a cleared environment (only what is passed in reaches the
//! child, never the hub's own variables), bounded time and bounded output. A child that runs over its
//! time or stdout budget is killed.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// Stderr kept for an error summary.
const STDERR_KEEP: usize = 8 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct CmdSpec {
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
    /// The child's whole environment besides [`base_env`].
    pub(crate) env: Vec<(String, String)>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) timeout: Duration,
    pub(crate) stdout_cap: usize,
}

impl CmdSpec {
    pub(crate) fn new(program: impl Into<String>, args: Vec<String>, timeout: Duration) -> Self {
        Self {
            program: program.into(),
            args,
            env: Vec::new(),
            cwd: None,
            timeout,
            stdout_cap: 8 * 1024 * 1024,
        }
    }

    pub(crate) fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }

    /// Passes the hub's value of `key` through when it is set.
    pub(crate) fn inherit(mut self, key: &str) -> Self {
        if let Some(v) = std::env::var_os(key).and_then(|v| v.into_string().ok()) {
            self.env.push((key.to_owned(), v));
        }
        self
    }
}

#[derive(Debug)]
pub(crate) struct CmdOutput {
    pub(crate) stdout: Vec<u8>,
    /// Stdout went over `stdout_cap`; the child was killed and `stdout` holds the first `cap` bytes.
    pub(crate) truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CmdError {
    #[error("{0} not installed")]
    NotFound(String),
    #[error("could not start {program}: {msg}")]
    Spawn { program: String, msg: String },
    #[error("timed out after {0} s")]
    Timeout(u64),
    /// `stderr` is raw: callers redact and shorten it before it goes anywhere.
    #[error("exited with {code:?}")]
    Failed { code: Option<i32>, stderr: String },
}

/// `PATH`, `HOME`, `LANG` of the hub: enough for a CLI to find itself and its own login.
fn base_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in ["PATH", "HOME", "LANG", "TMPDIR"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    if std::env::var_os("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }
}

pub(crate) async fn run(spec: &CmdSpec) -> Result<CmdOutput, CmdError> {
    let mut cmd = Command::new(&spec.program);
    base_env(&mut cmd);
    cmd.args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = &spec.cwd {
        cmd.current_dir(dir);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(CmdError::NotFound(spec.program.clone()));
        }
        Err(e) => {
            return Err(CmdError::Spawn {
                program: spec.program.clone(),
                msg: e.to_string(),
            });
        }
    };
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.start_kill();
        return Err(CmdError::Spawn {
            program: spec.program.clone(),
            msg: "no pipes".into(),
        });
    };
    let cap = spec.stdout_cap;
    let outcome =
        tokio::time::timeout(spec.timeout, collect(&mut child, stdout, stderr, cap)).await;
    match outcome {
        Ok(Ok((status, out, err))) => {
            let truncated = out.len() > cap;
            if truncated {
                let mut out = out;
                out.truncate(cap);
                return Ok(CmdOutput {
                    stdout: out,
                    truncated,
                });
            }
            if status.success() {
                Ok(CmdOutput {
                    stdout: out,
                    truncated: false,
                })
            } else {
                let err_str = String::from_utf8_lossy(&err).into_owned();
                let has_meaningful_err = err_str
                    .lines()
                    .map(str::trim)
                    .any(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("tip:"));
                let detail = if has_meaningful_err {
                    err_str
                } else {
                    let out_str = String::from_utf8_lossy(&out);
                    let kept: String = out_str.chars().take(STDERR_KEEP).collect();
                    if kept.trim().is_empty() {
                        err_str
                    } else {
                        kept
                    }
                };
                Err(CmdError::Failed {
                    code: status.code(),
                    stderr: detail,
                })
            }
        }
        Ok(Err(e)) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Err(CmdError::Spawn {
                program: spec.program.clone(),
                msg: e.to_string(),
            })
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Err(CmdError::Timeout(spec.timeout.as_secs()))
        }
    }
}

/// Reads stdout (up to `cap + 1` bytes; one more drops both pipes and kills the child so a forked
/// grandchild cannot keep stderr open until timeout) and stderr (first [`STDERR_KEEP`] bytes, the rest
/// drained so the child never blocks on a full pipe), then reaps the child.
async fn collect(
    child: &mut Child,
    mut stdout: impl AsyncRead + Unpin,
    mut stderr: impl AsyncRead + Unpin,
    cap: usize,
) -> std::io::Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut out_done = false;
    let mut err_done = false;
    let mut out_buf = [0u8; 8192];
    let mut err_buf = [0u8; 4096];
    let limit = cap.saturating_add(1);
    while !out_done || !err_done {
        tokio::select! {
            res = stdout.read(&mut out_buf), if !out_done => {
                let n = res?;
                if n == 0 {
                    out_done = true;
                } else {
                    let take = n.min(limit - out.len());
                    out.extend_from_slice(&out_buf[..take]);
                    if out.len() > cap {
                        break;
                    }
                }
            }
            res = stderr.read(&mut err_buf), if !err_done => {
                let n = res?;
                if n == 0 {
                    err_done = true;
                } else if err.len() < STDERR_KEEP {
                    let take = n.min(STDERR_KEEP - err.len());
                    err.extend_from_slice(&err_buf[..take]);
                }
            }
        }
    }
    // Close our pipe ends before reaping so any grandchild writing stdout gets SIGPIPE.
    drop(stdout);
    drop(stderr);
    if out.len() > cap {
        let _ = child.start_kill();
    }
    let status = child.wait().await?;
    Ok((status, out, err))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str, secs: u64) -> CmdSpec {
        CmdSpec::new(
            "/bin/sh",
            vec!["-c".into(), script.into()],
            Duration::from_secs(secs),
        )
    }

    #[tokio::test]
    async fn env_is_cleared_and_passed_values_arrive() {
        // CARGO_PKG_NAME is set for the test process; the child must not see it.
        let out =
            run(&sh("printf '%s|%s' \"$FOO\" \"${CARGO_PKG_NAME:-none}\"", 5).env("FOO", "bar"))
                .await
                .unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "bar|none");
    }

    #[tokio::test]
    async fn failures_timeouts_missing_and_overflow() {
        match run(&sh("echo oops >&2; exit 3", 5)).await {
            Err(CmdError::Failed { code, stderr }) => {
                assert_eq!(code, Some(3));
                assert!(stderr.contains("oops"));
            }
            other => panic!("{other:?}"),
        }
        let started = std::time::Instant::now();
        assert_eq!(
            run(&sh("sleep 30", 1)).await.unwrap_err(),
            CmdError::Timeout(1)
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(matches!(
            run(&CmdSpec::new(
                "/nonexistent/ut-plugin",
                vec![],
                Duration::from_secs(1)
            ))
            .await,
            Err(CmdError::NotFound(_))
        ));
        let mut spec = sh("yes ut-line; true", 10);
        spec.stdout_cap = 1000;
        let out = run(&spec).await.unwrap();
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), 1000);
    }
}
