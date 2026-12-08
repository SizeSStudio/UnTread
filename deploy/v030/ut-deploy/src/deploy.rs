//! Server layout (`deploy/v030/README.md`):
//!
//! ```text
//! <root>/releases/<tag>/{ut-hub,ut,ut-relay,…,VERSION,SHA256SUMS,SHA256SUMS.sig[,ROLLBACK_FROM]}
//! <root>/current -> releases/<tag>          what the units run
//! <root>/deploys.log                        `<unix secs> <tag> <ok|FAILED|staged> prev=<tag|->[ …]`
//! <data>/ut.db                              the hub's database (UT_HOME), snapshotted before each switch
//! <data>/backups/deploy/<unix secs>-<tag>/  those snapshots
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ed25519_dalek::VerifyingKey;

use crate::release::{self, Manifest};
use crate::service::{Health, Service};
use crate::source::{Release, Source};
use crate::{Error, Result};

/// What `ut-hub` prints once it serves (crates/ut-hub/src/bin/ut_hub.rs). The contract, so not configurable.
pub const UP_MARKER: &str = "hub up";
pub const ROLLBACK_FROM: &str = "ROLLBACK_FROM";
const DB_FILES: [&str; 3] = ["ut.db", "ut.db-wal", "ut.db-shm"];

#[derive(Debug, Clone)]
pub struct Config {
    /// `/srv/ut`.
    pub root: PathBuf,
    /// The hub's `UT_HOME`, `/srv/data/ut-app`.
    pub data: PathBuf,
    /// `std::env::consts::ARCH`: `x86_64`, `aarch64`.
    pub arch: String,
    pub hub_unit: String,
    /// Restarted (only if running) after the hub is up, so they pick up the same release.
    pub also_restart: Vec<String>,
    /// Releases are chowned `root:<group>` so the services can run but not modify them. `None` in tests.
    pub group: Option<String>,
    /// G1: 15 s.
    pub health_timeout: Duration,
    pub poll: Duration,
    /// Old releases kept besides `current` and the one before it.
    pub keep_releases: usize,
    pub keep_snapshots: usize,
}

impl Config {
    pub fn new(root: impl Into<PathBuf>, data: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            data: data.into(),
            arch: std::env::consts::ARCH.to_owned(),
            hub_unit: "ut-hub.service".to_owned(),
            also_restart: vec!["ut-relay.service".to_owned()],
            group: Some("ut".to_owned()),
            health_timeout: Duration::from_secs(15),
            poll: Duration::from_millis(250),
            keep_releases: 3,
            keep_snapshots: 3,
        }
    }

    fn releases(&self) -> PathBuf {
        self.root.join("releases")
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub release: Release<'a>,
    /// Timer mode: quiet no-op when the release is live or already failed once.
    pub if_new: bool,
    /// `false`: verify, unpack and switch `current`, but leave the services alone (first install).
    pub restart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Live {
        tag: String,
        prev: Option<String>,
    },
    AlreadyLive(String),
    SkippedFailed(String),
    Staged(String),
    RolledBack {
        failed: String,
        to: String,
    },
    /// Rolled back, but the old release didn't come up either.
    RollbackUnhealthy {
        failed: String,
        to: String,
    },
    /// Nothing to roll back to; `current` stays on the failed release.
    FailedNoPrev(String),
}

impl Outcome {
    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            Self::RolledBack { .. } | Self::RollbackUnhealthy { .. } | Self::FailedNoPrev(_)
        )
    }
}

