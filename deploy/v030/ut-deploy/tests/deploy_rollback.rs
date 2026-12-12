//! G1 end to end in a TempDir with fake binaries: download → verify → switch → `hub up` timeout → rollback, plus the
//! review cases (links in the data dir, high-water mark, interrupted runs, disk space, foreign units, settle).
//! The fake service runs `<root>/current/ut-hub` the way the unit does, so the switch is exercised for real.

use std::collections::HashMap;
use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use ut_deploy::Error;
use ut_deploy::deploy::{self, Config, Outcome, Pending, ROLLBACK_FROM, Request};
use ut_deploy::service::{Health, Service, UnitInfo};
use ut_deploy::source::{Dir, Release, Source};

const ARCH: &str = "testarch";

/// Prints `hub up` and stays: a good release.
const GOOD: &str = "#!/bin/sh\necho \"hub up (fake $0)\"\nexec sleep 60\n";
/// Migrates the db, then never says `hub up`: rolled back on timeout.
const SLOW: &str =
    "#!/bin/sh\necho migrated-by-bad > \"$UT_HOME/ut.db\"\necho starting\nexec sleep 60\n";
/// Dies right away: rolled back without waiting out the timeout.
const CRASH: &str = "#!/bin/sh\necho boom >&2\nexit 1\n";
/// Says `hub up`, then dies inside the settle window.
const UP_THEN_DIE: &str = "#!/bin/sh\necho 'hub up (fake)'\nsleep 0.2\nexit 1\n";
/// Only quotes the marker mid-line: not a ready line.
const QUOTES_MARKER: &str =
    "#!/bin/sh\necho 'log: still waiting for hub up (soon)'\nexec sleep 60\n";
/// Anything running as the hub's account planting links in UT_HOME, then never coming up.
const EVIL: &str = "#!/bin/sh\nrm -f \"$UT_HOME/ut.db\" \"$UT_HOME/ut.db-wal\"
ln -s \"$VICTIM/file\" \"$UT_HOME/ut.db\"\nln -s \"$VICTIM/file\" \"$UT_HOME/ut.db-wal\"
ln -s \"$VICTIM/file\" \"$UT_HOME/.ut.db.restore\"\nexec sleep 60\n";
/// Leaves a directory where the snapshot has to go back.
const DB_TO_DIR: &str =
    "#!/bin/sh\nrm -f \"$UT_HOME/ut.db\"\nmkdir -p \"$UT_HOME/ut.db/x\"\nexec sleep 60\n";
/// Blocks the rename that would move `current` back (tests only: a real hub can't write the root).
const BLOCK_SWITCH: &str = "#!/bin/sh\nmkdir -p \"$UT_ROOT/.current-new/x\"\nexec sleep 60\n";
const DEPLOYER: &str = "#!/bin/sh\necho live: test\n";

