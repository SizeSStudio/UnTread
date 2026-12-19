//! S1 wiring end to end with the real binaries: `ut-relay` + `ut-hub` (empty `UT_HOME`, no Feishu) +
//! `ut-node` (agent = S0's `fake-acp`) + a headless `ut-client` session, everything on loopback in a
//! `TempDir`. Nothing here talks to a live system.
//!
//! The binaries come from the workspace target dir (`cargo test --workspace` builds them first; set
//! `UT_E2E_BIN_DIR` to point elsewhere). A missing binary, or one older than its crate's (or
//! `ut-protocol`'s) `.rs` sources, fails the test with what to build.
//!
//! 1. `relay_restart_mcp_blob_and_no_event_loss`: pair desktop and node through the relay, give the
//!    node the seat, run a turn on `console:main` whose agent calls `tools/list` and `tools/call`
//!    through the node's MCP bridge → relay → hub, upload a > 1 MiB blob, then kill the relay mid-turn
//!    and start it again: the turn's text on the hub has every chunk exactly once, in order.
//! 2. `seat_epoch_fence`: freeze the seat node past the takeover; the hub moves the epoch on, the old
//!    epoch's late chunks never land, and after the node comes back a new run goes through.

// Drives processes with POSIX signals (`kill -STOP/-CONT/-TERM`).
#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use ut_client::hub_link::{PairingTask, Pumped, Reconnector, RelayHubTransport};
use ut_client::keystore::DeviceKeyStore;
use ut_client::pairing::parse_invite_link;
use ut_client::platform::KeystoreBackend;
use ut_client::session::{ClientSession, default_desktop_version};
use ut_client::transport::TransportTimeouts;
use ut_protocol::api::types::{DeviceId, Epoch, LaneId, RunId};
use ut_protocol::api::views::ProjectEventCategory;
use ut_protocol::api::{Command as ApiCommand, Query, QueryResult};
use ut_protocol::relay_deploy::spool::CHUNK_DATA_BYTES;

const MAIN: &str = "console:main";
/// Chunks per turn; the relay is killed while they stream.
const CHUNKS: usize = 12;

// ------------------------------------------------------------------ processes

fn bin_dir() -> PathBuf {
    std::env::var_os("UT_E2E_BIN_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug"),
        PathBuf::from,
    )
}

fn bin(name: &str) -> PathBuf {
    let p = bin_dir().join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        p.exists(),
        "{} missing: run `cargo build --workspace --bins` (or `cargo test --workspace`) first",
        p.display()
    );
    // These tests run whatever sits in the target dir; a binary older than its sources would test the
    // wrong code and still pass. (`cargo test -p ut-client` alone does not rebuild other packages'
    // binaries, and a test can't run cargo itself: cargo holds the build lock while tests run.)
    if std::env::var_os("UT_E2E_BIN_DIR").is_none() {
        let built = mtime(&p);
        let krate = match name {
            "ut" => "ut-hub",
            "fake-acp" => "ut-node",
            other => other,
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        // The `.rs` sources cargo itself watches by mtime for these binaries (manifests and the lock
        // file are fingerprinted by content, so a checkout that only touches them is not "newer").
        for src in [
            root.join("crates").join(krate).join("src"),
            root.join("crates/ut-protocol/src"),
        ] {
            if let Some((newer, at)) = newest(&src)
                && at > built
            {
                panic!(
                    "{} is older than {}: run `cargo build --workspace --bins` (or `cargo test --workspace`) first",
                    p.display(),
                    newer.display()
                );
            }
        }
    }
    p
}

fn mtime(p: &Path) -> std::time::SystemTime {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::UNIX_EPOCH)
}

/// The newest `.rs` file under `p`.
fn newest(p: &Path) -> Option<(PathBuf, std::time::SystemTime)> {
    let meta = std::fs::metadata(p).ok()?;
    if meta.is_file() {
        return Some((p.to_owned(), meta.modified().ok()?));
    }
    let mut best: Option<(PathBuf, std::time::SystemTime)> = None;
    for e in std::fs::read_dir(p).ok()?.flatten() {
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        let pick = if path.is_dir() {
            newest(&path)
        } else if name.ends_with(".rs") {
            Some((path.clone(), mtime(&path)))
        } else {
            None
        };
        if let Some(c) = pick
            && best.as_ref().is_none_or(|b| c.1 > b.1)
        {
            best = Some(c);
        }
    }
    best
}

fn log_dir(tmp: &Path) -> PathBuf {
    std::env::var_os("UT_E2E_LOG_DIR").map_or_else(|| tmp.to_path_buf(), PathBuf::from)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port")
        .port()
}

/// A child with its stdout+stderr captured to a file and its stdout lines kept for waiting on.
struct Proc {
    name: &'static str,
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
    log: PathBuf,
}