pub fn deploy(
    cfg: &Config,
    key: &VerifyingKey,
    src: &dyn Source,
    svc: &mut dyn Service,
    req: Request<'_>,
) -> Result<Outcome> {
    let releases = cfg.releases();
    fs::create_dir_all(&releases).map_err(Error::io("create", &releases))?;
    let _lock = lock(&cfg.root)?;

    let incoming = releases.join(".incoming");
    if incoming.exists() {
        fs::remove_dir_all(&incoming).map_err(Error::io("remove", &incoming))?;
    }
    mkdir_mode(&incoming, 0o700)?;
    let got = fetch_release(cfg, key, src, req, &incoming);
    let (tag, manifest_bins) = match got {
        Ok(Fetched::Ready { tag, bins }) => (tag, bins),
        Ok(Fetched::Done(outcome)) => {
            let _ = fs::remove_dir_all(&incoming);
            return Ok(outcome);
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&incoming);
            return Err(e);
        }
    };
    let prev = current_tag(&cfg.root);

    let rel = releases.join(&tag);
    if rel.exists() {
        // Not current (checked above): an earlier failed or rolled-back copy. Replace it with the fresh verified one.
        fs::remove_dir_all(&rel).map_err(Error::io("remove", &rel))?;
    }
    fs::rename(&incoming, &rel).map_err(Error::io("rename into", &rel))?;
    fs::set_permissions(&rel, fs::Permissions::from_mode(0o750))
        .map_err(Error::io("chmod", &rel))?;
    if let Some(group) = &cfg.group {
        chown_tree(&rel, group)?;
    }
    eprintln!("ut-deploy: verified {tag} ({})", manifest_bins.join(" "));

    if !req.restart {
        switch(&cfg.root, &tag)?;
        note(cfg, &tag, "staged", prev.as_deref(), "")?;
        return Ok(Outcome::Staged(tag));
    }

    svc.stop(&cfg.hub_unit)?;
    // The hub is down from here on: if preparing the switch fails, bring the live release back before reporting.
    let snapshot = match snapshot_db(cfg, &tag).and_then(|s| switch(&cfg.root, &tag).map(|()| s)) {
        Ok(s) => s,
        Err(e) => {
            if let Some(p) = &prev {
                let _ = switch(&cfg.root, p);
            }
            let _ = wait_up(cfg, svc);
            return Err(e);
        }
    };
    if wait_up(cfg, svc) {
        note(cfg, &tag, "ok", prev.as_deref(), "")?;
        restart_others(cfg, svc);
        prune_releases(cfg, &tag, prev.as_deref());
        return Ok(Outcome::Live { tag, prev });
    }

    eprintln!(
        "ut-deploy: {tag}: no `{UP_MARKER}` within {:?}; rolling back",
        cfg.health_timeout
    );
    if let Err(e) = svc.stop(&cfg.hub_unit) {
        eprintln!("ut-deploy: {e}");
    }
    // From here on, keep going on errors: getting the old release running matters more than a clean report. An old
    // hub that finds a schema it doesn't know refuses to start, which shows up as `also unhealthy`.
    if let Some(snap) = &snapshot
        && let Err(e) = restore_db(cfg, snap)
    {
        eprintln!("ut-deploy: restoring ut.db: {e}");
    }
    let Some(to) = prev.filter(|p| releases.join(p).is_dir()) else {
        note(cfg, &tag, "FAILED", None, " nothing to roll back to")?;
        return Ok(Outcome::FailedNoPrev(tag));
    };
    let marker = releases.join(&to).join(ROLLBACK_FROM);
    if let Err(e) = fs::write(&marker, format!("{tag}\n")) {
        eprintln!("ut-deploy: writing {}: {e}", marker.display());
    }
    switch(&cfg.root, &to)?;
    if wait_up(cfg, svc) {
        note(
            cfg,
            &tag,
            "FAILED",
            Some(&to),
            &format!(" rolled back to {to}"),
        )?;
        restart_others(cfg, svc);
        Ok(Outcome::RolledBack { failed: tag, to })
    } else {
        note(
            cfg,
            &tag,
            "FAILED",
            Some(&to),
            &format!(" rollback to {to} also unhealthy"),
        )?;
        Ok(Outcome::RollbackUnhealthy { failed: tag, to })
    }
}

enum Fetched {
    Ready { tag: String, bins: Vec<String> },
    Done(Outcome),
}

/// Everything lands in `incoming` and is checked before anything outside it changes.
fn fetch_release(
    cfg: &Config,
    key: &VerifyingKey,
    src: &dyn Source,
    req: Request<'_>,
    incoming: &Path,
) -> Result<Fetched> {
    let get = |release: Release<'_>, name: &str| -> Result<PathBuf> {
        let dest = incoming.join(name);
        src.fetch(release, name, &dest)?;
        Ok(dest)
    };
    let sums = get(req.release, release::SUMS)?;
    let sig = get(req.release, release::SIG)?;
    let manifest = Manifest::verify(
        &fs::read(&sums).map_err(Error::io("read", &sums))?,
        &fs::read(&sig).map_err(Error::io("read", &sig))?,
        key,
    )?;
    let version = get(req.release, release::VERSION)?;
    manifest.check_file(release::VERSION, &version)?;
    let tag = release::parse_version(
        &fs::read_to_string(&version).map_err(Error::io("read", &version))?,
    )?;
    if let Release::Tag(want) = req.release
        && want != tag
    {
        return Err(Error::TagMismatch {
            wanted: want.to_owned(),
            got: tag,
        });
    }

    if current_tag(&cfg.root).as_deref() == Some(tag.as_str()) {
        if !req.if_new {
            eprintln!("ut-deploy: {tag} is already live");
        }
        return Ok(Fetched::Done(Outcome::AlreadyLive(tag)));
    }
    if req.if_new && failed_before(cfg, &tag) {
        return Ok(Fetched::Done(Outcome::SkippedFailed(tag)));
    }

    let bins = manifest.binaries(&cfg.arch);
    if !bins.iter().any(|(b, _)| b == "ut-hub") {
        return Err(Error::Manifest(format!("no ut-hub for {}", cfg.arch)));
    }
    let pinned = Release::Tag(&tag);
    for (bin, asset) in &bins {
        let dest = incoming.join(bin);
        src.fetch(pinned, asset, &dest)?;
        manifest.check_file(asset, &dest)?;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o750))
            .map_err(Error::io("chmod", &dest))?;
    }
    for meta in [release::SUMS, release::SIG, release::VERSION] {
        let p = incoming.join(meta);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o640))
            .map_err(Error::io("chmod", &p))?;
    }
    Ok(Fetched::Ready {
        tag,
        bins: bins.into_iter().map(|(b, _)| b).collect(),
    })
}