struct Fixture {
    tmp: TempDir,
    src: PathBuf,
    cfg: Config,
    signer: SigningKey,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("gh");
        fs::create_dir_all(&src).unwrap();
        let mut cfg = Config::new(
            tmp.path().join("srv-data-ut-app"),
            tmp.path().join("srv-ut"),
        );
        cfg.arch = ARCH.into();
        cfg.as_root = false;
        cfg.also_restart = vec!["ut-relay.service".into(), "ut-node.service".into()];
        cfg.health_timeout = Duration::from_millis(1500);
        cfg.settle = Duration::from_millis(100);
        cfg.poll = Duration::from_millis(50);
        cfg.min_free = 0;
        fs::create_dir_all(&cfg.data).unwrap();
        fs::create_dir_all(tmp.path().join("victim/dir")).unwrap();
        fs::write(tmp.path().join("victim/file"), "victim").unwrap();
        fs::write(tmp.path().join("victim/dir/keep"), "keep").unwrap();
        Self {
            tmp,
            src,
            cfg,
            signer: SigningKey::from_bytes(&[42u8; 32]),
        }
    }

    fn key(&self) -> VerifyingKey {
        self.signer.verifying_key()
    }

    fn victim(&self) -> PathBuf {
        self.tmp.path().join("victim")
    }

    fn publish(&self, tag: &str, hub: &str) -> PathBuf {
        self.publish_with(tag, hub, DEPLOYER)
    }

    /// A release laid out like GitHub's downloads: `<src>/<tag>/…`.
    fn publish_with(&self, tag: &str, hub: &str, deployer: &str) -> PathBuf {
        let dir = self.src.join(tag);
        fs::create_dir_all(&dir).unwrap();
        let files: [(&str, &str); 5] = [
            ("ut-hub", hub),
            ("ut", "#!/bin/sh\necho cli\n"),
            ("ut-relay", "#!/bin/sh\nexec sleep 60\n"),
            ("ut-node", "#!/bin/sh\nexec sleep 60\n"),
            ("ut-deploy", deployer),
        ];
        let mut names = vec!["VERSION".to_owned()];
        fs::write(dir.join("VERSION"), format!("{tag}\ndeadbeef\n")).unwrap();
        for (bin, body) in files {
            let name = format!("{bin}-{ARCH}-linux");
            // As downloaded: not executable.
            fs::write(dir.join(&name), body).unwrap();
            names.push(name);
        }
        // Another arch's binary in the same release must be ignored.
        fs::write(dir.join("ut-hub-otherarch-linux"), "nope").unwrap();
        names.push("ut-hub-otherarch-linux".into());
        names.sort();
        let sums: String = names
            .iter()
            .map(|n| {
                format!(
                    "{}  {n}\n",
                    hex::encode(Sha256::digest(fs::read(dir.join(n)).unwrap()))
                )
            })
            .collect();
        fs::write(dir.join("SHA256SUMS"), &sums).unwrap();
        fs::write(
            dir.join("SHA256SUMS.sig"),
            self.signer.sign(sums.as_bytes()).to_bytes(),
        )
        .unwrap();
        dir
    }

    fn req(release: Release<'_>, if_new: bool) -> Request<'_> {
        Request {
            release,
            if_new,
            restart: true,
            allow_downgrade: false,
        }
    }

    fn run(
        &self,
        svc: &mut FakeSystemd,
        release: Release<'_>,
        if_new: bool,
    ) -> ut_deploy::Result<Outcome> {
        self.run_req(svc, Self::req(release, if_new))
    }

    fn run_req(&self, svc: &mut FakeSystemd, req: Request<'_>) -> ut_deploy::Result<Outcome> {
        deploy::deploy(&self.cfg, &[self.key()], &Dir::tree(&self.src), svc, req)
    }

    fn current(&self) -> Option<String> {
        deploy::current_tag(&self.cfg.root)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.cfg.root.join("deploys.log")).unwrap_or_default()
    }

    fn db(&self) -> String {
        fs::read_to_string(self.cfg.data.join("ut.db")).unwrap()
    }

    fn rel(&self, tag: &str) -> PathBuf {
        self.cfg.root.join("releases").join(tag)
    }

    fn live(&self, svc: &mut FakeSystemd, tag: &str) {
        self.publish(tag, GOOD);
        let out = self.run(svc, Release::Tag(tag), false).unwrap();
        assert!(matches!(out, Outcome::Live { .. }), "{out:?}");
    }
}

/// Stands in for systemd: `start` spawns `<root>/current/ut-hub` with `UT_HOME`, stdout to a per-run log.
struct FakeSystemd {
    root: PathBuf,
    data: PathBuf,
    victim: PathBuf,
    logs: PathBuf,
    state: PathBuf,
    /// `<state>/pending` as it was at each start.
    pending_at_start: Vec<String>,
    runs: u32,
    child: Option<(String, Child)>,
    restarted: Vec<String>,
    stops: HashMap<String, u32>,
    /// The unit is the TS hub of the same name.
    foreign: bool,
}

impl FakeSystemd {
    fn new(f: &Fixture) -> Self {
        let logs = f.tmp.path().join("journal");
        fs::create_dir_all(&logs).unwrap();
        Self {
            root: f.cfg.root.clone(),
            data: f.cfg.data.clone(),
            victim: f.victim(),
            logs,
            state: f.cfg.state.clone(),
            pending_at_start: Vec::new(),
            runs: 0,
            child: None,
            restarted: Vec::new(),
            stops: HashMap::new(),
            foreign: false,
        }
    }

    fn running(&mut self) -> Option<String> {
        let (id, child) = self.child.as_mut()?;
        child.try_wait().unwrap().is_none().then(|| id.clone())
    }

    fn output(&self, run: &str) -> String {
        fs::read_to_string(self.logs.join(format!("{run}.log"))).unwrap_or_default()
    }

    fn hub_stops(&self) -> u32 {
        self.stops.get("ut-hub.service").copied().unwrap_or(0)
    }
}

impl Service for FakeSystemd {
    fn stop(&mut self, unit: &str) -> ut_deploy::Result<()> {
        *self.stops.entry(unit.to_owned()).or_default() += 1;
        if let Some((_, mut child)) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        Ok(())
    }

    fn start(&mut self, _unit: &str) -> ut_deploy::Result<String> {
        assert!(
            self.child.is_none(),
            "start while running: deploy must stop first"
        );
        self.runs += 1;
        self.pending_at_start
            .push(fs::read_to_string(self.state.join("pending")).unwrap_or_default());
        let id = format!("run{}", self.runs);
        let out = File::create(self.logs.join(format!("{id}.log"))).unwrap();
        let child = Command::new(self.root.join("current").join("ut-hub"))
            .env("UT_HOME", &self.data)
            .env("UT_ROOT", &self.root)
            .env("VICTIM", &self.victim)
            .stdout(out)
            .spawn()
            .map_err(|e| ut_deploy::Error::Service(format!("spawn: {e}")))?;
        self.child = Some((id.clone(), child));
        Ok(id)
    }

