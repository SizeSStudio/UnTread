//! G1 end to end in a TempDir with fake binaries: download → verify → switch → `hub up` timeout → rollback.
//! The fake service runs `<root>/current/ut-hub` the way the unit does, so the switch is exercised for real.

use std::collections::HashMap;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use ut_deploy::Error;
use ut_deploy::deploy::{self, Config, Outcome, ROLLBACK_FROM, Request};
use ut_deploy::service::{Health, Service};
use ut_deploy::source::{Dir, Release};

const ARCH: &str = "testarch";

/// Prints `hub up` and stays: a good release.
const GOOD: &str = "#!/bin/sh\necho \"hub up (fake $0)\"\nexec sleep 60\n";
/// Migrates the db, then never says `hub up`: rolled back on timeout.
const SLOW: &str =
    "#!/bin/sh\necho migrated-by-bad > \"$UT_HOME/ut.db\"\necho starting\nexec sleep 60\n";
/// Dies right away: rolled back without waiting out the timeout.
const CRASH: &str = "#!/bin/sh\necho boom >&2\nexit 1\n";

struct Fixture {
    _tmp: TempDir,
    src: PathBuf,
    cfg: Config,
    signer: SigningKey,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("gh");
        let mut cfg = Config::new(tmp.path().join("srv-ut"), tmp.path().join("data"));
        cfg.arch = ARCH.into();
        cfg.group = None;
        cfg.also_restart = vec!["ut-relay.service".into()];
        cfg.health_timeout = Duration::from_millis(1500);
        cfg.poll = Duration::from_millis(50);
        fs::create_dir_all(&cfg.data).unwrap();
        Self {
            _tmp: tmp,
            src,
            cfg,
            signer: SigningKey::from_bytes(&[42u8; 32]),
        }
    }

    fn key(&self) -> VerifyingKey {
        self.signer.verifying_key()
    }

    /// A release laid out like GitHub's: `<src>/<tag>/…`, optionally also as `latest`.
    fn publish(&self, tag: &str, hub: &str, latest: bool) -> PathBuf {
        let dir = self.src.join(tag);
        fs::create_dir_all(&dir).unwrap();
        let files: [(&str, String); 4] = [
            ("ut-hub", hub.to_owned()),
            ("ut", "#!/bin/sh\necho cli\n".to_owned()),
            ("ut-relay", "#!/bin/sh\nexec sleep 60\n".to_owned()),
            ("ut-deploy", format!("#!/bin/sh\necho {tag}\n")),
        ];
        let mut names = vec!["VERSION".to_owned()];
        fs::write(dir.join("VERSION"), format!("{tag}\ndeadbeef\n")).unwrap();
        for (bin, body) in &files {
            let name = format!("{bin}-{ARCH}-linux");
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
        if latest {
            let l = self.src.join("latest");
            let _ = fs::remove_dir_all(&l);
            fs::create_dir_all(&l).unwrap();
            for e in fs::read_dir(&dir).unwrap().flatten() {
                fs::copy(e.path(), l.join(e.file_name())).unwrap();
            }
        }
        dir
    }

    fn run(
        &self,
        svc: &mut FakeSystemd,
        release: Release<'_>,
        if_new: bool,
    ) -> ut_deploy::Result<Outcome> {
        let req = Request {
            release,
            if_new,
            restart: true,
        };
        deploy::deploy(&self.cfg, &self.key(), &Dir::tree(&self.src), svc, req)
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
}

/// Stands in for systemd: `start` spawns `<root>/current/ut-hub` with `UT_HOME`, stdout to a per-run log.
struct FakeSystemd {
    root: PathBuf,
    data: PathBuf,
    logs: PathBuf,
    runs: u32,
    child: Option<(String, Child)>,
    restarted: Vec<String>,
    stops: HashMap<String, u32>,
}

impl FakeSystemd {
    fn new(f: &Fixture) -> Self {
        let logs = f.cfg.root.parent().unwrap().join("journal");
        fs::create_dir_all(&logs).unwrap();
        Self {
            root: f.cfg.root.clone(),
            data: f.cfg.data.clone(),
            logs,
            runs: 0,
            child: None,
            restarted: Vec::new(),
            stops: HashMap::new(),
        }
    }

    fn running(&mut self) -> Option<String> {
        let (id, child) = self.child.as_mut()?;
        child.try_wait().unwrap().is_none().then(|| id.clone())
    }

    fn output(&self, run: &str) -> String {
        fs::read_to_string(self.logs.join(format!("{run}.log"))).unwrap_or_default()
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
        let id = format!("run{}", self.runs);
        let out = File::create(self.logs.join(format!("{id}.log"))).unwrap();
        let child = Command::new(self.root.join("current").join("ut-hub"))
            .env("UT_HOME", &self.data)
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
        Ok(if self.output(run).contains(marker) {
            Health::Up
        } else {
            Health::Starting
        })
    }

    fn try_restart(&mut self, unit: &str) -> ut_deploy::Result<()> {
        self.restarted.push(unit.to_owned());
        Ok(())
    }
}

impl Drop for FakeSystemd {
    fn drop(&mut self) {
        let _ = self.stop("ut-hub.service");
    }
}

#[test]
fn download_verify_switch_timeout_rollback() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);

    // 1. First release, pinned by tag: verified, switched, hub up.
    f.publish("ut-v0.30.0", GOOD, false);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(
        out,
        Outcome::Live {
            tag: "ut-v0.30.0".into(),
            prev: None
        }
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    let rel = f.cfg.root.join("releases/ut-v0.30.0");
    for bin in ["ut-hub", "ut", "ut-relay", "ut-deploy"] {
        let mode = fs::metadata(rel.join(bin)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750, "{bin}");
    }
    assert!(!rel.join("ut-hub-otherarch-linux").exists() && !rel.join("otherarch").exists());
    assert_eq!(svc.restarted, ["ut-relay.service"]);
    assert!(f.log().contains(" ut-v0.30.0 ok prev=-"));

    // The hub writes its db while it runs.
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();
    fs::write(f.cfg.data.join("ut.db-wal"), "good-wal").unwrap();

    // Same release again: nothing happens.
    let stops = svc.stops.get("ut-hub.service").copied();
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(out, Outcome::AlreadyLive("ut-v0.30.0".into()));
    assert_eq!(
        svc.stops.get("ut-hub.service").copied(),
        stops,
        "no restart when already live"
    );

    // 2. `latest` is a release that never prints `hub up` (and scribbles on the db): timeout → rollback.
    fs::remove_file(f.cfg.data.join("ut.db-wal")).unwrap(); // stopped cleanly: checkpointed
    f.publish("ut-v0.30.1", SLOW, true);
    let started = std::time::Instant::now();
    let out = f.run(&mut svc, Release::Latest, true).unwrap();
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
    assert!(deploy::status(&f.cfg.root).contains("rolled back from: ut-v0.30.1"));

    // The timer won't retry a release that already failed.
    let out = f.run(&mut svc, Release::Latest, true).unwrap();
    assert_eq!(out, Outcome::SkippedFailed("ut-v0.30.1".into()));

    // 3. A release whose hub crashes: rolled back without waiting the full window.
    f.publish("ut-v0.30.2", CRASH, true);
    let started = std::time::Instant::now();
    let out = f.run(&mut svc, Release::Latest, true).unwrap();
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
    f.publish("ut-v0.30.3", GOOD, true);
    let out = f.run(&mut svc, Release::Latest, true).unwrap();
    assert_eq!(
        out,
        Outcome::Live {
            tag: "ut-v0.30.3".into(),
            prev: Some("ut-v0.30.0".into())
        }
    );
    assert!(
        !f.cfg
            .root
            .join("releases/ut-v0.30.3")
            .join(ROLLBACK_FROM)
            .exists()
    );
    let snaps = fs::read_dir(f.cfg.data.join("backups/deploy"))
        .unwrap()
        .count();
    assert!(
        snaps <= f.cfg.keep_snapshots,
        "snapshots pruned to {}",
        f.cfg.keep_snapshots
    );
}