/// Health gate: start the hub, then `hub up` from this very run within `health_timeout`.
fn wait_up(cfg: &Config, svc: &mut dyn Service) -> bool {
    let run = match svc.start(&cfg.hub_unit) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("ut-deploy: {e}");
            return false;
        }
    };
    let deadline = Instant::now() + cfg.health_timeout;
    loop {
        match svc.health(&cfg.hub_unit, &run, UP_MARKER) {
            Ok(Health::Up) => return true,
            Ok(Health::Dead) => return false,
            Ok(Health::Starting) => {}
            Err(e) => eprintln!("ut-deploy: {e}"),
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(cfg.poll);
    }
}

fn restart_others(cfg: &Config, svc: &mut dyn Service) {
    for unit in &cfg.also_restart {
        // They have their own Restart=always; a failure here is reported, not a reason to roll the hub back.
        if let Err(e) = svc.try_restart(unit) {
            eprintln!("ut-deploy: {e}");
        }
    }
}

/// `current` → `releases/<tag>` by rename over the old link: there is no moment without a `current`.
pub fn switch(root: &Path, tag: &str) -> Result<()> {
    let tmp = root.join(".current-new");
    let _ = fs::remove_file(&tmp);
    symlink(Path::new("releases").join(tag), &tmp).map_err(Error::io("symlink", &tmp))?;
    let cur = root.join("current");
    fs::rename(&tmp, &cur).map_err(Error::io("rename onto", &cur))
}

pub fn current_tag(root: &Path) -> Option<String> {
    let target = fs::read_link(root.join("current")).ok()?;
    let tag = target.strip_prefix("releases").ok()?.to_str()?.to_owned();
    release::check_tag(&tag).ok()?;
    Some(tag)
}