    fn health(&mut self, _unit: &str, run: &str, marker: &str) -> ut_deploy::Result<Health> {
        if self.running().as_deref() != Some(run) {
            return Ok(Health::Dead);
        }
        Ok(if self.output(run).lines().any(|l| l.starts_with(marker)) {
            Health::Up
        } else {
            Health::Starting
        })
    }

    fn try_restart(&mut self, unit: &str) -> ut_deploy::Result<()> {
        self.restarted.push(unit.to_owned());
        Ok(())
    }

    fn active_state(&mut self, _unit: &str) -> ut_deploy::Result<String> {
        Ok(if self.running().is_some() {
            "active"
        } else {
            "inactive"
        }
        .to_owned())
    }

    fn unit_info(&mut self, _unit: &str) -> ut_deploy::Result<UnitInfo> {
        Ok(if self.foreign {
            UnitInfo {
                loaded: true,
                managed: false,
                exec_start:
                    "{ path=/opt/node/bin/node ; argv[]=/opt/node/bin/node hub/src/main.ts }".into(),
            }
        } else {
            UnitInfo {
                loaded: true,
                managed: false,
                exec_start: format!(
                    "{{ path={}/current/ut-hub ; argv[]={}/current/ut-hub }}",
                    self.root.display(),
                    self.root.display()
                ),
            }
        })
    }
}

impl Drop for FakeSystemd {
    fn drop(&mut self) {
        let _ = self.stop("ut-hub.service");
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

#[test]
fn download_verify_switch_timeout_rollback() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);

    // 1. First release, pinned by tag: verified, switched, hub up.
    f.publish("ut-v0.30.0", GOOD);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(
        out,
        Outcome::Live {
            tag: "ut-v0.30.0".into(),
            prev: None
        }
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    let rel = f.rel("ut-v0.30.0");
    for bin in ["ut-hub", "ut", "ut-relay", "ut-node", "ut-deploy"] {
        let mode = fs::metadata(rel.join(bin)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "{bin}");
    }
    assert!(!rel.join("ut-hub-otherarch-linux").exists() && !rel.join("otherarch").exists());
    assert_eq!(svc.restarted, ["ut-relay.service", "ut-node.service"]);
    assert!(f.log().contains(" ut-v0.30.0 ok prev=-"));

    // The hub writes its db while it runs.
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();
    fs::write(f.cfg.data.join("ut.db-wal"), "good-wal").unwrap();

    // Same release again: nothing happens.
    let stops = svc.hub_stops();
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(out, Outcome::AlreadyLive("ut-v0.30.0".into()));
    assert_eq!(svc.hub_stops(), stops, "no restart when already live");

    // 2. The newest release never prints `hub up` (and scribbles on the db): timeout → rollback.
    fs::remove_file(f.cfg.data.join("ut.db-wal")).unwrap(); // stopped cleanly: checkpointed
    f.publish("ut-v0.30.1", SLOW);
    let started = Instant::now();
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert!(
        started.elapsed() >= f.cfg.health_timeout,
        "waited out the health window"
    );
    assert_eq!(
        out,
        Outcome::RolledBack {
            failed: "ut-v0.30.1".into(),
            to: "ut-v0.30.0".into()
        }
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert_eq!(
        fs::read_to_string(rel.join(ROLLBACK_FROM)).unwrap().trim(),
        "ut-v0.30.1"
    );
    assert_eq!(
        f.db(),
        "good-data",
        "db restored from the pre-switch snapshot"
    );
    assert!(
        f.log()
            .contains(" ut-v0.30.1 FAILED prev=ut-v0.30.0 rolled back to ut-v0.30.0")
    );
    assert!(
        svc.output(&format!("run{}", svc.runs)).contains("hub up"),
        "old hub is back up"
    );
    assert!(deploy::status(&f.cfg).contains("rolled back from: ut-v0.30.1"));

    // The timer won't retry a release that already failed.
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(out, Outcome::SkippedFailed("ut-v0.30.1".into()));

    // 3. A release whose hub crashes: rolled back without waiting the full window.
    f.publish("ut-v0.30.2", CRASH);
    let started = Instant::now();
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert!(
        started.elapsed() < f.cfg.health_timeout,
        "a dead start is not waited out"
    );
    assert_eq!(
        out,
        Outcome::RolledBack {
            failed: "ut-v0.30.2".into(),
            to: "ut-v0.30.0".into()
        }
    );

    // 4. A good release goes live; ROLLBACK_FROM stays with the release it was written to.
    f.publish("ut-v0.30.3", GOOD);
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(
        out,
        Outcome::Live {
            tag: "ut-v0.30.3".into(),
            prev: Some("ut-v0.30.0".into())
        }
    );
    assert!(!f.rel("ut-v0.30.3").join(ROLLBACK_FROM).exists());
    let snaps = fs::read_dir(f.cfg.state.join("backups")).unwrap().count();
    assert!(snaps <= f.cfg.keep_snapshots, "snapshots pruned");
    assert!(
        !f.cfg.data.join("backups").exists(),
        "nothing of ours in the data dir"
    );
    assert!(deploy::status(&f.cfg).contains("highest live: ut-v0.30.3"));
}

#[test]
fn first_release_failing_has_nothing_to_roll_back_to() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", CRASH);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(out, Outcome::FailedNoPrev("ut-v0.30.0".into()));
    assert!(out.is_failure());
    assert!(f.log().contains("FAILED prev=- nothing to roll back to"));
    assert_eq!(f.current(), None, "withdrawn: a retry is a fresh install");
    assert!(
        !deploy::status(&f.cfg).contains("highest live"),
        "never up, so no high-water mark"
    );

    // The timer does not retry a release whose last switch failed.
    let runs = svc.runs;
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(out, Outcome::SkippedFailed("ut-v0.30.0".into()));
    assert_eq!(svc.runs, runs);

    // The cause is fixed (same tag re-published here; on a host, config in UT_HOME): a retry by hand goes live.
    f.publish("ut-v0.30.0", GOOD);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert!(matches!(out, Outcome::Live { .. }), "{out:?}");
    assert!(deploy::status(&f.cfg).contains("highest live: ut-v0.30.0"));
    // The last switch is ok now (N2): the timer is happy with it.
    assert_eq!(
        f.run(&mut svc, Release::Newest, true).unwrap(),
        Outcome::AlreadyLive("ut-v0.30.0".into())
    );
}

#[test]
fn a_manual_run_puts_a_stopped_or_failed_live_release_through_the_gate() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    let tag = Release::Tag("ut-v0.30.0");