impl Proc {
    fn spawn(name: &'static str, mut cmd: Command, logs: &Path) -> Self {
        // Tests in this binary run in parallel in one process: a counter keeps their logs apart.
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let log = logs.join(format!("{name}-{}-{n}.log", std::process::id()));
        let err = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .expect("log file");
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(err))
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {name}: {e}"));
        let lines = Arc::new(Mutex::new(Vec::new()));
        let out = child.stdout.take().expect("stdout");
        let l = lines.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(out).lines();
            while let Ok(Some(line)) = r.next_line().await {
                l.lock().unwrap().push(line);
            }
        });
        Self {
            name,
            child,
            lines,
            log,
        }
    }

    async fn wait_line(&self, needle: &str, limit: Duration) -> String {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(l) = self
                .lines
                .lock()
                .unwrap()
                .iter()
                .find(|l| l.contains(needle))
            {
                return l.clone();
            }
            assert!(
                Instant::now() < deadline,
                "{}: no `{needle}` within {limit:?}\n{}",
                self.name,
                self.tail()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The whole log, ANSI colours stripped (tracing colours its fields even into a file).
    fn log_text(&self) -> String {
        strip_ansi(&std::fs::read_to_string(&self.log).unwrap_or_default())
    }

    fn tail(&self) -> String {
        let s = std::fs::read_to_string(&self.log).unwrap_or_default();
        let lines: Vec<&str> = s.lines().collect();
        lines[lines.len().saturating_sub(40)..].join("\n")
    }

    fn pid(&self) -> u32 {
        self.child.id().expect("running")
    }

    /// SIGTERM first so `ut-node` runs its shutdown (kills the agents' process groups), then SIGKILL.
    async fn stop(mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            let _ = std::process::Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status();
            if tokio::time::timeout(Duration::from_secs(5), self.child.wait())
                .await
                .is_ok()
            {
                return;
            }
        }
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            // CSI: ESC [ … final byte in @..~
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn signal(pid: u32, sig: &str) {
    let ok = std::process::Command::new("kill")
        .args([sig, &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "kill {sig} {pid}");
}

fn write_private(path: &Path, body: &str) {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).expect("dir");
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .expect("file");
    f.write_all(body.as_bytes()).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

async fn wait_for(limit: Duration, what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ------------------------------------------------------------------ the stack

struct Timing {
    heartbeat_ms: u32,
    lease_ms: u32,
    takeover_ms: u32,
}

struct Stack {
    dir: TempDir,
    ut_home: PathBuf,
    relay_port: u16,
    relay_cfg: PathBuf,
    relay: Option<Proc>,
    hub: Option<Proc>,
    node: Option<Proc>,
    hub_id: String,
    /// How `ut-node run` was started, to start it again (a node restart).
    node_run: Option<NodeRun>,
}

/// `ut-node run` arguments for a paired node.
struct NodeRun {
    relay: String,
    hub_pub: String,
    device: DeviceId,
    identity: PathBuf,
    agy: PathBuf,
    node_home: PathBuf,
    agent_home: PathBuf,
}

impl Stack {
    /// Process logs: the temp dir, or `UT_E2E_LOG_DIR` to keep them after a failure.
    fn logs(&self) -> PathBuf {
        log_dir(self.dir.path())
    }

    fn start_relay(&mut self) {
        let mut cmd = Command::new(bin("ut-relay"));
        cmd.args(["--config", self.relay_cfg.to_str().unwrap()])
            .env(
                "RUST_LOG",
                std::env::var("UT_E2E_LOG").unwrap_or_else(|_| "info".into()),
            );
        self.relay = Some(Proc::spawn("relay", cmd, &self.logs()));
    }

    async fn wait_relay(&self) {
        let port = self.relay_port;
        let deadline = Instant::now() + Duration::from_secs(15);
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            assert!(
                Instant::now() < deadline,
                "relay not listening\n{}",
                self.relay.as_ref().map(Proc::tail).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn dump(&self) -> String {
        [&self.relay, &self.hub, &self.node]
            .iter()
            .filter_map(|p| p.as_ref())
            .map(|p| format!("--- {} ---\n{}", p.name, p.tail()))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Boots relay + hub from an empty `UT_HOME`: a first hub start creates `hub.key` and the rest, the
/// relay is configured with the `hub_id` it printed, then the hub restarts against the relay.
async fn boot(t: &Timing) -> Stack {
    let dir = TempDir::new().expect("tempdir");
    let ut_home = dir.path().join("ut-home");
    std::fs::create_dir_all(&ut_home).expect("ut home");
    let home = dir.path().to_path_buf();
    let hub_env = |cmd: &mut Command| {
        // Clients use the relay. Let the hub bind atomically so parallel tests can't take its port.
        cmd.env("UT_HOME", &ut_home)
            .env("UT_LOOPBACK", "127.0.0.1:0")
            .env("UT_TAILSCALE_DIRECT", "off")
            .env("UT_TZ", "UTC")
            .env("UT_HEARTBEAT_MS", t.heartbeat_ms.to_string())
            .env("UT_LEASE_MS", t.lease_ms.to_string())
            .env("UT_SEAT_TAKEOVER_MS", t.takeover_ms.to_string())
            .env("HOME", &home)
            .env(
                "RUST_LOG",
                std::env::var("UT_E2E_LOG").unwrap_or_else(|_| "info".into()),
            );
    };

    // 1. First start, no relay: everything is created from nothing.
    let mut cmd = Command::new(bin("ut-hub"));
    hub_env(&mut cmd);
    let first = Proc::spawn("hub-first", cmd, &log_dir(dir.path()));
    let up = first.wait_line("hub up", Duration::from_secs(20)).await;
    let hub_id = up
        .split(", hub ")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .expect("hub id in `hub up`")
        .to_owned();
    assert_eq!(hub_id.len(), 32, "{up}");
    first.stop().await;
    // Its pairing link points at loopback; the relay-backed hub writes a new one.
    let _ = std::fs::remove_file(ut_home.join("pair-link"));

    // 2. Relay registered for this hub.
    let token: String = (0..32)
        .map(|i| format!("{:02x}", (i * 37 + 11) % 256))
        .collect();
    write_private(&ut_home.join("config/relay.token"), &format!("{token}\n"));
    let relay_port = free_port();
    let relay_cfg = dir.path().join("relay.yaml");
    let digest: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::write(
        &relay_cfg,
        format!(
            "listen: 127.0.0.1:{relay_port}\ntrust_proxy: false\nhubs:\n  - hub_id: {hub_id}\n    token_sha256: {digest}\nlimits:\n  conn_per_min: 100000\n"
        ),
    )
    .expect("relay.yaml");
    let hub_env_relay = |cmd: &mut Command| {
        hub_env(cmd);
        cmd.env("UT_RELAY_URL", format!("ws://127.0.0.1:{relay_port}"));
    };
    let mut cmd = Command::new(bin("ut-hub"));
    hub_env_relay(&mut cmd);
    let mut stack = Stack {
        dir,
        ut_home: ut_home.clone(),
        relay_port,
        relay_cfg,
        relay: None,
        hub: None,
        node: None,
        hub_id,
        node_run: None,
    };
    stack.start_relay();
    stack.wait_relay().await;

    // 3. The hub again, now with the relay (command built above, before `dir` moved).
    let hub = Proc::spawn("hub", cmd, &stack.logs());
    hub.wait_line("hub up", Duration::from_secs(20)).await;
    stack.hub = Some(hub);
    stack
}

/// The desktop: paired over the relay with the hub's own first pairing link, then a live session.
struct Desktop {
    session: ClientSession<RelayHubTransport>,
    rec: Reconnector,
    profile: ut_client::connection::HubProfile,
    dev: DeviceId,
}

impl Desktop {
    fn pump(&mut self) -> Pumped {
        self.rec.pump(&mut self.session)
    }

    async fn pump_until(
        &mut self,
        limit: Duration,
        what: &str,
        mut done: impl FnMut(&mut Self) -> bool,
    ) {
        let deadline = Instant::now() + limit;
        loop {
            self.pump();
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "desktop: timed out waiting for {what}; state {:?}",
                self.session.connection.state()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn query_result(&mut self, query: Query, what: &str) -> QueryResult {
        self.session.query(query.clone()).expect("query");
        let mut result = None;
        self.pump_until(Duration::from_secs(20), what, |d| {
            for reply in d.session.take_view_replies() {
                if let ut_client::session::ViewReply::Ok {
                    query: reply_query,
                    result: reply_result,
                } = reply
                    && reply_query == query
                {
                    result = Some(reply_result);
                }
            }
            result.is_some()
        })
        .await;
        result.expect("query result")
    }

    async fn wait_write(&mut self, op_id: &ut_protocol::api::types::ClientOpId, what: &str) {
        self.pump_until(Duration::from_secs(20), what, |d| {
            for outcome in d.session.take_write_outcomes() {
                match outcome {
                    ut_client::write_queue::WriteOutcome::Committed { op_id: id, .. }
                    | ut_client::write_queue::WriteOutcome::AckedPendingStream {
                        op_id: id, ..
                    } if &id == op_id => return true,
                    ut_client::write_queue::WriteOutcome::Failed {
                        op_id: id, error, ..
                    } if &id == op_id => panic!("{what} failed: {error:?}"),
                    _ => {}
                }
            }
            false
        })
        .await;
    }

    fn seat_epoch(&self) -> Option<(Epoch, Option<DeviceId>)> {
        self.session
            .store
            .seat
            .as_ref()
            .map(|s| (s.epoch, s.holder.clone()))
    }

    /// Text of every item of `run` on the main lane, in timeline order.
    fn run_text(&self, run: &RunId) -> String {
        self.session
            .store
            .items_for_lane(&LaneId::from(MAIN))
            .iter()
            .filter(|i| i.run_id.as_ref() == Some(run))
            .filter_map(|i| i.text.clone())
            .collect()
    }

    fn runs(&self) -> Vec<RunId> {
        let mut v: Vec<RunId> = Vec::new();
        for i in self.session.store.items_for_lane(&LaneId::from(MAIN)) {
            if let Some(r) = &i.run_id
                && !v.contains(r)
            {
                v.push(r.clone());
            }
        }
        v
    }

    /// Posts `text` to the main lane and returns the new run once its last chunk is on the hub.
    async fn run_turn(&mut self, text: &str, limit: Duration, last: &str) -> RunId {
        let before = self.runs();
        self.session
            .send_command(ApiCommand::ThreadSend {
                lane: LaneId::from(MAIN),
                text: text.to_owned(),
                attachments: vec![],
                mode: None,
            })
            .expect("send");
        let deadline = Instant::now() + limit;
        let mut next_load = Instant::now();
        loop {
            self.pump();
            if Instant::now() >= next_load {
                let _ = self.session.load_thread(LaneId::from(MAIN));
                next_load = Instant::now() + Duration::from_millis(400);
            }
            if let Some(run) = self.runs().into_iter().find(|r| !before.contains(r))
                && self.run_text(&run).contains(last)
                && self.session.store.runs.get(&run).is_some_and(|r| {
                    matches!(
                        r.status,
                        ut_protocol::api::views::RunStatus::Done
                            | ut_protocol::api::views::RunStatus::Failed
                            | ut_protocol::api::views::RunStatus::Stopped
                            | ut_protocol::api::views::RunStatus::Interrupted
                    )
                })
            {
                return run;
            }
            assert!(
                Instant::now() < deadline,
                "turn `{text}` did not finish (`{last}`)"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn pair_desktop(stack: &Stack, key_store: &DeviceKeyStore) -> Desktop {
    let link_path = stack.ut_home.join("pair-link");
    wait_for(
        Duration::from_secs(20),
        "the hub's first pairing link",
        || std::fs::read_to_string(&link_path).is_ok_and(|s| s.contains("relay=")),
    )
    .await;
    let link = std::fs::read_to_string(&link_path).expect("pair-link");
    let invite = parse_invite_link(link.trim()).expect("invite");
    assert_eq!(invite.hub_id.0, stack.hub_id);
    let task = PairingTask::start(
        &tokio::runtime::Handle::current(),
        invite,
        "e2e-desktop".into(),
        "macos".into(),
        key_store.clone(),
        Duration::from_secs(20),
    );
    let paired = loop {
        if let Some(r) = task.try_take() {
            break r.expect("desktop pairing");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    connect_desktop(paired.profile.clone(), paired.device_id.clone(), key_store).await
}

/// A live desktop session for an already paired device (a client restart reuses this).
async fn connect_desktop(
    profile: ut_client::connection::HubProfile,
    dev: DeviceId,
    key_store: &DeviceKeyStore,
) -> Desktop {
    let timeouts = TransportTimeouts {
        connect: Duration::from_secs(10),
        handshake: Duration::from_secs(10),
        beat: Duration::from_secs(60),
    };
    let t = RelayHubTransport::connect(&profile.endpoint, &profile.hub_id, timeouts)
        .await
        .expect("desktop connect");
    let mut session = ClientSession::new(profile.clone(), default_desktop_version(), t, None);
    let kp = key_store.load(&profile.hub_id).expect("device key");
    let signer_dev = dev.clone();
    session.set_challenge_signer(Box::new(move |ch, h| {
        kp.sign_challenge(signer_dev.clone(), h, ch)
            .map_err(|e| e.to_string())
    }));
    session.begin_connect().expect("hello");
    let rec = Reconnector::new(
        tokio::runtime::Handle::current(),
        profile.endpoint.clone(),
        profile.hub_id.clone(),
        timeouts,
    );
    let mut d = Desktop {
        session,
        rec,
        profile,
        dev,
    };
    d.pump_until(Duration::from_secs(20), "desktop connected", |d| {
        d.session.connection.state().is_connected()
    })
    .await;
    d
}

/// Pairs a node with `ut pair-link --node` + `ut-node pair`, then runs `ut-node run` with `fake-acp`
/// as its `agy`. Returns the node's device id.
async fn start_node(stack: &mut Stack, turn: &serde_json::Value) -> DeviceId {
    start_node_script(stack, serde_json::json!({ "turns": [turn] })).await
}

/// [`start_node`] with a whole `fake-acp` script (turns plus options).
async fn start_node_script(stack: &mut Stack, script: serde_json::Value) -> DeviceId {
    let node_home = stack.dir.path().join("node-home");
    std::fs::create_dir_all(&node_home).expect("node home");
    // The agent's env is an allowlist; fake-acp finds its script in $HOME.
    std::fs::write(node_home.join(".fake-acp.json"), script.to_string()).expect("script");
    start_node_with(stack, bin("fake-acp"), node_home.clone(), node_home).await
}

/// Pairs and runs `ut-node` with `agy` as its agent; the agent (and the node process) see `agent_home`
/// as `$HOME` — a temp dir for `fake-acp`, the real home for a logged-in `agy` in the live test.
async fn start_node_with(
    stack: &mut Stack,
    agy: PathBuf,
    node_home: PathBuf,
    agent_home: PathBuf,
) -> DeviceId {
    let out = Command::new(bin("ut"))
        .args(["pair-link", "--node"])
        .env("UT_HOME", &stack.ut_home)
        .output()
        .await
        .expect("ut pair-link");
    assert!(
        out.status.success(),
        "ut pair-link --node: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let link = std::fs::read_to_string(stack.ut_home.join("pair-link")).expect("node link");
    let url = url::Url::parse(link.trim()).expect("link url");
    let q = |k: &str| {
        url.query_pairs()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_else(|| panic!("link has no {k}"))
    };
    let (relay, hub_pub) = (q("relay"), q("pub"));
    let invite_file = stack.dir.path().join("node-invite");
    write_private(&invite_file, url.fragment().expect("secret"));
    let identity = node_home.join("identity.key");

    let out = Command::new(bin("ut-node"))
        .args([
            "pair",
            "--relay",
            &relay,
            "--hub-key",
            &hub_pub,
            "--name",
            "e2e-node",
        ])
        .arg("--invite-file")
        .arg(&invite_file)
        .arg("--identity")
        .arg(&identity)
        .arg("--home")
        .arg(&node_home)
        .env("HOME", &agent_home)
        .output()
        .await
        .expect("ut-node pair");
    assert!(
        out.status.success(),
        "ut-node pair: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let res: serde_json::Value = serde_json::from_slice(&out.stdout).expect("pair result json");
    assert_eq!(res["status"], "paired", "{res}");
    let device = DeviceId(res["device_id"].as_str().expect("device_id").to_owned());

    stack.node_run = Some(NodeRun {
        relay,
        hub_pub,
        device: device.clone(),
        identity,
        agy,
        node_home,
        agent_home,
    });
    stack.run_node();
    device
}

impl Stack {
    /// Starts `ut-node run` for the paired node (again, after a stop: a node restart).
    fn run_node(&mut self) {
        let n = self.node_run.as_ref().expect("a paired node");
        let mut cmd = Command::new(bin("ut-node"));
        cmd.args([
            "run",
            "--relay",
            &n.relay,
            "--hub-key",
            &n.hub_pub,
            "--device-id",
            &n.device.0,
        ])
        .args(["--expect-hub", &self.hub_id])
        .arg("--identity")
        .arg(&n.identity)
        .arg("--agy")
        .arg(&n.agy)
        .arg("--home")
        .arg(&n.node_home)
        .arg("--cache")
        .arg(n.node_home.join("cache"))
        .env("HOME", &n.agent_home)
        .env(
            "RUST_LOG",
            std::env::var("UT_E2E_LOG").unwrap_or_else(|_| "info".into()),
        );
        self.node = Some(Proc::spawn("node", cmd, &self.logs()));
    }
}

/// Seat to `node` (the owner ranks it first) and wait until the hub has granted it.
async fn give_seat(d: &mut Desktop, node: &DeviceId) -> Epoch {
    d.session
        .send_command(ApiCommand::NodeSettings {
            device: node.clone(),
            max_parallel: None,
            seat_rank: Some(1),
        })
        .expect("node settings");
    let mut epoch = 0;
    d.pump_until(
        Duration::from_secs(40),
        "the seat on the node",
        |d| match d.seat_epoch() {
            Some((e, Some(h))) if &h == node => {
                epoch = e;
                true
            }
            _ => false,
        },
    )
    .await;
    epoch
}

fn chunk_turn(sleep_ms: u64) -> Vec<serde_json::Value> {
    let mut steps = Vec::new();
    for i in 1..=CHUNKS {
        steps.push(serde_json::json!({ "chunk": format!("<c{i:02}>") }));
        steps.push(serde_json::json!({ "sleep_ms": sleep_ms }));
    }
    steps
}

fn assert_each_chunk_once(text: &str) {
    let mut last = 0;
    for i in 1..=CHUNKS {
        let tag = format!("<c{i:02}>");
        assert_eq!(
            text.matches(&tag).count(),
            1,
            "{tag} must appear once in {text:?}"
        );
        let at = text.find(&tag).unwrap();
        assert!(at >= last, "{tag} out of order in {text:?}");
        last = at;
    }
}

// ------------------------------------------------------------------ tests

/// Exercises the folio and KB query replies through the real relay + Noise + hub path. In
/// particular, the two formerly unserializable internally-tagged `QueryResult` variants must make
/// it back to this client without dropping the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn folio_queries_roundtrip_over_live_noise() {
    let stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;

        let project_dir = stack.dir.path().join("folio-wire-project");
        std::fs::create_dir_all(&project_dir).expect("project dir");
        let add_op = d
            .session
            .send_command(ApiCommand::ProjectAdd {
                path: project_dir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            })
            .expect("project add");
        d.wait_write(&add_op, "ProjectAdd").await;
        let mut project_id = None;
        d.pump_until(Duration::from_secs(20), "project view", |d| {
            project_id = d
                .session
                .store
                .projects
                .values()
                .find(|p| p.name == "folio-wire-project")
                .map(|p| p.id.clone());
            project_id.is_some()
        })
        .await;
        let project_id = project_id.expect("project id");

        let summary = "由真实 Noise 查询验证的项目摘要";
        let definition_op = d
            .session
            .send_command(ApiCommand::ProjectDefinitionSet {
                project: project_id.clone(),
                summary: summary.into(),
            })
            .expect("project definition");
        d.wait_write(&definition_op, "ProjectDefinitionSet").await;
        d.pump_until(Duration::from_secs(20), "project summary", |d| {
            d.session
                .store
                .projects
                .get(&project_id)
                .and_then(|p| p.summary.as_deref())
                == Some(summary)
        })
        .await;

        let note = "真实线路备注";
        let note_op = d
            .session
            .send_command(ApiCommand::ProjectNoteAdd {
                project: project_id.clone(),
                text: note.into(),
                category: ProjectEventCategory::Note,
            })
            .expect("project note");
        d.wait_write(&note_op, "ProjectNoteAdd").await;

        let briefing_op = d
            .session
            .send_command(ApiCommand::BriefingRefresh)
            .expect("briefing refresh");
        d.wait_write(&briefing_op, "BriefingRefresh").await;

        let briefing = d.query_result(Query::TodayBriefing, "today briefing").await;
        let QueryResult::TodayBriefing(reply) = briefing else {
            panic!("wrong briefing result");
        };
        let briefing = reply.briefing.expect("non-empty briefing");
        assert!(!briefing.verdict.is_empty());

        let project_events = d
            .query_result(
                Query::ProjectEvents {
                    project: Some(project_id.clone()),
                    limit: Some(20),
                },
                "project events",
            )
            .await;
        let QueryResult::ProjectEvents(reply) = project_events else {
            panic!("wrong project events result");
        };
        assert!(reply.events.iter().any(|event| event.summary == note));

        let unassigned = d
            .query_result(
                Query::ProjectEvents {
                    project: None,
                    limit: Some(20),
                },
                "unassigned events",
            )
            .await;
        let QueryResult::ProjectEvents(reply) = unassigned else {
            panic!("wrong unassigned events result");
        };
        assert!(reply.events.iter().all(|event| event.project_id.is_none()));

        let overview = d.query_result(Query::KbOverview, "KB overview").await;
        assert!(matches!(overview, QueryResult::KbOverview(_)));
        let search = d
            .query_result(
                Query::KbSearch {
                    query: "folio".into(),
                    domain: None,
                    limit: Some(10),
                },
                "KB search",
            )
            .await;
        assert!(matches!(search, QueryResult::KbSearch(_)));
    })
    .await;
    if let Err(error) = res {
        panic!("folio wire test timed out: {error}\n{}", stack.dump());
    }
}

/// Live bug (owner could not see their own messages): on the real hub `ThreadSend` must stream the
/// timeline entry (`item in:<id>`, kind `user`, full text) to a connected client without any
/// `load_thread`, and a fresh client that reloads the thread must still see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thread_send_shows_the_owner_message_live_and_after_reload() {
    use ut_protocol::api::views::ItemKind;
    let stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(120), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let lane = LaneId::from(MAIN);
        // Longer than an `input` preview, so only the real `item` (not the preview stand-in) passes.
        let text = format!("在这里面对话要看得到我说了啥：{}", "完整正文".repeat(60));
        let user_text = |d: &Desktop| -> Option<String> {
            d.session
                .store
                .items_for_lane(&lane)
                .iter()
                .find(|i| i.kind == ItemKind::User && i.id.0.starts_with("in:"))
                .and_then(|i| i.text.clone())
        };
        assert_eq!(user_text(&d), None, "fresh hub has no messages yet");

        let op = d
            .session
            .send_command(ApiCommand::ThreadSend {
                lane: lane.clone(),
                text: text.clone(),
                attachments: vec![],
                mode: None,
            })
            .expect("send");
        d.wait_write(&op, "ThreadSend").await;
        // a) Live delta only: no `load_thread` anywhere before this.
        d.pump_until(Duration::from_secs(20), "live user item", |d| {
            user_text(d).as_deref() == Some(text.as_str())
        })
        .await;

        // b) A restarted client (empty store) reloads the thread and still sees it in full.
        let (profile, dev) = (d.profile.clone(), d.dev.clone());
        drop(d);
        let mut fresh = connect_desktop(profile, dev, &key_store).await;
        fresh
            .session
            .load_thread(lane.clone())
            .expect("load thread");
        fresh
            .pump_until(Duration::from_secs(20), "reloaded user item", |d| {
                user_text(d).as_deref() == Some(text.as_str())
            })
            .await;
        let users = fresh
            .session
            .store
            .items_for_lane(&lane)
            .iter()
            .filter(|i| i.kind == ItemKind::User)
            .count();
        assert_eq!(users, 1, "the message shows exactly once");
    })
    .await;
    if let Err(error) = res {
        panic!(
            "user message wire test timed out: {error}\n{}",
            stack.dump()
        );
    }
}

/// Wave 5 (PR 22) against the real hub: `Query::SkillsList` sees the project's skills ahead of the
/// user's, `ThreadCreate { branch, worktree: true }` keeps both on the thread, and `ThreadHandoff`
/// opens a sibling thread (same directory and branch) whose first entry is the handoff note.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skills_list_branch_worktree_thread_and_handoff_roundtrip_on_real_hub() {
    use ut_client::write_queue::WriteOutcome;
    use ut_protocol::api::WriteResult;
    use ut_protocol::api::types::ClientOpId;
    use ut_protocol::api::views::ItemKind;

    async fn created_lane(d: &mut Desktop, op: &ClientOpId, what: &str) -> LaneId {
        let mut lane = None;
        d.pump_until(Duration::from_secs(20), what, |d| {
            for outcome in d.session.take_write_outcomes() {
                match outcome {
                    WriteOutcome::Committed { op_id, ack, .. }
                    | WriteOutcome::AckedPendingStream { op_id, ack, .. }
                        if &op_id == op =>
                    {
                        let WriteResult::ThreadCreated { lane: l } = ack.result else {
                            panic!("{what}: unexpected result {:?}", ack.result);
                        };
                        lane = Some(l);
                    }
                    WriteOutcome::Failed { op_id, error, .. } if &op_id == op => {
                        panic!("{what} failed: {error:?}")
                    }
                    _ => {}
                }
            }
            lane.is_some()
        })
        .await;
        lane.expect("created lane")
    }

    fn write_skill(dir: &Path, name: &str, description: &str) {
        let d = dir.join(name);
        std::fs::create_dir_all(&d).expect("skill dir");
        std::fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n"),
        )
        .expect("SKILL.md");
    }

    let stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;

        // The hub's `$HOME` is the stack's temp dir: one user skill there, one in the project.
        write_skill(
            &stack.dir.path().join(".claude/skills"),
            "e2e-weekly",
            "汇总本周进展",
        );
        let proj_dir = stack.dir.path().join("wave5-project");
        write_skill(
            &proj_dir.join(".agents/skills"),
            "e2e-audit",
            "核对排班口径",
        );
        let add_op = d
            .session
            .send_command(ApiCommand::ProjectAdd {
                path: proj_dir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            })
            .expect("project add");
        d.wait_write(&add_op, "ProjectAdd").await;
        let mut project_id = None;
        d.pump_until(Duration::from_secs(20), "project view", |d| {
            project_id = d
                .session
                .store
                .projects
                .values()
                .find(|p| p.name == "wave5-project")
                .map(|p| p.id.clone());
            project_id.is_some()
        })
        .await;
        let project_id = project_id.expect("project id");

        // 1. `Query::SkillsList`: project skills first, then the user's.
        let QueryResult::SkillsList(reply) = d
            .query_result(
                Query::SkillsList {
                    project: Some(project_id.clone()),
                },
                "skills list",
            )
            .await
        else {
            panic!("wrong skills result");
        };
        let pos = |name: &str| reply.skills.iter().position(|s| s.name == name);
        let audit = pos("e2e-audit").expect("project skill listed");
        let weekly = pos("e2e-weekly").expect("user skill listed");
        assert!(
            audit < weekly,
            "project skills come first: {:?}",
            reply.skills
        );
        assert_eq!(reply.skills[audit].scope, "project");
        assert_eq!(reply.skills[weekly].scope, "global");
        assert_eq!(reply.skills[weekly].source.as_deref(), Some("claude"));
        assert_eq!(reply.skills[weekly].description, "汇总本周进展");

        // 2. `ThreadCreate { branch, worktree: true }` keeps both on the thread.
        let op = d
            .session
            .send_command(ApiCommand::ThreadCreate {
                project: Some(project_id.clone()),
                title: Some("Wave 5 隔离线程".into()),
                role: None,
                agent: None,
                workdir: None,
                branch: Some("feat/wave5".into()),
                worktree: true,
            })
            .expect("thread create");
        let lane = created_lane(&mut d, &op, "ThreadCreate").await;
        d.session
            .query(Query::ThreadGet { lane: lane.clone() })
            .expect("thread get");
        d.pump_until(Duration::from_secs(20), "created thread view", |d| {
            d.session.store.threads.contains_key(&lane)
        })
        .await;
        let wd = d.session.store.threads[&lane]
            .workdir
            .clone()
            .expect("workdir");
        assert_eq!(
            (wd.path.as_str(), wd.branch.as_deref(), wd.worktree),
            (proj_dir.to_str().unwrap(), Some("feat/wave5"), true)
        );

        // 3. `ThreadHandoff`: a sibling thread in the same place, opening with the handoff note.
        let op = d
            .session
            .send_command(ApiCommand::ThreadHandoff {
                lane: lane.clone(),
                title: None,
            })
            .expect("handoff");
        let new_lane = created_lane(&mut d, &op, "ThreadHandoff").await;
        assert_ne!(new_lane, lane);
        d.session
            .query(Query::ThreadGet {
                lane: new_lane.clone(),
            })
            .expect("thread get");
        d.session
            .load_thread(new_lane.clone())
            .expect("load thread");
        d.pump_until(Duration::from_secs(20), "handoff note", |d| {
            d.session.store.items_for_lane(&new_lane).iter().any(|i| {
                i.kind == ItemKind::Assistant
                    && i.text
                        .as_deref()
                        .is_some_and(|t| t.contains("交接自「Wave 5 隔离线程」"))
            }) && d.session.store.threads.contains_key(&new_lane)
        })
        .await;
        let sibling = &d.session.store.threads[&new_lane];
        assert_eq!(sibling.title.as_deref(), Some("Wave 5 隔离线程 · 交接"));
        assert_eq!(sibling.project_id.as_ref(), Some(&project_id));
        let wd = sibling.workdir.clone().expect("workdir carried");
        assert_eq!(
            (wd.branch.as_deref(), wd.worktree),
            (Some("feat/wave5"), true)
        );
    })
    .await;
    if let Err(error) = res {
        panic!("wave 5 wire test timed out: {error}\n{}", stack.dump());
    }
}

/// EGM P0-2 / P0-3 against the real hub: the id `Query::ProjectEvents` returns for an unassigned
/// ledger event (`event:<id>`) is exactly what `Command::MiscEventAssign` accepts, and the event then
/// sits on the project's timeline; `Query::Diff` answers instead of failing `Unavailable`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unassigned_event_assign_and_diff_roundtrip_on_real_hub() {
    let stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;

        let project_dir = stack.dir.path().join("assign-wire-project");
        std::fs::create_dir_all(&project_dir).expect("project dir");
        let add_op = d
            .session
            .send_command(ApiCommand::ProjectAdd {
                path: project_dir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            })
            .expect("project add");
        d.wait_write(&add_op, "ProjectAdd").await;
        let mut project_id = None;
        d.pump_until(Duration::from_secs(20), "project view", |d| {
            project_id = d
                .session
                .store
                .projects
                .values()
                .find(|p| p.name == "assign-wire-project")
                .map(|p| p.id.clone());
            project_id.is_some()
        })
        .await;
        let project_id = project_id.expect("project id");

        // Triage writes unassigned ledger rows; stand in for it with the sqlite3 CLI (WAL, so the
        // running hub keeps its own connection).
        let db = stack.ut_home.join("ut.db");
        let out = std::process::Command::new("sqlite3")
            .arg(&db)
            .arg(".timeout 10000")
            .arg(
                "INSERT INTO events(source, ref, kind, level, summary, domain, state, created_at)
                 VALUES ('feishu', 'msg_e2e_assign', 'info', 'fyi', '供应商来电确认对账口径', 'work', 'open',
                         CAST(strftime('%s','now') AS INTEGER) * 1000);",
            )
            .output()
            .expect("sqlite3 CLI (needed to seed an unassigned ledger event)");
        assert!(
            out.status.success(),
            "sqlite3 insert failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let QueryResult::ProjectEvents(unassigned) = d
            .query_result(
                Query::ProjectEvents {
                    project: None,
                    limit: Some(20),
                },
                "unassigned events",
            )
            .await
        else {
            panic!("wrong unassigned events result");
        };
        let event = unassigned
            .events
            .iter()
            .find(|e| e.summary == "供应商来电确认对账口径")
            .expect("seeded ledger event is listed as unassigned")
            .clone();
        assert!(event.id.starts_with("event:"), "id {}", event.id);
        assert!(event.project_id.is_none());

        let assign_op = d
            .session
            .send_command(ApiCommand::MiscEventAssign {
                event_id: event.id.clone(),
                project: project_id.clone(),
            })
            .expect("misc event assign");
        d.wait_write(&assign_op, "MiscEventAssign").await;

        let QueryResult::ProjectEvents(filed) = d
            .query_result(
                Query::ProjectEvents {
                    project: Some(project_id.clone()),
                    limit: Some(20),
                },
                "project events after assign",
            )
            .await
        else {
            panic!("wrong project events result");
        };
        assert!(
            filed
                .events
                .iter()
                .any(|e| e.id == event.id && e.project_id.as_ref() == Some(&project_id)),
            "assigned event must move onto the project timeline: {:?}",
            filed.events
        );
        let QueryResult::ProjectEvents(left) = d
            .query_result(
                Query::ProjectEvents {
                    project: None,
                    limit: Some(21),
                },
                "unassigned events after assign",
            )
            .await
        else {
            panic!("wrong unassigned events result");
        };
        assert!(left.events.iter().all(|e| e.id != event.id));

        // P0-3: the diff query answers (empty without recorded tool edits) instead of erroring.
        // Diff replies land in the entity store, not in the view replies.
        let lane = LaneId(ut_protocol::api::policy::MAIN_LANE_ID.to_owned());
        d.session.load_diff(lane.clone()).expect("diff query");
        d.pump_until(Duration::from_secs(20), "diff reply", |d| {
            if let Some(err) = d.session.last_api_error() {
                panic!("Query::Diff failed on the real hub: {err:?}");
            }
            d.session.store.diffs_by_lane.contains_key(&lane)
        })
        .await;
        assert!(d.session.store.diffs_by_lane[&lane].files.is_empty());
    })
    .await;
    if let Err(error) = res {
        panic!("assign wire test timed out: {error}\n{}", stack.dump());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_restart_mcp_blob_and_no_event_loss() {
    let started = Instant::now();
    let mut stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(240), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let t_paired = started.elapsed();

        let mut turn = chunk_turn(250);
        turn.push(serde_json::json!({ "mcp": { "method": "tools/list" } }));
        turn.push(serde_json::json!({ "mcp": { "method": "tools/call",
            "params": { "name": "untread.whoami", "arguments": {} } } }));
        let node = start_node(&mut stack, &serde_json::Value::Array(turn)).await;
        let epoch = give_seat(&mut d, &node).await;
        assert!(epoch >= 1);

        // A run on the seat, its events streamed back, MCP through node bridge → relay → hub.
        let t0 = Instant::now();
        let run = d.run_turn("first", Duration::from_secs(60), "mcp:tools/call:").await;
        let turn_s = t0.elapsed();
        let text = d.run_text(&run);
        assert_each_chunk_once(&text);
        let list = text.split("mcp:tools/list:").nth(1).expect("tools/list result");
        assert!(list.contains("\"whoami\""), "hub's tool list: {list}");
        let call = text.split("mcp:tools/call:").nth(1).expect("tools/call result");
        assert!(call.contains(MAIN) && !call.contains("fake_error"), "whoami: {call}");

        // > 1 MiB blob over the relay, G3 chunks.
        let blob: Vec<u8> = (0..(1_536 * 1024)).map(|i: u32| (i % 251) as u8).collect();
        let sha: String = Sha256::digest(&blob).iter().map(|b| format!("{b:02x}")).collect();
        let t_blob = Instant::now();
        for (n, part) in blob.chunks(CHUNK_DATA_BYTES).enumerate() {
            let offset = (n * CHUNK_DATA_BYTES) as u64;
            d.session
                .send_blob_chunk(sha.clone(), offset, blob.len() as u64, B64.encode(part))
                .expect("blob chunk");
            d.pump();
        }
        let stored = stack.ut_home.join("blobs").join(&sha);
        d.pump_until(Duration::from_secs(60), "blob stored on the hub", |_| stored.exists())
            .await;
        let blob_s = t_blob.elapsed();
        assert_eq!(std::fs::read(&stored).expect("blob"), blob);

        // Kill the relay mid-turn and bring it back on the same port.
        let before = d.runs();
        d.session
            .send_command(ApiCommand::ThreadSend {
                lane: LaneId::from(MAIN),
                text: "across a relay restart".into(),
                attachments: vec![],
                mode: None,
            })
            .expect("send");
        let mut next_load = Instant::now();
        let run2 = loop {
            d.pump();
            if Instant::now() >= next_load {
                let _ = d.session.load_thread(LaneId::from(MAIN));
                next_load = Instant::now() + Duration::from_millis(200);
            }
            if let Some(r) = d.runs().into_iter().find(|r| !before.contains(r))
                && d.run_text(&r).contains("<c03>")
            {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let t_kill = Instant::now();
        stack.relay.take().expect("relay").stop().await;
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        stack.start_relay();
        stack.wait_relay().await;
        let mut next_load = Instant::now();
        loop {
            d.pump();
            if Instant::now() >= next_load {
                let _ = d.session.load_thread(LaneId::from(MAIN));
                next_load = Instant::now() + Duration::from_millis(400);
            }
            if d.run_text(&run2).contains("mcp:tools/call:") {
                break;
            }
            assert!(t_kill.elapsed() < Duration::from_secs(90), "turn did not finish after the relay restart\n{}", stack.dump());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let recover_s = t_kill.elapsed();
        assert_each_chunk_once(&d.run_text(&run2));
        // The hub re-registers its own relay link after the restart too, which may cost the desktop
        // one more redial: it must end up connected, not be connected at this exact instant.
        d.pump_until(Duration::from_secs(15), "the desktop connected after the restart", |d| {
            d.session.connection.state().is_connected()
        })
        .await;
        eprintln!(
            "E2E-NUMBERS paired_s={:.2} turn_s={:.2} blob_1p5mib_s={:.2} relay_restart_to_turn_done_s={:.2}",
            t_paired.as_secs_f64(),
            turn_s.as_secs_f64(),
            blob_s.as_secs_f64(),
            recover_s.as_secs_f64()
        );
    })
    .await;
    if res.is_err() {
        panic!("timed out\n{}", stack.dump());
    }
    for p in [stack.node.take(), stack.hub.take(), stack.relay.take()]
        .into_iter()
        .flatten()
    {
        p.stop().await;
    }
}

/// Text of every item of `run` on `lane`, in timeline order.
fn lane_run_text(d: &Desktop, lane: &LaneId, run: &RunId) -> String {
    d.session
        .store
        .items_for_lane(lane)
        .iter()
        .filter(|i| i.run_id.as_ref() == Some(run))
        .filter_map(|i| i.text.clone())
        .collect()
}

/// Posts `text` to `lane` and waits until a new run there shows `last`.
async fn lane_turn(d: &mut Desktop, lane: &LaneId, text: &str, last: &str) -> String {
    let runs = |d: &Desktop| -> Vec<RunId> {
        let mut v: Vec<RunId> = Vec::new();
        for i in d.session.store.items_for_lane(lane) {
            if let Some(r) = &i.run_id
                && !v.contains(r)
            {
                v.push(r.clone());
            }
        }
        v
    };
    let before = runs(d);
    d.session
        .send_command(ApiCommand::ThreadSend {
            lane: lane.clone(),
            text: text.to_owned(),
            attachments: vec![],
            mode: None,
        })
        .expect("send");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut next_load = Instant::now();
    loop {
        d.pump();
        if Instant::now() >= next_load {
            let _ = d.session.load_thread(lane.clone());
            next_load = Instant::now() + Duration::from_millis(400);
        }
        if let Some(run) = runs(d).into_iter().find(|r| !before.contains(r)) {
            let t = lane_run_text(d, lane, &run);
            if t.contains(last) {
                return t;
            }
        }
        assert!(Instant::now() < deadline, "turn on {lane} did not finish");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 12 §3.2 through the real node bridge → relay → hub: the owner in the client (`console:main`, Full)
/// sees and may call `untread.self_profile`; the same owner in a project thread (workbench,
/// item-level) neither sees it in `tools/list` nor may call it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn self_profile_only_reaches_full_origins_through_the_node_bridge() {
    let mut stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let turn = serde_json::json!([
            { "mcp": { "method": "tools/list" } },
            { "mcp": { "method": "tools/call",
                "params": { "name": "untread.self_profile", "arguments": {} } } },
        ]);
        let node = start_node(&mut stack, &turn).await;
        give_seat(&mut d, &node).await;

        let names = |list: &str| -> Vec<String> {
            let v: serde_json::Value = serde_json::from_str(list.trim()).unwrap_or_default();
            v.pointer("/tools")
                .and_then(|t| t.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t["name"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let split = |text: &str| -> (String, String) {
            let after_list = text.split("mcp:tools/list:").nth(1).expect("tools/list");
            let (list, call) = after_list
                .split_once("mcp:tools/call:")
                .expect("tools/call");
            (list.to_owned(), call.to_owned())
        };

        // Full: owner in the client.
        let main = LaneId::from(MAIN);
        let text = lane_turn(&mut d, &main, "who am i", "mcp:tools/call:").await;
        let (list, call) = split(&text);
        let full = names(&list);
        assert!(
            full.iter().any(|n| n == "self_profile"),
            "Full list: {list}"
        );
        assert!(
            call.contains(r#"\"found\""#)
                && !call.contains(r#""isError":true"#)
                && !call.contains("fake_error")
                && !call.contains("denied")
                && !call.contains("unauthorized"),
            "Full call: {call}"
        );

        // Not Full: the same owner in a project thread (workbench), created via live ProjectAdd.
        let proj_dir = stack.dir.path().join("node-home").join("proj");
        std::fs::create_dir_all(&proj_dir).expect("project dir");
        d.session
            .send_command(ApiCommand::ProjectAdd {
                path: proj_dir.to_string_lossy().into_owned(),
                node: Some(node.clone()),
                name: None,
                group: None,
                summary: None,
            })
            .expect("project add");
        let mut project_id = None;
        d.pump_until(Duration::from_secs(20), "the added project", |d| {
            project_id = d
                .session
                .store
                .projects
                .values()
                .find(|p| p.name == "proj")
                .map(|p| p.id.clone());
            project_id.is_some()
        })
        .await;
        let project_id = project_id.expect("project id");
        d.session
            .send_command(ApiCommand::ThreadCreate {
                project: Some(project_id.clone()),
                title: Some("workbench".into()),
                role: None,
                agent: None,
                workdir: None,
                branch: None,
                worktree: false,
            })
            .expect("thread create");
        let mut lane = None;
        d.pump_until(Duration::from_secs(20), "the project thread", |d| {
            lane = d
                .session
                .store
                .threads
                .iter()
                .find(|(_, t)| t.project_id.as_ref() == Some(&project_id))
                .map(|(l, _)| l.clone());
            lane.is_some()
        })
        .await;
        let lane = lane.expect("lane");
        let text = lane_turn(&mut d, &lane, "who am i here", "mcp:tools/call:").await;
        let (list, call) = split(&text);
        let narrow = names(&list);
        assert!(
            !narrow.is_empty(),
            "the hub listed tools for the workbench run: {list}"
        );
        for hidden in [
            "untread.self_profile",
            "untread.self_write",
            "untread.rules_write",
        ] {
            assert!(
                !narrow.iter().any(|n| n == hidden),
                "{hidden} visible: {list}"
            );
        }
        assert!(
            call.contains("denied")
                || call.contains("unauthorized")
                || call.contains("not allowed"),
            "workbench self_profile call must be refused: {call}"
        );
    })
    .await;
    if res.is_err() {
        panic!("timed out\n{}", stack.dump());
    }
    for p in [stack.node.take(), stack.hub.take(), stack.relay.take()]
        .into_iter()
        .flatten()
    {
        p.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seat_epoch_fence() {
    let mut stack = boot(&Timing {
        heartbeat_ms: 300,
        lease_ms: 1_200,
        takeover_ms: 2_500,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        // A slow turn: the node is frozen in the middle of it.
        let node = start_node(&mut stack, &serde_json::Value::Array(chunk_turn(400))).await;
        let epoch = give_seat(&mut d, &node).await;

        let before = d.runs();
        d.session
            .send_command(ApiCommand::ThreadSend {
                lane: LaneId::from(MAIN),
                text: "fenced".into(),
                attachments: vec![],
                mode: None,
            })
            .expect("send");
        let mut next_load = Instant::now();
        let run = loop {
            d.pump();
            if Instant::now() >= next_load {
                let _ = d.session.load_thread(LaneId::from(MAIN));
                next_load = Instant::now() + Duration::from_millis(200);
            }
            if let Some(r) = d.runs().into_iter().find(|r| !before.contains(r))
                && d.run_text(&r).contains("<c02>")
            {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };

        // Freeze the node past the takeover: the hub must move the epoch on.
        let pid = stack.node.as_ref().expect("node").pid();
        signal(pid, "-STOP");
        let mut moved = 0;
        d.pump_until(
            Duration::from_secs(20),
            "the epoch to move past the frozen node",
            |d| match d.seat_epoch() {
                Some((e, _)) if e > epoch => {
                    moved = e;
                    true
                }
                _ => false,
            },
        )
        .await;
        signal(pid, "-CONT");

        // Old-epoch chunks the node produced or replays after waking never land on the hub.
        tokio::time::sleep(Duration::from_secs(4)).await;
        for _ in 0..10 {
            let _ = d.session.load_thread(LaneId::from(MAIN));
            d.pump();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let fenced_text = d.run_text(&run);
        assert!(
            !fenced_text.contains(&format!("<c{CHUNKS:02}>")),
            "the old epoch's last chunk must not land: {fenced_text:?}"
        );

        // The node comes back under a newer epoch and a new run goes through end to end.
        let mut back = 0;
        d.pump_until(
            Duration::from_secs(40),
            "the seat back on the node",
            |d| match d.seat_epoch() {
                Some((e, Some(h))) if h == node && e >= moved => {
                    back = e;
                    true
                }
                _ => false,
            },
        )
        .await;
        assert!(
            back > epoch,
            "seat came back under a newer epoch ({back} > {epoch})"
        );
        let run2 = d
            .run_turn(
                "after the fence",
                Duration::from_secs(60),
                &format!("<c{CHUNKS:02}>"),
            )
            .await;
        assert_each_chunk_once(&d.run_text(&run2));
        eprintln!("E2E-NUMBERS fence epoch {epoch} -> {moved} -> {back}");
    })
    .await;
    if res.is_err() {
        panic!("timed out\n{}", stack.dump());
    }
    for p in [stack.node.take(), stack.hub.take(), stack.relay.take()]
        .into_iter()
        .flatten()
    {
        p.stop().await;
    }
}

// ------------------------------------------------------------------ warming the main lane

/// How long `fake-acp` takes to open a session (`session/new` or `session/resume`) in the warm tests:
/// a stand-in for agy's ~2 s `session/new` plus its MCP warm-up, so a cold first turn shows.
const OPEN_MS: u64 = 1_500;

/// `fake-acp` script for the warm tests: opens take [`OPEN_MS`], list the MCP tools while opening
/// (like agy) and log each open to `opens`; every turn reports the tools listed at open.
fn warm_script(opens: &Path, extra: serde_json::Value) -> serde_json::Value {
    let mut v = serde_json::json!({
        "turns": [[{ "cached_tools": true }, { "chunk": "<done>" }]],
        "new_session_delay_ms": OPEN_MS,
        "resume_delay_ms": OPEN_MS,
        "list_tools_on_open": true,
        "session_log": opens,
        "session_id_seq": true,
    });
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    v
}

/// Session opens `fake-acp` logged so far (`new`, `load`, `resume`), across agent processes; the
/// node's agent probes (in their own `probe-cwd`) left out.
fn opens(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.contains("probe-cwd"))
        .map(|l| l.split(' ').next().unwrap_or_default().to_owned())
        .collect()
}

/// Log lines of `p` containing every needle.
fn log_lines(p: &Proc, needles: &[&str]) -> Vec<String> {
    p.log_text()
        .lines()
        .filter(|l| needles.iter().all(|n| l.contains(n)))
        .map(str::to_owned)
        .collect()
}

async fn wait_log(p: &Proc, needles: &[&str], limit: Duration) -> String {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(l) = log_lines(p, needles).pop() {
            return l;
        }
        assert!(
            Instant::now() < deadline,
            "{}: no line with {needles:?} within {limit:?}\n{}",
            p.name,
            p.tail()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// `ut status` output.
async fn ut_status(stack: &Stack) -> String {
    let out = Command::new(bin("ut"))
        .arg("status")
        .env("UT_HOME", &stack.ut_home)
        .output()
        .await
        .expect("ut status");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Prints the `timing:` lines (#392) hub and node logged for `run`, for the before/after in the output.
fn print_timing(stack: &Stack, label: &str, run: &RunId) {
    for p in [&stack.hub, &stack.node].into_iter().flatten() {
        for l in log_lines(p, &["timing:", &run.0]) {
            let at = l.find("timing:").unwrap_or(0);
            eprintln!("TIMING {label} {}: {}", p.name, &l[at..]);
        }
    }
}

/// #392 follow-up: after the seat grant and after a node restart the hub opens the main lane's session
/// with no run (`WarmSession`); the first message then runs on it with no session open on the turn path,
/// and the tools agy-like agents list while opening come from the warm token (the owner's list).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_message_after_a_restart_reuses_the_warmed_session() {
    let mut stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(240), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let log = stack.dir.path().join("session-opens.log");
        let node = start_node_script(&mut stack, warm_script(&log, serde_json::json!({}))).await;
        give_seat(&mut d, &node).await;

        // Warmed on its own after the grant: one open, no run.
        wait_for(Duration::from_secs(30), "the warm session open", || {
            opens(&log).len() == 1
        })
        .await;
        let node_p = stack.node.as_ref().expect("node");
        wait_log(node_p, &["timing: session ready", "warm=true"], Duration::from_secs(20)).await;
        let mut status = String::new();
        for _ in 0..100 {
            status = ut_status(&stack).await;
            if status.contains("1 warm") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(status.contains("1 warm"), "ut status shows the warm session:\n{status}");

        let t0 = Instant::now();
        let run = d.run_turn("first after start", Duration::from_secs(60), "<done>").await;
        let warm_ms = t0.elapsed().as_millis();
        assert_eq!(opens(&log), vec!["new"], "no session open on the turn path");
        let text = d.run_text(&run);
        let listed = text.split("cached_tools:").nth(1).expect("cached tools");
        assert!(
            listed.contains("\"self_profile\"") && listed.contains("\"send\""),
            "tools listed at open with the warm token are the owner's: {listed}"
        );
        let node_p = stack.node.as_ref().expect("node");
        assert!(
            !log_lines(node_p, &["prompt received (session reused)", &run.0, "warm=true"]).is_empty(),
            "the run bound the warm session\n{}",
            node_p.tail()
        );
        let hub_p = stack.hub.as_ref().expect("hub");
        assert!(
            !log_lines(hub_p, &["timing: run sent to node", &run.0, "new_session=false"]).is_empty(),
            "{}",
            hub_p.tail()
        );
        print_timing(&stack, "warm-after-start", &run);

        // Node restart: it comes back with no session and is warmed again (resuming the lane's
        // session); the next message reuses that one too.
        stack.node.take().expect("node").stop().await;
        stack.run_node();
        wait_for(Duration::from_secs(40), "the second warm open", || {
            opens(&log).len() == 2
        })
        .await;
        assert_eq!(opens(&log)[1], "resume", "the warm resumes the lane's last session");
        let node_p = stack.node.as_ref().expect("node");
        wait_log(node_p, &["timing: session ready", "warm=true"], Duration::from_secs(20)).await;
        let t1 = Instant::now();
        let run2 = d
            .run_turn("first after node restart", Duration::from_secs(60), "<done>")
            .await;
        let warm_restart_ms = t1.elapsed().as_millis();
        assert_eq!(opens(&log).len(), 2, "no session open on the turn path: {:?}", opens(&log));
        let hub_p = stack.hub.as_ref().expect("hub");
        assert!(
            !log_lines(hub_p, &["timing: run sent to node", &run2.0, "new_session=false"]).is_empty(),
            "{}",
            hub_p.tail()
        );
        print_timing(&stack, "warm-after-node-restart", &run2);
        eprintln!(
            "E2E-NUMBERS open_ms={OPEN_MS} warm_first_turn_ms={warm_ms} warm_first_turn_after_node_restart_ms={warm_restart_ms}"
        );
    })
    .await;
    if res.is_err() {
        panic!("timed out\n{}", stack.dump());
    }
    for p in [stack.node.take(), stack.hub.take(), stack.relay.take()]
        .into_iter()
        .flatten()
    {
        p.stop().await;
    }
}

/// The first message lands while the warm session is still opening: its run waits for the warm one and
/// binds it. Exactly one session open in total.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_racing_the_warm_gets_exactly_one_session() {
    let mut stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let log = stack.dir.path().join("session-opens.log");
        let script = warm_script(&log, serde_json::json!({ "new_session_delay_ms": 4_000 }));
        let node = start_node_script(&mut stack, script).await;
        give_seat(&mut d, &node).await;
        // The warm is under way on the node: send the first message now.
        let node_p = stack.node.as_ref().expect("node");
        wait_log(
            node_p,
            &["timing: start_session received", "warm=true"],
            Duration::from_secs(30),
        )
        .await;
        let run = d
            .run_turn("racing the warm", Duration::from_secs(60), "<done>")
            .await;
        assert_eq!(opens(&log), vec!["new"], "exactly one session");
        let hub_p = stack.hub.as_ref().expect("hub");
        assert!(
            !log_lines(
                hub_p,
                &["timing: run sent to node", &run.0, "new_session=false"]
            )
            .is_empty(),
            "{}",
            hub_p.tail()
        );
        assert!(
            !log_lines(hub_p, &["timing: run waited for the warm session", "Ready"]).is_empty(),
            "{}",
            hub_p.tail()
        );
        print_timing(&stack, "racing", &run);
    })
    .await;
    if res.is_err() {
        panic!("timed out\n{}", stack.dump());
    }
    for p in [stack.node.take(), stack.hub.take(), stack.relay.take()]
        .into_iter()
        .flatten()
    {
        p.stop().await;
    }
}

/// The warm's `session/new` fails: the hub logs it and the first message opens its own session exactly
/// as before (today's cold path; its timing is the "before" for the warm test above).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_warm_falls_back_to_a_cold_first_turn() {
    let mut stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let log = stack.dir.path().join("session-opens.log");
        let marker = stack.dir.path().join("fail-open.marker");
        let script = warm_script(&log, serde_json::json!({ "fail_open_marker": marker }));
        let node = start_node_script(&mut stack, script).await;
        give_seat(&mut d, &node).await;
        let hub_p = stack.hub.as_ref().expect("hub");
        wait_log(
            hub_p,
            &["warming the main lane failed"],
            Duration::from_secs(30),
        )
        .await;
        assert!(marker.exists(), "the warm's open was the one that failed");

        let t0 = Instant::now();
        let run = d
            .run_turn("after a failed warm", Duration::from_secs(60), "<done>")
            .await;
        let cold_ms = t0.elapsed().as_millis();
        assert_eq!(
            opens(&log),
            vec!["new", "new"],
            "the run opened its own session"
        );
        let text = d.run_text(&run);
        let listed = text.split("cached_tools:").nth(1).expect("cached tools");
        assert!(listed.contains("\"self_profile\""), "{listed}");
        let hub_p = stack.hub.as_ref().expect("hub");
        assert!(
            !log_lines(
                hub_p,
                &["timing: run sent to node", &run.0, "new_session=true"]
            )
            .is_empty(),
            "{}",
            hub_p.tail()
        );
        print_timing(&stack, "cold-after-failed-warm", &run);
        eprintln!("E2E-NUMBERS open_ms={OPEN_MS} cold_first_turn_ms={cold_ms}");
    })
    .await;
    if res.is_err() {
        panic!("timed out\n{}", stack.dump());
    }
    for p in [stack.node.take(), stack.hub.take(), stack.relay.take()]
        .into_iter()
        .flatten()
    {
        p.stop().await;
    }
}

/// Live Noise wiring over real `ut-relay` + `ut-hub` + `ut-node` (`fake-acp`):
/// exercises `ProjectAdd` → `ProjectGroupSet` → `ThreadCreate` → `untread.send` MCP → `OutboxPreflight`
/// end to end without any direct SQLite seeding, verifying `outbox_preimage_v2` hash lock parity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_add_group_set_and_outbox_preflight_over_live_noise() {
    use ut_client::write_queue::WriteOutcome;
    use ut_protocol::api::WriteResult;

    let mut stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(180), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let turn = serde_json::json!([
            {
                "mcp": {
                    "method": "tools/call",
                    "params": {
                        "name": "untread.send",
                        "arguments": {
                            "channel": "email",
                            "target": "ut@localhost",
                            "identity": "owner",
                            "body": "周报已准备就绪，请审阅确认。",
                            "meta": {
                                "subject": "周报确认",
                                "cc": []
                            }
                        }
                    }
                }
            },
            { "chunk": "<outbox-queued>" }
        ]);
        let node = start_node(&mut stack, &turn).await;
        give_seat(&mut d, &node).await;

        // 1. Live `ProjectAdd` over Noise (no direct ut.db seeding).
        let proj_dir = stack.dir.path().join("node-home").join("harbor-live");
        std::fs::create_dir_all(&proj_dir).expect("project dir");
        d.session
            .send_command(ApiCommand::ProjectAdd {
                path: proj_dir.to_string_lossy().into_owned(),
                node: Some(node.clone()),
                name: None,
                group: None,
                summary: None,
            })
            .expect("project add");
        let mut project_id = None;
        d.pump_until(Duration::from_secs(20), "live ProjectAdd", |d| {
            project_id = d
                .session
                .store
                .projects
                .values()
                .find(|p| p.name == "harbor-live")
                .map(|p| p.id.clone());
            project_id.is_some()
        })
        .await;
        let project_id = project_id.expect("project id");
        assert_eq!(d.session.store.projects[&project_id].group, None);

        // 2. Live `ProjectGroupSet` (set, clear, set) over Noise.
        d.session
            .send_command(ApiCommand::ProjectGroupSet {
                project: project_id.clone(),
                group: Some("  核心交付  ".to_owned()),
            })
            .expect("project group set");
        d.pump_until(Duration::from_secs(20), "project group updated", |d| {
            d.session
                .store
                .projects
                .get(&project_id)
                .and_then(|p| p.group.as_deref())
                == Some("核心交付")
        })
        .await;

        d.session
            .send_command(ApiCommand::ProjectGroupSet {
                project: project_id.clone(),
                group: Some("   ".to_owned()),
            })
            .expect("project group clear");
        d.pump_until(Duration::from_secs(20), "project group cleared", |d| {
            d.session
                .store
                .projects
                .get(&project_id)
                .is_some_and(|p| p.group.is_none())
        })
        .await;

        d.session
            .send_command(ApiCommand::ProjectGroupSet {
                project: project_id.clone(),
                group: Some("基础设施".to_owned()),
            })
            .expect("project group re-set");
        d.pump_until(Duration::from_secs(20), "project group re-set", |d| {
            d.session
                .store
                .projects
                .get(&project_id)
                .and_then(|p| p.group.as_deref())
                == Some("基础设施")
        })
        .await;

        // 3. Create a thread under the live-added project and enqueue a real outbox item via MCP.
        d.session
            .send_command(ApiCommand::ThreadCreate {
                project: Some(project_id.clone()),
                title: Some("发件箱联调线程".into()),
                role: None,
                agent: None,
                workdir: None,
                branch: None,
                worktree: false,
            })
            .expect("thread create");
        let mut lane = None;
        d.pump_until(Duration::from_secs(20), "project thread created", |d| {
            lane = d
                .session
                .store
                .threads
                .iter()
                .find(|(_, t)| t.project_id.as_ref() == Some(&project_id))
                .map(|(l, _)| l.clone());
            lane.is_some()
        })
        .await;
        let lane = lane.expect("lane");
        let reply = lane_turn(&mut d, &lane, "draft weekly email", "<outbox-queued>").await;
        assert!(
            reply.contains("queued_unsent") && !reply.contains("fake_error"),
            "untread.send must enqueue draft cleanly: {reply}"
        );

        let mut ob_id = None;
        d.pump_until(Duration::from_secs(20), "outbox durable upsert", |d| {
            ob_id = d
                .session
                .store
                .outbox
                .values()
                .find(|o| o.project_id.as_ref() == Some(&project_id))
                .map(|o| o.id.clone());
            ob_id.is_some()
        })
        .await;
        let ob_id = ob_id.expect("outbox id");
        let ob = d.session.store.outbox[&ob_id].clone();
        assert_eq!(ob.draft_version, 1);
        assert!(
            ob.approval_id.is_some(),
            "owner email must create approval card"
        );
        let expected_v2 = ut_client::fake_hub::compute_outbox_hash(
            ob.identity,
            ob.channel,
            &ob.target.display,
            &ob.meta,
            &ob.text,
        );
        assert_eq!(
            ob.content_hash, expected_v2,
            "live hub outbox content_hash must match client outbox_preimage_v2 hash"
        );

        // 4. Live `OutboxPreflight` over Noise returns `WriteResult::Preflight` and persists it
        //    onto the durable `OutboxView`. For `email`, `transport_installed` must fail closed
        //    while content/target/internal-id checks pass and the v2 hash still matches.
        let _ = d.session.take_write_outcomes();
        let pf_op = d
            .session
            .send_command(ApiCommand::OutboxPreflight {
                outbox: ob_id.clone(),
                draft_version: ob.draft_version,
            })
            .expect("outbox preflight");
        let mut preflight_reply = None;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            d.pump();
            for outcome in d.session.take_write_outcomes() {
                match outcome {
                    WriteOutcome::Committed { op_id, ack, .. }
                    | WriteOutcome::AckedPendingStream { op_id, ack, .. }
                        if op_id == pf_op =>
                    {
                        if let WriteResult::Preflight(pf) = ack.result {
                            preflight_reply = Some(pf);
                        }
                    }
                    WriteOutcome::Failed { op_id, error, .. } if op_id == pf_op => {
                        panic!("live OutboxPreflight failed: {error:?}");
                    }
                    _ => {}
                }
            }
            if preflight_reply.is_some()
                && d.session
                    .store
                    .outbox
                    .get(&ob_id)
                    .and_then(|o| o.preflight.as_ref())
                    .is_some_and(|p| p.content_hash == ob.content_hash)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pf = preflight_reply.expect("WriteResult::Preflight received");
        assert!(
            !pf.ok,
            "email preflight must fail closed when email transport is not installed: {pf:?}"
        );
        assert!(
            pf.checks
                .iter()
                .any(|c| c.name == "transport_installed" && !c.ok),
            "email preflight must report transport_installed=false: {pf:?}"
        );
        assert!(
            pf.checks
                .iter()
                .filter(|c| c.name != "transport_installed")
                .all(|c| c.ok),
            "content/target/internal-id checks must still pass: {pf:?}"
        );
        assert_eq!(pf.content_hash, ob.content_hash);
        assert!(
            d.session.store.outbox[&ob_id]
                .preflight
                .as_ref()
                .is_some_and(|p| !p.ok && p.content_hash == ob.content_hash)
        );
    })
    .await;
    if res.is_err() {
        panic!("timed out\n{}", stack.dump());
    }
    for p in [stack.node.take(), stack.hub.take(), stack.relay.take()]
        .into_iter()
        .flatten()
    {
        p.stop().await;
    }
}

/// Live, opt-in: the same real stack, but the seat runs the real, logged-in `agy` instead of
/// `fake-acp`. `UT_LIVE_AGY=<path to agy> cargo test -p ut-client --test s1_wiring_e2e -- --ignored live_`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live: needs a logged-in agy; set UT_LIVE_AGY"]
async fn live_real_agy_main_lane_turn() {
    let Some(agy) = std::env::var_os("UT_LIVE_AGY").map(PathBuf::from) else {
        eprintln!("UT_LIVE_AGY not set; skipping");
        return;
    };
    let real_home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    let started = Instant::now();
    let mut stack = boot(&Timing {
        heartbeat_ms: 1_000,
        lease_ms: 30_000,
        takeover_ms: 45_000,
    })
    .await;
    let res = tokio::time::timeout(Duration::from_secs(420), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let mut d = pair_desktop(&stack, &key_store).await;
        let node_home = stack.dir.path().join("node-home");
        std::fs::create_dir_all(&node_home).expect("node home");
        let node = start_node_with(&mut stack, agy, node_home, real_home).await;
        give_seat(&mut d, &node).await;
        let t_ready = started.elapsed();
        let t0 = Instant::now();
        let run = d
            .run_turn(
                "只回答一个阿拉伯数字，不要别的字：2 加 3 等于几？",
                Duration::from_secs(300),
                "5",
            )
            .await;
        let turn = t0.elapsed();
        let text = d.run_text(&run);
        eprintln!(
            "LIVE agy: stack ready {:.1}s, turn {:.1}s, reply {:?}",
            t_ready.as_secs_f64(),
            turn.as_secs_f64(),
            text.chars().take(200).collect::<String>()
        );
        assert!(text.contains('5'), "{text}");

        // A real tool call: agy → node MCP bridge → relay → hub `untread` MCP (D21 auto-allow).
        let t1 = Instant::now();
        let before = d.runs();
        d.session
            .send_command(ApiCommand::ThreadSend {
                lane: LaneId::from(MAIN),
                text: "请调用 untread.whoami 工具，然后只把它返回结果里的 lane 字段值原样告诉我。"
                    .into(),
                attachments: vec![],
                mode: None,
            })
            .expect("send");
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut next_load = Instant::now();
        let mut run2 = None;
        while Instant::now() < deadline {
            d.pump();
            if Instant::now() >= next_load {
                let _ = d.session.load_thread(LaneId::from(MAIN));
                next_load = Instant::now() + Duration::from_millis(400);
            }
            // Sent while the first turn is still open, it is an interjection into that run (§4.1),
            // not a new run: look for the answer in the newest run either way.
            run2 = d
                .runs()
                .into_iter()
                .find(|r| !before.contains(r))
                .or(Some(run.clone()));
            if let Some(r) = &run2
                && d.run_text(r).contains(MAIN)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let items = d.session.store.items_for_lane(&LaneId::from(MAIN));
        for i in items.iter().filter(|i| run2.is_some() && i.run_id == run2) {
            eprintln!(
                "LIVE item kind={:?} status={:?} text={:?}",
                i.kind,
                i.status,
                i.text
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .take(300)
                    .collect::<String>()
            );
        }
        let keep = std::path::PathBuf::from(std::env::var("UT_LIVE_KEEP").unwrap_or_default());
        if !keep.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(&keep);
            for f in std::fs::read_dir(stack.logs())
                .into_iter()
                .flatten()
                .flatten()
            {
                let _ = std::fs::copy(f.path(), keep.join(f.file_name()));
            }
            for n in ["ut.db", "ut.db-wal", "ut.db-shm"] {
                let _ = std::fs::copy(stack.ut_home.join(n), keep.join(n));
            }
        }
        eprintln!(
            "LIVE agy MCP: {:.1}s, run {:?}",
            t1.elapsed().as_secs_f64(),
            run2
        );
        let ok = run2.as_ref().is_some_and(|r| d.run_text(r).contains(MAIN));
        assert!(ok, "agy MCP turn did not answer with the lane");
    })
    .await;
    if res.is_err() {
        eprintln!("--- logs in {}", stack.logs().display());
        for f in std::fs::read_dir(stack.logs())
            .into_iter()
            .flatten()
            .flatten()
        {
            let body = std::fs::read_to_string(f.path()).unwrap_or_default();
            let tail: Vec<&str> = body.lines().rev().take(40).collect();
            eprintln!("== {}", f.path().display());
            for l in tail.into_iter().rev() {
                eprintln!("{l}");
            }
        }
        panic!("live agy turn timed out");
    }
}