pub fn status(root: &Path) -> String {
    let live = current_tag(root).unwrap_or_else(|| "-".to_owned());
    let mut out = format!("live: {live}\n");
    if let Ok(s) = fs::read_to_string(root.join("releases").join(&live).join(ROLLBACK_FROM)) {
        out.push_str(&format!("rolled back from: {}\n", s.trim()));
    }
    if let Ok(log) = fs::read_to_string(root.join("deploys.log")) {
        let lines: Vec<&str> = log.lines().collect();
        for l in &lines[lines.len().saturating_sub(5)..] {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

fn lock(root: &Path) -> Result<File> {
    let path = root.join(".lock");
    let f = File::create(&path).map_err(Error::io("create", &path))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(fs::TryLockError::WouldBlock) => Err(Error::Locked),
        Err(fs::TryLockError::Error(e)) => Err(Error::io("lock", &path)(e)),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn note(cfg: &Config, tag: &str, what: &str, prev: Option<&str>, rest: &str) -> Result<()> {
    let path = cfg.root.join("deploys.log");
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(Error::io("open", &path))?;
    let line = format!(
        "{} {tag} {what} prev={}{rest}\n",
        now_secs(),
        prev.unwrap_or("-")
    );
    f.write_all(line.as_bytes())
        .map_err(Error::io("append", &path))
}

fn failed_before(cfg: &Config, tag: &str) -> bool {
    fs::read_to_string(cfg.root.join("deploys.log"))
        .map(|log| {
            log.lines().any(|l| {
                let mut f = l.split(' ').skip(1);
                f.next() == Some(tag) && f.next() == Some("FAILED")
            })
        })
        .unwrap_or(false)
}

/// The hub is stopped, so copying the files is a consistent snapshot (no reader of `ut.db`'s format needed here).
/// A new hub may migrate the schema; rolling back the binary without the data would leave the old one facing it.
fn snapshot_db(cfg: &Config, tag: &str) -> Result<Option<PathBuf>> {
    if !cfg.data.join(DB_FILES[0]).is_file() {
        return Ok(None);
    }
    let base = cfg.data.join("backups").join("deploy");
    fs::create_dir_all(&base).map_err(Error::io("create", &base))?;
    let dir = base.join(format!("{}-{tag}", now_secs()));
    mkdir_mode(&dir, 0o700)?;
    for name in DB_FILES {
        let from = cfg.data.join(name);
        if from.is_file() {
            copy_keep_owner(&from, &dir.join(name))?;
        }
    }
    prune_dirs(&base, cfg.keep_snapshots, &[&dir]);
    Ok(Some(dir))
}

fn restore_db(cfg: &Config, snap: &Path) -> Result<()> {
    for name in DB_FILES {
        let (from, to) = (snap.join(name), cfg.data.join(name));
        if from.is_file() {
            let tmp = cfg.data.join(format!(".{name}.restore"));
            copy_keep_owner(&from, &tmp)?;
            fs::rename(&tmp, &to).map_err(Error::io("rename onto", &to))?;
        } else if to.exists() {
            // A -wal the failed run left behind would be replayed onto the restored db.
            fs::remove_file(&to).map_err(Error::io("remove", &to))?;
        }
    }
    eprintln!("ut-deploy: restored ut.db from {}", snap.display());
    Ok(())
}

/// `fs::copy` keeps the mode; the owner (the hub's account, not root) is put back by hand.
fn copy_keep_owner(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to).map_err(Error::io("copy to", to))?;
    let (src, dst) = (
        fs::metadata(from).map_err(Error::io("stat", from))?,
        fs::metadata(to).map_err(Error::io("stat", to))?,
    );
    if (src.uid(), src.gid()) != (dst.uid(), dst.gid()) {
        std::os::unix::fs::chown(to, Some(src.uid()), Some(src.gid()))
            .map_err(Error::io("chown", to))?;
    }
    Ok(())
}

fn prune_releases(cfg: &Config, live: &str, prev: Option<&str>) {
    let rel = cfg.releases();
    let keep: Vec<PathBuf> = [Some(live), prev]
        .into_iter()
        .flatten()
        .map(|t| rel.join(t))
        .collect();
    let keep: Vec<&Path> = keep.iter().map(PathBuf::as_path).collect();
    prune_dirs(&rel, cfg.keep_releases + keep.len(), &keep);
}

/// Keep the `keep` newest subdirectories (by mtime) plus `always`; hidden entries are left alone.
fn prune_dirs(base: &Path, keep: usize, always: &[&Path]) {
    let Ok(rd) = fs::read_dir(base) else { return };
    let mut dirs: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_dir()
                .then(|| (m.modified().unwrap_or(UNIX_EPOCH), e.path()))
        })
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.0));
    for (_, p) in dirs.into_iter().skip(keep) {
        if !always.contains(&p.as_path())
            && let Err(e) = fs::remove_dir_all(&p)
        {
            eprintln!("ut-deploy: pruning {}: {e}", p.display());
        }
    }
}

fn mkdir_mode(path: &Path, mode: u32) -> Result<()> {
    fs::create_dir(path).map_err(Error::io("create", path))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(Error::io("chmod", path))
}

/// `root:<group>` on the release, so the `ut` services can run it but never rewrite their own code.
fn chown_tree(dir: &Path, group: &str) -> Result<()> {
    let gid = group_id(group)?;
    std::os::unix::fs::chown(dir, Some(0), Some(gid)).map_err(Error::io("chown", dir))?;
    for e in fs::read_dir(dir).map_err(Error::io("read", dir))?.flatten() {
        let p = e.path();
        std::os::unix::fs::chown(&p, Some(0), Some(gid)).map_err(Error::io("chown", &p))?;
    }
    Ok(())
}

/// `/etc/group` lookup; std has no getgrnam and libc would mean `unsafe`.
fn group_id(group: &str) -> Result<u32> {
    let text =
        fs::read_to_string("/etc/group").map_err(Error::io("read", Path::new("/etc/group")))?;
    text.lines()
        .find_map(|l| {
            let mut f = l.split(':');
            (f.next() == Some(group))
                .then(|| f.nth(1).and_then(|g| g.parse().ok()))
                .flatten()
        })
        .ok_or_else(|| {
            Error::Config(format!(
                "group {group} not in /etc/group (install.sh creates it)"
            ))
        })
}