    // Running: nothing to do.
    let runs = svc.runs;
    assert_eq!(
        f.run(&mut svc, tag, false).unwrap(),
        Outcome::AlreadyLive("ut-v0.30.0".into())
    );
    assert_eq!(svc.runs, runs);

    // Stopped: started through the gate.
    svc.stop("ut-hub.service").unwrap();
    assert_eq!(
        f.run(&mut svc, tag, false).unwrap(),
        Outcome::Restarted("ut-v0.30.0".into())
    );
    assert!(svc.running().is_some());

    // It no longer comes up (say, a config change): non-zero exit, hub left stopped, recorded as FAILED.
    fs::write(f.rel("ut-v0.30.0").join("ut-hub"), CRASH).unwrap();
    svc.stop("ut-hub.service").unwrap();
    let out = f.run(&mut svc, tag, false).unwrap();
    assert_eq!(out, Outcome::StillDown("ut-v0.30.0".into()));
    assert!(out.is_failure());
    assert!(f.log().contains("did not come up when started by hand"));
    // The timer does not keep starting it.
    let runs = svc.runs;
    f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(svc.runs, runs);

    // Fixed: its last start FAILED, so a manual run re-gates it even if something started it meanwhile.
    fs::write(f.rel("ut-v0.30.0").join("ut-hub"), GOOD).unwrap();
    svc.start("ut-hub.service").unwrap();
    assert_eq!(
        f.run(&mut svc, tag, false).unwrap(),
        Outcome::Restarted("ut-v0.30.0".into())
    );
    assert_eq!(
        f.run(&mut svc, tag, false).unwrap(),
        Outcome::AlreadyLive("ut-v0.30.0".into())
    );
    // N2: only the last record counts. The earlier FAILED no longer stops the timer from restarting it.
    svc.stop("ut-hub.service").unwrap();
    f.run(&mut svc, Release::Newest, true).unwrap();
    assert!(svc.running().is_some(), "the timer started it again");
}

#[test]
fn tampered_binary_changes_nothing_and_backs_off() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    let runs = svc.runs;

    let dir = f.publish("ut-v0.30.1", GOOD);
    fs::write(
        dir.join(format!("ut-hub-{ARCH}-linux")),
        "#!/bin/sh\necho owned\n",
    )
    .unwrap();
    let err = f.run(&mut svc, Release::Newest, true).unwrap_err();
    assert!(
        matches!(&err, Error::Hash { file } if file == "ut-hub-testarch-linux"),
        "{err}"
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert_eq!(svc.runs, runs, "hub never restarted");
    assert!(!f.rel("ut-v0.30.1").exists());
    assert!(!f.cfg.root.join("releases/.incoming").exists());
    assert!(f.log().contains(" ut-v0.30.1 FAILED-PREP prev=ut-v0.30.0 "));

    // The timer backs off instead of downloading it again every 5 minutes; a manual run still tries.
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(out, Outcome::SkippedBackoff("ut-v0.30.1".into()));
    assert!(f.run(&mut svc, Release::Newest, false).is_err());
}