#[test]
fn first_release_failing_has_nothing_to_roll_back_to() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", CRASH, false);
    let out = f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    assert_eq!(out, Outcome::FailedNoPrev("ut-v0.30.0".into()));
    assert!(out.is_failure());
    assert!(f.log().contains("FAILED prev=- nothing to roll back to"));
}

#[test]
fn tampered_binary_changes_nothing() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", GOOD, false);
    f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    let runs = svc.runs;

    let dir = f.publish("ut-v0.30.1", GOOD, false);
    fs::write(
        dir.join(format!("ut-hub-{ARCH}-linux")),
        "#!/bin/sh\necho owned\n",
    )
    .unwrap();
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.30.1"), false)
        .unwrap_err();
    assert!(
        matches!(&err, Error::Hash { file } if file == "ut-hub-testarch-linux"),
        "{err}"
    );
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert_eq!(svc.runs, runs, "hub never restarted");
    assert!(!f.cfg.root.join("releases/ut-v0.30.1").exists());
    assert!(!f.cfg.root.join("releases/.incoming").exists());
}

#[test]
fn wrong_key_and_wrong_tag_are_refused_before_any_binary() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", GOOD, false);

    let other = SigningKey::from_bytes(&[9u8; 32]).verifying_key();
    let req = Request {
        release: Release::Tag("ut-v0.30.0"),
        if_new: false,
        restart: true,
    };
    let err = deploy::deploy(&f.cfg, &other, &Dir::tree(&f.src), &mut svc, req).unwrap_err();
    assert!(matches!(err, Error::Signature), "{err}");

    // A validly signed older release served under a newer tag's name.
    let old = f.publish("ut-v0.29.9", GOOD, false);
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
}

#[test]
fn no_restart_stages_without_touching_services() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", GOOD, false);
    let req = Request {
        release: Release::Tag("ut-v0.30.0"),
        if_new: false,
        restart: false,
    };
    let out = deploy::deploy(&f.cfg, &f.key(), &Dir::tree(&f.src), &mut svc, req).unwrap();
    assert_eq!(out, Outcome::Staged("ut-v0.30.0".into()));
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert!(svc.stops.is_empty() && svc.runs == 0);
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

#[test]
fn failed_snapshot_brings_the_live_release_back() {
    let f = Fixture::new();
    let mut svc = FakeSystemd::new(&f);
    f.publish("ut-v0.30.0", GOOD, false);
    f.run(&mut svc, Release::Tag("ut-v0.30.0"), false).unwrap();
    fs::write(f.cfg.data.join("ut.db"), "good-data").unwrap();
    fs::write(f.cfg.data.join("backups"), "not a directory").unwrap();

    f.publish("ut-v0.30.1", GOOD, false);
    let err = f
        .run(&mut svc, Release::Tag("ut-v0.30.1"), false)
        .unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err}");
    assert_eq!(f.current().as_deref(), Some("ut-v0.30.0"));
    assert!(
        svc.running().is_some(),
        "old hub restarted after the hub was stopped for the snapshot"
    );
}