#[test]
fn wrong_key_and_wrong_tag_are_refused_before_any_binary() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", GOOD);

    let other = SigningKey::from_bytes(&[9u8; 32]).verifying_key();
    let req = Fixture::req(Release::Tag("ut-v0.30.0"), false);
    let err = deploy::deploy(&f.cfg, &[other], &Dir::tree(&f.src), &mut svc, req).unwrap_err();
    assert!(matches!(err, Error::Signature), "{err}");

    // A validly signed older release served under a newer tag's name, by tag or as the newest.
    let old = f.publish("ut-v0.29.9", GOOD);
    copy_dir(&old, &f.src.join("ut-v0.31.0"));
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.31.0"), false)
        .unwrap_err();
    assert!(
        matches!(&err, Error::TagMismatch { got, .. } if got == "ut-v0.29.9"),
        "{err}"
    );
    assert_eq!(f.current(), None);
    assert_eq!(svc.runs, 0);

    // The timer walks down past both (they failed verification just now and back off) to one that verifies (N5).
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(
        out,
        Outcome::Live {
            tag: "ut-v0.29.9".into(),
            prev: None
        }
    );
    assert!(f.log().contains(" ut-v0.31.0 FAILED-PREP "));
    assert!(f.log().contains(" ut-v0.30.0 FAILED-PREP "));

    // Key rotation: the key file's second line verifies too.
    let out = deploy::deploy(&f.cfg, &[other, f.key()], &Dir::tree(&f.src), &mut svc, req).unwrap();
    assert!(matches!(out, Outcome::Live { .. }), "{out:?}");
}

#[test]
fn no_restart_stages_without_touching_services() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", GOOD);
    let req = Request {
        restart: false,
        ..Fixture::req(Release::Tag("ut-v0.30.0"), false)
    };
    let out = f.run_req(&mut svc, req).unwrap();
    assert_eq!(out, Outcome::Staged("ut-v0.30.0".into()));
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert!(svc.stops.is_empty() && svc.runs == 0);
}

#[test]
fn failed_snapshot_brings_the_live_release_back() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();
    fs::write(f.cfg.state.join("backups"), "not a directory").unwrap();

    f.publish("ut-v0.30.1", GOOD);
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.30.1"), false)
        .unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err}");
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert!(
        svc.running().is_some(),
        "old hub restarted after the hub was stopped for the snapshot"
    );
    assert!(f.log().contains(" ut-v0.30.1 FAILED-PREP "));
    assert!(deploy::status(&f.cfg).contains("live: ut-v0.30.0"));
    assert!(
        !deploy::status(&f.cfg).contains("interrupted"),
        "pending cleared"
    );
}

#[test]
fn rollback_to_a_release_that_is_not_up_either() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    fs::write(f.rel("ut-v0.30.0").join("ut-hub"), CRASH).unwrap();
    f.publish("ut-v0.30.1", CRASH);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.1"), false).unwrap();
    assert_eq!(
        out,
        Outcome::RollbackUnhealthy {
            failed: "ut-v0.30.1".into(),
            to: "ut-v0.30.0".into()
        }
    );
    assert!(out.is_failure());
    assert!(f.log().contains("rollback to ut-v0.30.0 also unhealthy"));
}

#[test]
fn switching_back_fails_leaves_the_hub_stopped() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    f.publish("ut-v0.30.1", BLOCK_SWITCH);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.1"), false).unwrap();
    assert_eq!(
        out,
        Outcome::SwitchBackFailed {
            failed: "ut-v0.30.1".into(),
            to: "ut-v0.30.0".into()
        }
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.1"));
    assert!(
        svc.running().is_none(),
        "the failed release is not started again"
    );
    assert!(f.log().contains("switching back to ut-v0.30.0 failed"));

    // Nor by the timer, which sees it as live but FAILED.
    let runs = svc.runs;
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(out, Outcome::AlreadyLive("ut-v0.30.1".into()));
    assert_eq!(svc.runs, runs);
}

#[test]
fn log_and_restore_failures_do_not_hide_the_outcome() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();

    // deploys.log can't be written (a full disk looks the same): the release is still live, and says so.
    fs::rename(f.cfg.root.join("deploys.log"), f.tmp.path().join("log.bak")).unwrap();
    fs::create_dir(f.cfg.root.join("deploys.log")).unwrap();
    f.publish("ut-v0.30.1", GOOD);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.1"), false).unwrap();
    assert!(matches!(out, Outcome::Live { .. }), "{out:?}");
    fs::remove_dir(f.cfg.root.join("deploys.log")).unwrap();

    // The snapshot can't go back (a directory is in the way): still rolled back, and the log says what's missing.
    f.publish("ut-v0.30.2", DB_TO_DIR);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.2"), false).unwrap();
    assert_eq!(
        out,
        Outcome::RolledBack {
            failed: "ut-v0.30.2".into(),
            to: "ut-v0.30.1".into()
        }
    );
    assert!(
        f.log()
            .contains("rolled back to ut-v0.30.1 (ut.db restore failed:"),
        "{}",
        f.log()
    );
}

#[test]
fn the_timer_never_goes_below_the_high_water_mark() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    f.live(&mut svc, "ut-v0.30.1");

    // The newest release is deleted from GitHub: the timer does not go back to the one before.
    fs::remove_dir_all(f.src.join("ut-v0.30.1")).unwrap();
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(
        out,
        Outcome::SkippedNotNewer {
            tag: "ut-v0.30.0".into(),
            high: "ut-v0.30.1".into()
        }
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.1"));

    // By hand, only with --allow-downgrade.
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.30.0"), false)
        .unwrap_err();
    assert!(matches!(err, Error::Downgrade { .. }), "{err}");
    let req = Request {
        allow_downgrade: true,
        ..Fixture::req(Release::Tag("ut-v0.30.0"), false)
    };
    let out = f.run_req(&mut svc, req).unwrap();
    assert!(matches!(out, Outcome::Live { .. }), "{out:?}");
    assert!(
        f.run_req(
            &mut svc,
            Request {
                allow_downgrade: true,
                ..Fixture::req(Release::Newest, false)
            }
        )
        .is_err(),
        "--allow-downgrade needs a tag"
    );

    // The explicit downgrade sticks: the timer won't undo it with the release it came from …
    f.publish("ut-v0.30.1", GOOD);
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert!(matches!(out, Outcome::SkippedNotNewer { .. }), "{out:?}");
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));

    // … but a newer one goes live.
    f.publish("ut-v0.30.2", GOOD);
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert!(matches!(out, Outcome::Live { .. }), "{out:?}");
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.2"));
}

#[test]
fn a_second_run_is_locked_out() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    let held = File::options()
        .write(true)
        .open(f.cfg.root.join(".lock"))
        .unwrap();
    // Retried like deploy's own lock: a child forked by another test may briefly share the previous holder's fd.
    let deadline = Instant::now() + Duration::from_secs(2);
    while held.try_lock().is_err() {
        assert!(Instant::now() < deadline, "lock never free");
        std::thread::sleep(Duration::from_millis(20));
    }
    f.publish("ut-v0.30.1", GOOD);
    let err = f.run(&mut svc, Release::Newest, true).unwrap_err();
    assert!(matches!(err, Error::Locked), "{err}");
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    drop(held);
    assert!(matches!(
        f.run(&mut svc, Release::Newest, true).unwrap(),
        Outcome::Live { .. }
    ));
}

#[test]
fn old_releases_and_snapshots_are_pruned() {
    let mut f = Fixture::new();
    f.cfg.keep_releases = 1;
    let mut svc = FakeSystemd::new(&f);
    for i in 0..6 {
        fs::write(f.cfg.data.join("ut.db"), format!("data {i}")).unwrap();
        f.live(&mut svc, &format!("ut-v0.30.{i}"));
    }
    let left: Vec<String> = fs::read_dir(f.cfg.root.join("releases"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| !n.starts_with('.'))
        .collect();
    assert!(
        left.len() <= 3,
        "current + previous + keep_releases: {left:?}"
    );
    assert!(left.contains(&"ut-v0.30.5".into()) && left.contains(&"ut-v0.30.4".into()));
    let snaps = fs::read_dir(f.cfg.state.join("backups")).unwrap().count();
    assert_eq!(snaps, f.cfg.keep_snapshots);
}

#[test]
fn links_in_the_data_dir_are_never_followed() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    let victim = f.victim();
    // Where the old layout pruned snapshots: a link to someone else's directory.
    symlink(victim.join("dir"), f.cfg.data.join("backups")).unwrap();
    f.live(&mut svc, "ut-v0.30.0");
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();

    // A release (or anything else running as the hub's account) plants links where the restore writes.
    f.publish("ut-v0.30.1", EVIL);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.1"), false).unwrap();
    assert!(matches!(out, Outcome::RolledBack { .. }), "{out:?}");
    assert_eq!(fs::read_to_string(victim.join("file")).unwrap(), "victim");
    let db = fs::symlink_metadata(f.cfg.data.join("ut.db")).unwrap();
    assert!(db.is_file(), "the link was replaced, not written through");
    assert_eq!(f.db(), "good-data");
    assert!(
        fs::symlink_metadata(f.cfg.data.join("ut.db-wal")).is_err(),
        "link removed"
    );
    assert!(fs::symlink_metadata(f.cfg.data.join(".ut.db.restore")).is_err());

    // A link already there when the snapshot is taken: refused before the hub goes down.
    fs::remove_file(f.cfg.data.join("ut.db")).unwrap();
    symlink(victim.join("file"), f.cfg.data.join("ut.db")).unwrap();
    f.publish("ut-v0.30.2", GOOD);
    let stops = svc.hub_stops();
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.30.2"), false)
        .unwrap_err();
    assert!(matches!(err, Error::Unsafe(_)), "{err}");
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert!(svc.running().is_some(), "the live hub kept running");
    assert_eq!(svc.hub_stops(), stops, "refused before the hub was stopped");

    // A hard link to someone else's file: refused too.
    fs::remove_file(f.cfg.data.join("ut.db")).unwrap();
    fs::hard_link(victim.join("file"), f.cfg.data.join("ut.db")).unwrap();
    let err = f
        .run_req(&mut svc, Fixture::req(Release::Tag("ut-v0.30.2"), false))
        .unwrap_err();
    assert!(matches!(err, Error::Unsafe(_)), "{err}");

    assert_eq!(fs::read_to_string(victim.join("file")).unwrap(), "victim");
    assert_eq!(fs::read_to_string(victim.join("dir/keep")).unwrap(), "keep");
}

#[test]
fn hub_up_must_start_a_line_and_stay_up() {
    let mut f = Fixture::new();
    f.cfg.settle = Duration::from_millis(600);
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");

    f.publish("ut-v0.30.1", UP_THEN_DIE);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.1"), false).unwrap();
    assert!(
        matches!(out, Outcome::RolledBack { .. }),
        "died while settling: {out:?}"
    );

    f.publish("ut-v0.30.2", QUOTES_MARKER);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.2"), false).unwrap();
    assert!(
        matches!(out, Outcome::RolledBack { .. }),
        "marker mid-line: {out:?}"
    );
}

#[test]
fn an_interrupted_deploy_is_finished_by_the_next_run() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");

    // A deployer killed after switching to a bad release: `current` moved, the hub is down, `pending` is left.
    f.publish("ut-v0.30.1", SLOW);
    let staged = Request {
        restart: false,
        ..Fixture::req(Release::Tag("ut-v0.30.1"), false)
    };
    assert_eq!(
        f.run_req(&mut svc, staged).unwrap(),
        Outcome::Staged("ut-v0.30.1".into())
    );
    svc.stop("ut-hub.service").unwrap();
    Pending {
        tag: "ut-v0.30.1".into(),
        prev: Some("ut-v0.30.0".into()),
        snapshot: None,
    }
    .write(&f.cfg)
    .unwrap();
    assert!(deploy::status(&f.cfg).contains("interrupted: ut-v0.30.1"));

    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(out, Outcome::SkippedFailed("ut-v0.30.1".into()));
    assert_eq!(
        f.current().as_deref(),
        Some("ut-v0.30.0"),
        "rolled back first"
    );
    assert!(svc.running().is_some());
    assert!(!deploy::status(&f.cfg).contains("interrupted"));

    // Killed before the switch: the live release is just started again.
    Pending {
        tag: "ut-v0.30.9".into(),
        prev: Some("ut-v0.30.0".into()),
        snapshot: None,
    }
    .write(&f.cfg)
    .unwrap();
    svc.stop("ut-hub.service").unwrap();
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(out, Outcome::AlreadyLive("ut-v0.30.0".into()));
    assert!(svc.running().is_some());
    assert!(
        f.log()
            .contains(" ut-v0.30.9 FAILED-PREP prev=ut-v0.30.0 interrupted before the switch")
    );

    // Already live but stopped (no pending): started again.
    svc.stop("ut-hub.service").unwrap();
    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert!(matches!(out, Outcome::SkippedFailed(_)), "{out:?}");
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), true).unwrap();
    assert_eq!(out, Outcome::AlreadyLive("ut-v0.30.0".into()));
    assert!(svc.running().is_some(), "started");
}

#[test]
fn a_unit_we_did_not_install_is_never_touched() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    svc.foreign = true;
    f.publish("ut-v0.30.0", GOOD);
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.30.0"), false)
        .unwrap_err();
    assert!(matches!(err, Error::NotOurs { .. }), "{err}");
    assert!(
        svc.stops.is_empty() && svc.runs == 0,
        "the TS hub was left alone"
    );
}

#[test]
fn low_disk_refuses_before_stopping_the_hub() {
    let mut f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();
    f.cfg.min_free = u64::MAX / 4;
    f.publish("ut-v0.30.1", GOOD);
    let stops = svc.hub_stops();
    let err = f.run(&mut svc, Release::Newest, true).unwrap_err();
    assert!(matches!(err, Error::Space(_)), "{err}");
    assert_eq!(svc.hub_stops(), stops, "the hub was not stopped");
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert_eq!(
        f.run(&mut svc, Release::Newest, true).unwrap(),
        Outcome::SkippedBackoff("ut-v0.30.1".into())
    );
}

#[test]
fn a_deployer_that_does_not_run_here_is_refused() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    let runs = svc.runs;
    f.publish_with(
        "ut-v0.30.1",
        GOOD,
        "#!/bin/sh\necho 'wrong arch' >&2\nexit 3\n",
    );
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.30.1"), false)
        .unwrap_err();
    assert!(
        matches!(&err, Error::Service(m) if m.contains("wrong arch")),
        "{err}"
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert_eq!(svc.runs, runs);
    assert!(!f.rel("ut-v0.30.1").exists());
}

/// A source that is down: the timer must still bring a stopped live hub back.
struct Offline;

impl Source for Offline {
    fn tags(&self) -> ut_deploy::Result<Option<Vec<String>>> {
        Err(Error::Fetch("offline".into()))
    }
    fn fetch(&self, _: Option<&str>, name: &str, _: &Path) -> ut_deploy::Result<()> {
        Err(Error::Fetch(format!("{name}: offline")))
    }
}

#[test]
fn a_bad_newest_release_does_not_block_the_next_one() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");

    f.publish("ut-v0.30.1", GOOD);
    // The highest one is signed with a key this deployer doesn't have.
    let bad = f.publish("ut-v0.30.2", GOOD);
    let sums = fs::read(bad.join("SHA256SUMS")).unwrap();
    let other = SigningKey::from_bytes(&[7u8; 32]);
    fs::write(bad.join("SHA256SUMS.sig"), other.sign(&sums).to_bytes()).unwrap();

    let out = f.run(&mut svc, Release::Newest, true).unwrap();
    assert_eq!(
        out,
        Outcome::Live {
            tag: "ut-v0.30.1".into(),
            prev: Some("ut-v0.30.0".into())
        }
    );
    assert!(f.log().contains(" ut-v0.30.2 FAILED-PREP "), "{}", f.log());
    // Next round: the bad one backs off, and the live one is the next candidate.
    assert_eq!(
        f.run(&mut svc, Release::Newest, true).unwrap(),
        Outcome::SkippedBackoff("ut-v0.30.2".into())
    );

    // A test build is never picked unasked (N6), only by name.
    f.publish("ut-v0.31.0-rc.1", GOOD);
    assert!(!matches!(
        f.run(&mut svc, Release::Newest, true).unwrap(),
        Outcome::Live { .. }
    ));
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.1"));
    let out = f
        .run(&mut svc, Release::Tag("ut-v0.31.0-rc.1"), false)
        .unwrap();
    assert!(matches!(out, Outcome::Live { .. }), "{out:?}");

    // GitHub is down and the hub stopped: the timer starts the live release before asking the network.
    svc.stop("ut-hub.service").unwrap();
    let req = Fixture::req(Release::Newest, true);
    let err = deploy::deploy(&f.cfg, &[f.key()], &Offline, &mut svc, req).unwrap_err();
    assert!(matches!(err, Error::Fetch(_)), "{err}");
    assert!(svc.running().is_some(), "started without the network");
}

#[test]
fn the_snapshot_is_in_pending_before_the_switch_and_never_restored_after_a_start() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.live(&mut svc, "ut-v0.30.0");
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();

    // The new release's first start already finds its snapshot recorded.
    f.publish("ut-v0.30.1", SLOW);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.1"), false).unwrap();
    assert!(matches!(out, Outcome::RolledBack { .. }), "{out:?}");
    let at_new = svc
        .pending_at_start
        .iter()
        .find(|p| p.starts_with("tag ut-v0.30.1\n"))
        .expect("pending at the new release's start");
    assert!(
        at_new.contains(&format!(
            "snapshot {}",
            f.cfg.state.join("backups").display()
        )),
        "{at_new}"
    );
    assert_eq!(f.db(), "good-data");

    // Killed after the rollback switched back (restore done) with the old release started and writing: the snapshot is
    // still in `pending`, but the next run must not restore it over what the old release wrote since.
    let snap = f.cfg.state.join("backups").join("1-ut-v0.30.2");
    fs::create_dir_all(&snap).unwrap();
    fs::write(snap.join("ut.db"), "stale-snapshot").unwrap();
    fs::write(f.cfg.data.join("ut.db"), "written-after-rollback").unwrap();
    fs::write(f.rel("ut-v0.30.0").join(ROLLBACK_FROM), "ut-v0.30.2\n").unwrap();
    Pending {
        tag: "ut-v0.30.2".into(),
        prev: Some("ut-v0.30.0".into()),
        snapshot: Some(snap.clone()),
    }
    .write(&f.cfg)
    .unwrap();
    svc.stop("ut-hub.service").unwrap();
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(out, Outcome::AlreadyLive("ut-v0.30.0".into()));
    assert_eq!(f.db(), "written-after-rollback");
    assert!(svc.running().is_some());
    assert!(
        f.log()
            .contains("rolled back to ut-v0.30.0 (finished after an interruption)")
    );
    assert!(!deploy::status(&f.cfg).contains("interrupted"));

    // Killed after switching to a release that does come up: it is seen up, so its writes stay (no restore).
    f.publish("ut-v0.30.3", GOOD);
    let staged = Request {
        restart: false,
        ..Fixture::req(Release::Tag("ut-v0.30.3"), false)
    };
    f.run_req(&mut svc, staged).unwrap();
    svc.stop("ut-hub.service").unwrap();
    Pending {
        tag: "ut-v0.30.3".into(),
        prev: Some("ut-v0.30.0".into()),
        snapshot: Some(snap),
    }
    .write(&f.cfg)
    .unwrap();
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.3"), false).unwrap();
    assert_eq!(out, Outcome::AlreadyLive("ut-v0.30.3".into()));
    assert_eq!(f.db(), "written-after-rollback");
    assert!(
        f.log()
            .contains(" ut-v0.30.3 ok prev=ut-v0.30.0 (after an interrupted deploy)")
    );
}
