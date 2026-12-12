//! Server layout (`deploy/v030/README.md`, 12 §9.2):
//!
//! ```text
//! <root>/releases/<tag>/{ut-hub,ut,ut-relay,…,VERSION,SHA256SUMS,SHA256SUMS.sig[,ROLLBACK_FROM]}   root, 0755
//! <root>/current -> releases/<tag>          what the units run
//! <root>/deploys.log                        `<unix secs> <tag> <ok|FAILED|FAILED-PREP|staged> prev=<tag|->[ …]`
//! <state>/high-water                        highest tag that ever went live here                 root only, 0700
//! <state>/pending                           a deploy between "hub stopped" and its outcome (with its snapshot)
//! <state>/backups/<unix secs>-<tag>/        `ut.db` snapshots taken before each switch, newest 3
//! <data>/ut.db                              the hub's database (UT_HOME), owned by the hub's account
//! ```
//!
//! `<data>` is writable by the hub's account, so root never follows anything there: files are opened with
//! `O_NOFOLLOW`, created with `O_EXCL`, replaced by `rename`, and nothing under `<data>` is ever pruned.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ed25519_dalek::VerifyingKey;

use crate::release::{self, Manifest, TAG_PREFIX, version_of};
use crate::service::{Health, Service};
use crate::source::{Release, Source};
use crate::{Error, Result};

/// How `ut-hub`'s ready line starts (crates/ut-hub/src/bin/ut_hub.rs). The contract, so not configurable.
pub const UP_MARKER: &str = "hub up (";
pub const ROLLBACK_FROM: &str = "ROLLBACK_FROM";
const DB_FILES: [&str; 3] = ["ut.db", "ut.db-wal", "ut.db-shm"];
const LOG: &str = "deploys.log";
const HIGH_WATER: &str = "high-water";
const PENDING: &str = "pending";
/// Recorded when a release failed before `current` moved (download, disk, snapshot): retried with backoff.
const PREP_FAILED: &str = "FAILED-PREP";
/// The timer only ever runs a release whose own deployer is in it.
const REQUIRED_BINS: [&str; 3] = ["ut-hub", "ut-node", "ut-deploy"];
const MAX_BACKOFF: Duration = Duration::from_secs(6 * 3600);

#[derive(Debug, Clone)]
pub struct Config {
    /// Code: `/srv/data/ut-app` (releases, `current`).
    pub root: PathBuf,
    /// The hub's `UT_HOME`: `/srv/ut`.
    pub data: PathBuf,
    /// Root-only bookkeeping: `<root>/state`.
    pub state: PathBuf,
    /// `std::env::consts::ARCH`: `x86_64`, `aarch64`.
    pub arch: String,
    pub hub_unit: String,
    /// Restarted (only if running and ours) after the hub is up, so they pick up the same release.
    pub also_restart: Vec<String>,
    /// Production: releases are chowned to root, and `root` / `state` must be root-owned and writable by root
    /// only. Off in tests, which don't run as root.
    pub as_root: bool,
    /// G1: 15 s for `hub up` to appear.
    pub health_timeout: Duration,
    /// After `hub up`, the same run must stay up this long (5 s).
    pub settle: Duration,
    pub poll: Duration,
    /// Old releases kept besides `current` and the one before it.
    pub keep_releases: usize,
    pub keep_snapshots: usize,
    /// Free space to leave beyond what the snapshot needs.
    pub min_free: u64,
    /// Wait after the first failed preparation of a tag; doubles per failure, at most 6 h.
    pub prep_backoff: Duration,
}

impl Config {
    pub fn new(root: impl Into<PathBuf>, data: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            state: root.join("state"),
            root,
            data: data.into(),
            arch: std::env::consts::ARCH.to_owned(),
            hub_unit: "ut-hub.service".to_owned(),
            also_restart: vec!["ut-relay.service".to_owned()],
            as_root: true,
            health_timeout: Duration::from_secs(15),
            settle: Duration::from_secs(5),
            poll: Duration::from_millis(250),
            keep_releases: 3,
            keep_snapshots: 3,
            min_free: 64 << 20,
            prep_backoff: Duration::from_secs(600),
        }
    }

    fn releases(&self) -> PathBuf {
        self.root.join("releases")
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub release: Release<'a>,
    /// Timer mode: quiet no-op when the release is live, not newer than the high-water mark, already failed, or
    /// backing off.
    pub if_new: bool,
    /// `false`: verify, unpack and switch `current`, but leave the services alone.
    pub restart: bool,
    /// With [`Release::Tag`] only: go below the high-water mark on purpose.
    pub allow_downgrade: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Live {
        tag: String,
        prev: Option<String>,
    },
    AlreadyLive(String),
    SkippedFailed(String),
    /// Timer: not above the highest release that ever went live here (a deleted release, an explicit downgrade).
    SkippedNotNewer {
        tag: String,
        high: String,
    },
    /// Timer: preparing this tag failed recently.
    SkippedBackoff(String),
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
    /// `current` could not be moved back; the hub is left stopped (starting it would run the failed release).
    SwitchBackFailed {
        failed: String,
        to: String,
    },
    /// Nothing to roll back to; `current` is withdrawn (so a retry is a fresh install, not "already live") and the
    /// hub stopped.
    FailedNoPrev(String),
    /// By hand: the live release was not running (or its last start failed), so it went through the health gate
    /// again and came up.
    Restarted(String),
    /// By hand: same, but it did not come up; the hub is left stopped.
    StillDown(String),
}

impl Outcome {
    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            Self::RolledBack { .. }
                | Self::RollbackUnhealthy { .. }
                | Self::SwitchBackFailed { .. }
                | Self::FailedNoPrev(_)
                | Self::StillDown(_)
        )
    }
}

pub fn deploy(
    cfg: &Config,
    keys: &[VerifyingKey],
    src: &dyn Source,
    svc: &mut dyn Service,
    req: Request<'_>,
) -> Result<Outcome> {
    if req.allow_downgrade && !matches!(req.release, Release::Tag(_)) {
        return Err(Error::Config(
            "--allow-downgrade needs --version <tag>".into(),
        ));
    }
    prepare_dirs(cfg)?;
    let _lock = lock(&cfg.root)?;
    if req.restart {
        recover(cfg, svc);
    }
    // The timer brings a stopped live release back before it asks the network anything: GitHub being down must not
    // keep the hub down.
    if req.restart
        && req.if_new
        && let Some(live) = current_tag(&cfg.root)
    {
        ensure_running(cfg, svc, &live);
    }

    let incoming = cfg.releases().join(".incoming");
    remove_tree(&incoming)?;
    mkdir_mode(&incoming, 0o700)?;
    let (tag, manifest, pinned) = match check_release(cfg, keys, src, req, &incoming) {
        Ok(Checked::New {
            tag,
            manifest,
            pinned,
        }) => (tag, manifest, pinned),
        Ok(Checked::Done(outcome)) => {
            let _ = fs::remove_dir_all(&incoming);
            if let Outcome::AlreadyLive(tag) = &outcome {
                // Only a release that was seen up is a high-water mark; `current` alone may be one that never was.
                if last_switch(cfg, tag) == Some(Switch::Ok) {
                    set_high_water(cfg, tag);
                }
                if req.restart && !req.if_new {
                    return restart_live_if_down(cfg, svc, tag);
                }
            }
            return Ok(outcome);
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&incoming);
            return Err(e);
        }
    };
    let prev = current_tag(&cfg.root);
    let live = go_live(
        cfg,
        src,
        svc,
        req,
        &manifest,
        pinned.as_deref(),
        &tag,
        prev.as_deref(),
        &incoming,
    );
    live.inspect_err(|e| {
        // Failed before `current` moved: recorded so the timer backs off instead of retrying every 5 minutes.
        let _ = fs::remove_dir_all(&incoming);
        note(
            cfg,
            &tag,
            PREP_FAILED,
            prev.as_deref(),
            &format!(" {}", one_line(e)),
        );
    })
}

enum Checked {
    New {
        tag: String,
        manifest: Manifest,
        pinned: Option<String>,
    },
    Done(Outcome),
}

/// Manifest, signature and `VERSION` land in `incoming` and are checked before anything outside it changes.
///
/// Automatic mode walks the published releases from the highest down: one that fails verification (bad signature,
/// a tag that isn't what its signed `VERSION` says, a broken download) is recorded with backoff and the next one is
/// tried, so one bad release can't block every later upgrade. It stops at the live release or the high-water mark.
fn check_release(
    cfg: &Config,
    keys: &[VerifyingKey],
    src: &dyn Source,
    req: Request<'_>,
    incoming: &Path,
) -> Result<Checked> {
    let (cands, listed): (Vec<Option<String>>, bool) = match req.release {
        Release::Tag(t) => {
            release::check_tag(t)?;
            (vec![Some(t.to_owned())], false)
        }
        Release::Newest => match src.tags()? {
            None => (vec![None], false),
            Some(tags) => {
                let c = release::candidates(tags.iter().map(String::as_str));
                if c.is_empty() {
                    return Err(Error::Fetch(format!(
                        "no {TAG_PREFIX}<major>.<minor>.<patch> release is published"
                    )));
                }
                (c.into_iter().map(Some).collect(), true)
            }
        },
    };
    let mut skipped: Option<Outcome> = None;
    let mut failed: Option<Error> = None;
    for pinned in cands {
        // A listed or asked-for tag is judged by name before anything is downloaded; the signed VERSION must match.
        if let Some(t) = &pinned {
            match judge(cfg, req, t)? {
                Judged::Install => {}
                Judged::Skip(o) if listed => {
                    skipped.get_or_insert(o);
                    continue;
                }
                Judged::Skip(o) | Judged::Stop(o) => {
                    return match failed {
                        Some(e) => Err(e),
                        None => Ok(Checked::Done(skipped.unwrap_or(o))),
                    };
                }
            }
        }
        let checked = fetch_checked(keys, src, pinned.as_deref(), incoming);
        match checked {
            Ok((tag, manifest)) => {
                if pinned.is_none()
                    && let Judged::Skip(o) | Judged::Stop(o) = judge(cfg, req, &tag)?
                {
                    return Ok(Checked::Done(o));
                }
                return Ok(Checked::New {
                    tag,
                    manifest,
                    pinned,
                });
            }
            Err(e) => {
                let Some(t) = pinned.as_deref().filter(|_| listed) else {
                    if let Some(t) = pinned.as_deref() {
                        note(
                            cfg,
                            t,
                            PREP_FAILED,
                            current_tag(&cfg.root).as_deref(),
                            &format!(" {}", one_line(&e)),
                        );
                    }
                    return Err(e);
                };
                eprintln!("ut-deploy: {t}: {e}; trying the next release");
                note(
                    cfg,
                    t,
                    PREP_FAILED,
                    current_tag(&cfg.root).as_deref(),
                    &format!(" {}", one_line(&e)),
                );
                remove_tree(incoming)?;
                mkdir_mode(incoming, 0o700)?;
                failed.get_or_insert(e);
            }
        }
    }
    match (failed, skipped) {
        (Some(e), _) => Err(e),
        (None, Some(o)) => Ok(Checked::Done(o)),
        (None, None) => Err(Error::Fetch("no release to install".into())),
    }
}

enum Judged {
    Install,
    /// Not this one, but a lower one may do (failed after the switch, or backing off).
    Skip(Outcome),
    /// Not this one, and nothing lower either (it is live, or not above the high-water mark).
    Stop(Outcome),
}

fn judge(cfg: &Config, req: Request<'_>, tag: &str) -> Result<Judged> {
    if current_tag(&cfg.root).as_deref() == Some(tag) {
        if !req.if_new {
            eprintln!("ut-deploy: {tag} is already live");
        }
        return Ok(Judged::Stop(Outcome::AlreadyLive(tag.to_owned())));
    }
    if let Some(high) = high_mark(cfg)
        && let (Some(t), Some(h)) = (version_of(tag), version_of(&high))
    {
        if req.if_new && t <= h {
            if t < h {
                eprintln!(
                    "ut-deploy: newest published {tag} is below {high}, which went live here; not installing"
                );
            }
            return Ok(Judged::Stop(Outcome::SkippedNotNewer {
                tag: tag.to_owned(),
                high,
            }));
        }
        if !req.if_new && t < h && !req.allow_downgrade {
            return Err(Error::Downgrade {
                tag: tag.to_owned(),
                high,
            });
        }
    }
    if req.if_new
        && let Some(skip) = skip_reason(cfg, tag)
    {
        return Ok(Judged::Skip(skip));
    }
    Ok(Judged::Install)
}

/// `SHA256SUMS` + `.sig` verified under the baked keys, then `VERSION` against them; the tag it names must be `pinned`.
fn fetch_checked(
    keys: &[VerifyingKey],
    src: &dyn Source,
    pinned: Option<&str>,
    incoming: &Path,
) -> Result<(String, Manifest)> {
    let get = |name: &str| -> Result<PathBuf> {
        let dest = incoming.join(name);
        src.fetch(pinned, name, &dest)?;
        Ok(dest)
    };
    let sums = get(release::SUMS)?;
    let sig = get(release::SIG)?;
    let manifest = Manifest::verify(
        &fs::read(&sums).map_err(Error::io("read", &sums))?,
        &fs::read(&sig).map_err(Error::io("read", &sig))?,
        keys,
    )?;
    let version = get(release::VERSION)?;
    manifest.check_file(release::VERSION, &version)?;
    let tag = release::parse_version(
        &fs::read_to_string(&version).map_err(Error::io("read", &version))?,
    )?;
    // Also for a tag the release list chose: an old signed release served under a newer name is refused.
    if let Some(want) = pinned
        && want != tag
    {
        return Err(Error::TagMismatch {
            wanted: want.to_owned(),
            got: tag,
        });
    }
    Ok((tag, manifest))
}

#[allow(clippy::too_many_arguments)]
fn go_live(
    cfg: &Config,
    src: &dyn Source,
    svc: &mut dyn Service,
    req: Request<'_>,
    manifest: &Manifest,
    pinned: Option<&str>,
    tag: &str,
    prev: Option<&str>,
    incoming: &Path,
) -> Result<Outcome> {
    stage(cfg, src, manifest, pinned, tag, incoming)?;
    if !req.restart {
        switch(&cfg.root, tag)?;
        note(cfg, tag, "staged", prev, "");
        return Ok(Outcome::Staged(tag.to_owned()));
    }
    check_ours(cfg, svc, &cfg.hub_unit)?;
    check_space(cfg)?;
    // What the snapshot will open, checked without following anything before the hub goes down: a link or a foreign
    // file there is refused with the hub still running.
    check_data(cfg)?;

    // Written before the hub goes down: a deployer killed from here on is finished by the next run (`recover`).
    let mut pending = Pending {
        tag: tag.to_owned(),
        prev: prev.map(str::to_owned),
        snapshot: None,
    };
    pending.write(cfg)?;
    if let Err(e) = svc.stop(&cfg.hub_unit) {
        clear_pending(cfg);
        return Err(e);
    }
    // The hub is down from here on: if preparing the switch fails, bring the live release back before reporting. The
    // snapshot is in `pending` before `current` moves, so a run killed right after the switch can still restore it.
    let prepared = snapshot_db(cfg, tag).and_then(|snap| {
        pending.snapshot = snap.clone();
        pending.write(cfg)?;
        switch(&cfg.root, tag)?;
        Ok(snap)
    });
    let snapshot = match prepared {
        Ok(s) => s,
        Err(e) => {
            if let Some(p) = prev
                && let Err(e2) = switch(&cfg.root, p)
            {
                eprintln!("ut-deploy: {e2}");
            }
            if !wait_up(cfg, svc) {
                eprintln!("ut-deploy: the live release did not come back up either");
            }
            clear_pending(cfg);
            return Err(e);
        }
    };
    let out = if wait_up(cfg, svc) {
        note(cfg, tag, "ok", prev, "");
        set_high_water(cfg, tag);
        restart_others(cfg, svc);
        prune_releases(cfg, tag, prev);
        Outcome::Live {
            tag: tag.to_owned(),
            prev: prev.map(str::to_owned),
        }
    } else {
        roll_back(cfg, svc, tag, prev, snapshot.as_deref())
    };
    clear_pending(cfg);
    Ok(out)
}

/// This arch's binaries into `incoming`, each checked against the signed sums, then `releases/<tag>`.
fn stage(
    cfg: &Config,
    src: &dyn Source,
    manifest: &Manifest,
    pinned: Option<&str>,
    tag: &str,
    incoming: &Path,
) -> Result<()> {
    let bins = manifest.binaries(&cfg.arch);
    for need in REQUIRED_BINS {
        if !bins.iter().any(|(b, _)| b == need) {
            return Err(Error::Manifest(format!("no {need} for {}", cfg.arch)));
        }
    }
    for (bin, asset) in &bins {
        let dest = incoming.join(bin);
        src.fetch(pinned, asset, &dest)?;
        manifest.check_file(asset, &dest)?;
        set_mode(&dest, 0o755)?;
    }
    for meta in [release::SUMS, release::SIG, release::VERSION] {
        set_mode(&incoming.join(meta), 0o644)?;
    }
    // Public code, so world-readable: ut-relay runs from it under its own account. Root-owned, so no service
    // account can rewrite it.
    let rel = cfg.releases().join(tag);
    remove_tree(&rel)?; // not current (checked): an earlier failed or rolled-back copy
    fs::rename(incoming, &rel).map_err(Error::io("rename into", &rel))?;
    set_mode(&rel, 0o755)?;
    let owned = if cfg.as_root {
        chown_tree_root(&rel)
    } else {
        Ok(())
    };
    // The deployer in this release is what the timer runs from now on: it must run on this host (arch, libc).
    if let Err(e) = owned.and_then(|()| probe_deployer(cfg, &rel)) {
        let _ = fs::remove_dir_all(&rel);
        return Err(e);
    }
    let names: Vec<&str> = bins.iter().map(|(b, _)| b.as_str()).collect();
    eprintln!("ut-deploy: verified {tag} ({})", names.join(" "));
    Ok(())
}

fn probe_deployer(cfg: &Config, rel: &Path) -> Result<()> {
    let bin = rel.join("ut-deploy");
    let out = crate::exec::output(
        Command::new(&bin)
            .arg("--status")
            .env("UT_DEPLOY_ROOT", &cfg.root)
            .env("UT_DEPLOY_DATA", &cfg.data)
            .env("UT_DEPLOY_STATE", &cfg.state)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped()),
    )
    .map_err(|e| Error::Service(format!("the new ut-deploy does not run here: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::Service(format!(
            "the new ut-deploy --status failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Health gate: start the hub; `hub up` from this very run within `health_timeout`, then still that run after
/// `settle`.
fn wait_up(cfg: &Config, svc: &mut dyn Service) -> bool {
    let run = match svc.start(&cfg.hub_unit) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("ut-deploy: {e}");
            return false;
        }
    };
    let deadline = Instant::now() + cfg.health_timeout;
    let hard = deadline + cfg.settle;
    let mut up_since: Option<Instant> = None;
    loop {
        match svc.health(&cfg.hub_unit, &run, UP_MARKER) {
            Ok(Health::Dead) => return false,
            Ok(Health::Up) => {
                if up_since.get_or_insert_with(Instant::now).elapsed() >= cfg.settle {
                    // A release that came up may have written to ut.db: restoring the snapshot after this would lose
                    // that, so an interrupted run must not do it.
                    forget_snapshot(cfg);
                    return true;
                }
            }
            Ok(Health::Starting) => {}
            Err(e) => eprintln!("ut-deploy: {e}"),
        }
        let now = Instant::now();
        if (up_since.is_none() && now >= deadline) || now >= hard {
            return false;
        }
        sleep(cfg.poll);
    }
}

fn roll_back(
    cfg: &Config,
    svc: &mut dyn Service,
    tag: &str,
    prev: Option<&str>,
    snapshot: Option<&Path>,
) -> Outcome {
    eprintln!(
        "ut-deploy: {tag}: no `{UP_MARKER}` that stayed up (window {:?}, settle {:?}); rolling back",
        cfg.health_timeout, cfg.settle
    );
    if let Err(e) = svc.stop(&cfg.hub_unit) {
        eprintln!("ut-deploy: {e}");
    }
    // From here on, keep going on errors: getting the old release running matters more than a clean report. An old
    // hub that finds a schema it doesn't know refuses to start, which shows up as `also unhealthy`.
    let mut extra = String::new();
    if let Some(snap) = snapshot
        && let Err(e) = restore_db(cfg, snap)
    {
        eprintln!("ut-deploy: restoring ut.db: {e}");
        extra = format!(" (ut.db restore failed: {})", one_line(&e));
    }
    let Some(to) = prev.filter(|p| cfg.releases().join(p).is_dir()) else {
        // Withdrawn, so a retry after the cause is fixed installs again instead of finding the failed release "live".
        if let Err(e) = withdraw_current(&cfg.root) {
            eprintln!("ut-deploy: {e}");
        }
        note(
            cfg,
            tag,
            "FAILED",
            None,
            &format!(" nothing to roll back to{extra}"),
        );
        return Outcome::FailedNoPrev(tag.to_owned());
    };
    let marker = cfg.releases().join(to).join(ROLLBACK_FROM);
    if let Err(e) = fs::write(&marker, format!("{tag}\n")) {
        eprintln!("ut-deploy: writing {}: {e}", marker.display());
    }
    if let Err(e) = switch(&cfg.root, to) {
        eprintln!(
            "ut-deploy: {e}; {} left stopped, `current` is still {tag}",
            cfg.hub_unit
        );
        note(
            cfg,
            tag,
            "FAILED",
            Some(to),
            &format!(" switching back to {to} failed: {}{extra}", one_line(&e)),
        );
        return Outcome::SwitchBackFailed {
            failed: tag.to_owned(),
            to: to.to_owned(),
        };
    }
    if wait_up(cfg, svc) {
        note(
            cfg,
            tag,
            "FAILED",
            Some(to),
            &format!(" rolled back to {to}{extra}"),
        );
        restart_others(cfg, svc);
        Outcome::RolledBack {
            failed: tag.to_owned(),
            to: to.to_owned(),
        }
    } else {
        note(
            cfg,
            tag,
            "FAILED",
            Some(to),
            &format!(" rollback to {to} also unhealthy{extra}"),
        );
        Outcome::RollbackUnhealthy {
            failed: tag.to_owned(),
            to: to.to_owned(),
        }
    }
}

/// A previous run stopped the hub and never reported (killed, power loss): finish its job before anything else.
fn recover(cfg: &Config, svc: &mut dyn Service) {
    let Some(p) = Pending::read(cfg) else { return };
    eprintln!(
        "ut-deploy: the deploy of {} was interrupted; checking the hub",
        p.tag
    );
    if let Err(e) = check_ours(cfg, svc, &cfg.hub_unit) {
        eprintln!("ut-deploy: {e}");
        return;
    }
    if let Err(e) = svc.stop(&cfg.hub_unit) {
        eprintln!("ut-deploy: {e}");
    }
    let prev = p.prev.as_deref();
    let live = current_tag(&cfg.root);
    if live.as_deref() == Some(p.tag.as_str()) {
        // Switched, outcome unknown. The snapshot is still in `pending` only if no release was seen up since it was
        // taken, so restoring it loses nothing.
        if wait_up(cfg, svc) {
            note(cfg, &p.tag, "ok", prev, " (after an interrupted deploy)");
            set_high_water(cfg, &p.tag);
        } else {
            roll_back(cfg, svc, &p.tag, prev, p.snapshot.as_deref());
        }
    } else {
        // Not switched, or already switched back (a rollback restores before it switches back): either way ut.db is
        // what the live release should open, so nothing is restored, only started.
        let rolled = live.as_deref().is_some_and(|l| {
            fs::read_to_string(cfg.releases().join(l).join(ROLLBACK_FROM))
                .is_ok_and(|f| f.trim() == p.tag)
        });
        let up = wait_up(cfg, svc);
        if !up {
            eprintln!("ut-deploy: the live release did not come back up");
        }
        if rolled {
            let to = live.as_deref().unwrap_or("-");
            let how = if up { "" } else { ", which is not up" };
            note(
                cfg,
                &p.tag,
                "FAILED",
                Some(to),
                &format!(" rolled back to {to}{how} (finished after an interruption)"),
            );
        } else {
            note(
                cfg,
                &p.tag,
                PREP_FAILED,
                prev,
                " interrupted before the switch",
            );
        }
    }
    clear_pending(cfg);
}

/// `AlreadyLive`: the hub should be running it. Stopped by an interrupted deploy, a crash loop systemd gave up on, or
/// by hand; start it unless that release is the one that failed.
fn ensure_running(cfg: &Config, svc: &mut dyn Service, tag: &str) {
    if let Err(e) = check_ours(cfg, svc, &cfg.hub_unit) {
        eprintln!("ut-deploy: {e}");
        return;
    }
    let state = match svc.active_state(&cfg.hub_unit) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ut-deploy: {e}");
            return;
        }
    };
    if !matches!(state.as_str(), "inactive" | "failed") {
        return;
    }
    if last_switch(cfg, tag) == Some(Switch::Failed) {
        eprintln!(
            "ut-deploy: {} is {state} and the live {tag} is marked FAILED; not starting it \
             (ut-deploy --version <good tag> --allow-downgrade)",
            cfg.hub_unit
        );
        return;
    }
    eprintln!(
        "ut-deploy: {} is {state} on the live {tag}; starting it",
        cfg.hub_unit
    );
    if !wait_up(cfg, svc) {
        eprintln!(
            "ut-deploy: {} did not come up; see journalctl -u {}",
            cfg.hub_unit, cfg.hub_unit
        );
    }
}

/// By hand, on the live release: if the hub is not running, or the last start of this release failed, put it through
/// the health gate again; a non-zero exit when it still doesn't come up (`install.sh` retrying a failed first release).
fn restart_live_if_down(cfg: &Config, svc: &mut dyn Service, tag: &str) -> Result<Outcome> {
    check_ours(cfg, svc, &cfg.hub_unit)?;
    let state = svc.active_state(&cfg.hub_unit)?;
    let failed = last_switch(cfg, tag) == Some(Switch::Failed);
    if !failed && !matches!(state.as_str(), "inactive" | "failed") {
        return Ok(Outcome::AlreadyLive(tag.to_owned()));
    }
    eprintln!(
        "ut-deploy: {} is {state} on the live {tag}{}; starting it through the health gate",
        cfg.hub_unit,
        if failed {
            " (its last start FAILED)"
        } else {
            ""
        }
    );
    svc.stop(&cfg.hub_unit)?;
    if wait_up(cfg, svc) {
        note(cfg, tag, "ok", None, " (started by hand)");
        set_high_water(cfg, tag);
        restart_others(cfg, svc);
        Ok(Outcome::Restarted(tag.to_owned()))
    } else {
        if let Err(e) = svc.stop(&cfg.hub_unit) {
            eprintln!("ut-deploy: {e}");
        }
        note(
            cfg,
            tag,
            "FAILED",
            None,
            " did not come up when started by hand",
        );
        Ok(Outcome::StillDown(tag.to_owned()))
    }
}

/// Never stop a unit this deployer didn't install: run before the cutover, the TS hub of the same name is live.
fn check_ours(cfg: &Config, svc: &mut dyn Service, unit: &str) -> Result<()> {
    let info = svc.unit_info(unit)?;
    if !info.loaded {
        return Err(Error::Service(format!(
            "{unit} is not installed (deploy/v030/install.sh)"
        )));
    }
    if info.managed || runs_from_current(cfg, &info.exec_start) {
        Ok(())
    } else {
        Err(Error::NotOurs {
            unit: unit.to_owned(),
            exec: info.exec_start,
        })
    }
}

fn runs_from_current(cfg: &Config, exec_start: &str) -> bool {
    let current = format!("{}/", cfg.root.join("current").display());
    exec_start.contains(&format!("path={current}"))
}

fn restart_others(cfg: &Config, svc: &mut dyn Service) {
    for unit in &cfg.also_restart {
        // They have their own Restart=always; a failure here is reported, not a reason to roll the hub back.
        match svc.unit_info(unit) {
            Ok(i) if !i.loaded => continue,
            Ok(i) if !i.managed && !runs_from_current(cfg, &i.exec_start) => {
                eprintln!("ut-deploy: {unit} is not a v0.30 unit; not restarting it");
                continue;
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("ut-deploy: {e}");
                continue;
            }
        }
        if let Err(e) = svc.try_restart(unit) {
            eprintln!("ut-deploy: {e}");
        }
    }
}

/// `current` → `releases/<tag>` by rename over the old link: there is no moment without a `current`.
pub fn switch(root: &Path, tag: &str) -> Result<()> {
    let tmp = root.join(".current-new");
    if fs::symlink_metadata(&tmp).is_ok_and(|m| !m.is_dir()) {
        fs::remove_file(&tmp).map_err(Error::io("remove", &tmp))?;
    }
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

/// Remove `current` (a link in a root-only directory) so nothing is live.
fn withdraw_current(root: &Path) -> Result<()> {
    let cur = root.join("current");
    match fs::symlink_metadata(&cur) {
        Ok(m) if m.file_type().is_symlink() => {
            fs::remove_file(&cur).map_err(Error::io("remove", &cur))
        }
        _ => Ok(()),
    }
}

pub fn status(cfg: &Config) -> String {
    let live = current_tag(&cfg.root).unwrap_or_else(|| "-".to_owned());
    let mut out = format!("live: {live}\n");
    if let Ok(s) = fs::read_to_string(cfg.releases().join(&live).join(ROLLBACK_FROM)) {
        out.push_str(&format!("rolled back from: {}\n", s.trim()));
    }
    if let Some(h) = high_water(cfg) {
        out.push_str(&format!("highest live: {h}\n"));
    }
    if let Some(p) = Pending::read(cfg) {
        out.push_str(&format!(
            "interrupted: {} (finished by the next run)\n",
            p.tag
        ));
    }
    if let Ok(log) = fs::read_to_string(cfg.root.join(LOG)) {
        let lines: Vec<&str> = log.lines().collect();
        for l in &lines[lines.len().saturating_sub(5)..] {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

fn prepare_dirs(cfg: &Config) -> Result<()> {
    for (dir, mode) in [
        (cfg.root.clone(), 0o755),
        (cfg.releases(), 0o755),
        (cfg.state.clone(), 0o700),
    ] {
        if fs::symlink_metadata(&dir).is_err() {
            fs::create_dir_all(&dir).map_err(Error::io("create", &dir))?;
            set_mode(&dir, mode)?;
        }
        if cfg.as_root {
            check_root_only(&dir, mode == 0o700)?;
        }
    }
    Ok(())
}

/// Root acts on what is in these directories, so nobody else may be able to put anything there.
fn check_root_only(dir: &Path, private: bool) -> Result<()> {
    let m = fs::symlink_metadata(dir).map_err(Error::io("stat", dir))?;
    if !m.is_dir() {
        return Err(Error::Unsafe(format!(
            "{} is not a directory (a link?)",
            dir.display()
        )));
    }
    let open = if private { 0o077 } else { 0o022 };
    if m.uid() != 0 || m.mode() & open != 0 {
        return Err(Error::Unsafe(format!(
            "{} must be root-owned and {} (is uid {}, mode {:o})",
            dir.display(),
            if private {
                "0700"
            } else {
                "writable by root only"
            },
            m.uid(),
            m.mode() & 0o7777
        )));
    }
    Ok(())
}

fn lock(root: &Path) -> Result<File> {
    let path = root.join(".lock");
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(Error::io("create", &path))?;
    // A short grace before giving up: a process forked elsewhere in this one (tests, or curl/systemctl children)
    // shares the descriptor of the previous holder until it execs.
    let mut tries = 0;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(fs::TryLockError::WouldBlock) if tries < 20 => {
                tries += 1;
                sleep(Duration::from_millis(50));
            }
            Err(fs::TryLockError::WouldBlock) => return Err(Error::Locked),
            Err(fs::TryLockError::Error(e)) => return Err(Error::io("lock", &path)(e)),
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn one_line(e: &Error) -> String {
    e.to_string().replace(['\n', '\r'], " ")
}

/// Best effort: a full disk must not turn a live release into a reported failure. What could not be written is
/// printed instead (the journal keeps it).
fn note(cfg: &Config, tag: &str, what: &str, prev: Option<&str>, rest: &str) {
    let path = cfg.root.join(LOG);
    let line = format!(
        "{} {tag} {what} prev={}{rest}\n",
        now_secs(),
        prev.unwrap_or("-")
    );
    let r = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o644)
        .open(&path)
        .and_then(|mut f| f.write_all(line.as_bytes()));
    if let Err(e) = r {
        eprintln!(
            "ut-deploy: could not record in {}: {e}: {}",
            path.display(),
            line.trim_end()
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Switch {
    Ok,
    Failed,
}

/// From `deploys.log`, for `tag`: the outcome recorded after its last switch (`ok` / `FAILED`), and the preparation
/// failures since then (count, time of the last one). Only the last switch counts: a release that failed once and
/// later came up is not "failed".
fn history(cfg: &Config, tag: &str) -> (Option<Switch>, u32, u64) {
    let Ok(log) = fs::read_to_string(cfg.root.join(LOG)) else {
        return (None, 0, 0);
    };
    let (mut sw, mut preps, mut last) = (None, 0u32, 0u64);
    for l in log.lines() {
        let mut f = l.split(' ');
        let (Some(secs), Some(t), Some(what)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        if t != tag {
            continue;
        }
        match what {
            "ok" => (sw, preps) = (Some(Switch::Ok), 0),
            "FAILED" => (sw, preps) = (Some(Switch::Failed), 0),
            PREP_FAILED => {
                preps += 1;
                last = secs.parse().unwrap_or(0);
            }
            _ => {}
        }
    }
    (sw, preps, last)
}

fn last_switch(cfg: &Config, tag: &str) -> Option<Switch> {
    history(cfg, tag).0
}

/// Timer mode: a tag whose last switch failed is not retried; one whose preparation failed waits, doubling.
fn skip_reason(cfg: &Config, tag: &str) -> Option<Outcome> {
    let (sw, preps, last) = history(cfg, tag);
    if sw == Some(Switch::Failed) {
        return Some(Outcome::SkippedFailed(tag.to_owned()));
    }
    if preps == 0 {
        return None;
    }
    let wait = cfg
        .prep_backoff
        .saturating_mul(1u32 << (preps - 1).min(16))
        .min(MAX_BACKOFF);
    (now_secs() < last.saturating_add(wait.as_secs()))
        .then(|| Outcome::SkippedBackoff(tag.to_owned()))
}

fn high_water(cfg: &Config) -> Option<String> {
    let t = fs::read_to_string(cfg.state.join(HIGH_WATER)).ok()?;
    let t = t.trim();
    version_of(t).map(|_| t.to_owned())
}

/// The higher of the recorded mark and `current` if that was seen up (a host that predates the mark file).
fn high_mark(cfg: &Config) -> Option<String> {
    let live = current_tag(&cfg.root).filter(|t| last_switch(cfg, t) == Some(Switch::Ok));
    [high_water(cfg), live]
        .into_iter()
        .flatten()
        .filter_map(|t| version_of(&t).map(|v| (v, t)))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, t)| t)
}

fn set_high_water(cfg: &Config, tag: &str) {
    let Some(v) = version_of(tag) else { return };
    if high_water(cfg)
        .and_then(|h| version_of(&h))
        .is_some_and(|h| h >= v)
    {
        return;
    }
    if let Err(e) = write_atomic(&cfg.state.join(HIGH_WATER), &format!("{tag}\n")) {
        eprintln!("ut-deploy: {e}");
    }
}

/// Only for files in root-only directories.
fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("x");
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    fs::write(&tmp, text).map_err(Error::io("write", &tmp))?;
    fs::rename(&tmp, path).map_err(Error::io("rename onto", path))
}

/// `<state>/pending`: which deploy stopped the hub, what was live before, where its snapshot is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub tag: String,
    pub prev: Option<String>,
    pub snapshot: Option<PathBuf>,
}

impl Pending {
    pub fn write(&self, cfg: &Config) -> Result<()> {
        let snap = self
            .snapshot
            .as_ref()
            .map_or_else(|| "-".to_owned(), |p| p.display().to_string());
        write_atomic(
            &cfg.state.join(PENDING),
            &format!(
                "tag {}\nprev {}\nsnapshot {snap}\n",
                self.tag,
                self.prev.as_deref().unwrap_or("-")
            ),
        )
    }

    pub fn read(cfg: &Config) -> Option<Self> {
        let text = fs::read_to_string(cfg.state.join(PENDING)).ok()?;
        let field = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix(' '))
                .filter(|v| *v != "-")
        };
        let tag = field("tag")?.to_owned();
        release::check_tag(&tag).ok()?;
        let prev = field("prev")
            .filter(|p| release::check_tag(p).is_ok())
            .map(str::to_owned);
        let backups = cfg.state.join("backups");
        let snapshot = field("snapshot")
            .map(PathBuf::from)
            .filter(|p| p.starts_with(&backups));
        Some(Self {
            tag,
            prev,
            snapshot,
        })
    }
}

/// A release came up: the snapshot in `pending` (if any) is stale from now on.
fn forget_snapshot(cfg: &Config) {
    if let Some(mut p) = Pending::read(cfg)
        && p.snapshot.is_some()
    {
        p.snapshot = None;
        if let Err(e) = p.write(cfg) {
            eprintln!("ut-deploy: {e}");
        }
    }
}

fn clear_pending(cfg: &Config) {
    let p = cfg.state.join(PENDING);
    if let Err(e) = fs::remove_file(&p)
        && e.kind() != io::ErrorKind::NotFound
    {
        eprintln!("ut-deploy: removing {}: {e}", p.display());
    }
}

/// Before the hub goes down: room for the snapshot (state) and for restoring it (data), plus a margin.
fn check_space(cfg: &Config) -> Result<()> {
    let db: u64 = DB_FILES
        .iter()
        .filter_map(|n| fs::symlink_metadata(cfg.data.join(n)).ok())
        .filter(Metadata::is_file)
        .map(|m| m.len())
        .sum();
    let need = db.saturating_add(cfg.min_free);
    for (dir, what) in [
        (&cfg.state, "the ut.db snapshot"),
        (&cfg.data, "restoring ut.db"),
    ] {
        let free = free_bytes(dir)?;
        if free < need {
            return Err(Error::Space(format!(
                "{} has {} MiB free; {what} needs {} MiB (with a {} MiB margin); the hub was not stopped",
                dir.display(),
                free >> 20,
                need >> 20,
                cfg.min_free >> 20
            )));
        }
    }
    Ok(())
}

/// std has no statvfs and libc's would mean `unsafe`; POSIX `df -P` is on every image.
fn free_bytes(dir: &Path) -> Result<u64> {
    let out = Command::new("df")
        .arg("-Pk")
        .arg(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| Error::Space(format!("running df: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    // `<fs> <blocks> <used> <avail> <cap>% <mount…>`; read from the capacity column so names with spaces don't shift.
    let avail = text.lines().nth(1).and_then(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let cap = f.iter().position(|x| x.ends_with('%'))?;
        f.get(cap.checked_sub(1)?)?.parse::<u64>().ok()
    });
    match (out.status.success(), avail) {
        (true, Some(kib)) => Ok(kib.saturating_mul(1024)),
        _ => Err(Error::Space(format!(
            "df -Pk {}: unreadable",
            dir.display()
        ))),
    }
}

/// The data directory itself: a real directory (not a link), whose owner is the hub's account.
fn data_dir(cfg: &Config) -> Result<Metadata> {
    let m = fs::symlink_metadata(&cfg.data).map_err(Error::io("stat", &cfg.data))?;
    if m.is_dir() {
        Ok(m)
    } else {
        Err(Error::Unsafe(format!(
            "{} is not a directory (a link?)",
            cfg.data.display()
        )))
    }
}

/// `lstat` only, before the hub goes down: each `ut.db*` is absent or a plain file with one link, owned by the data
/// directory's owner. `copy_out` checks the opened file again (the hub's account could swap it in between).
fn check_data(cfg: &Config) -> Result<()> {
    let data = data_dir(cfg)?;
    for name in DB_FILES {
        let p = cfg.data.join(name);
        let m = match fs::symlink_metadata(&p) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("stat", &p)(e)),
            Ok(m) => m,
        };
        if !m.is_file() || m.nlink() != 1 || (cfg.as_root && m.uid() != data.uid()) {
            return Err(Error::Unsafe(format!(
                "{} is not a plain file of the data directory's owner (type {:?}, links {}, uid {}); the hub was not stopped",
                p.display(),
                m.file_type(),
                m.nlink(),
                m.uid()
            )));
        }
    }
    Ok(())
}

/// The hub is stopped, so copying the files is a consistent snapshot (no reader of `ut.db`'s format needed here).
/// A new hub may migrate the schema; rolling back the binary without the data would leave the old one facing it.
fn snapshot_db(cfg: &Config, tag: &str) -> Result<Option<PathBuf>> {
    let data = data_dir(cfg)?;
    let db = cfg.data.join(DB_FILES[0]);
    match fs::symlink_metadata(&db) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("stat", &db)(e)),
        Ok(_) => {}
    }
    let base = cfg.state.join("backups");
    if fs::symlink_metadata(&base).is_err() {
        mkdir_mode(&base, 0o700)?;
    }
    let dir = base.join(format!("{}-{tag}", now_secs()));
    remove_tree(&dir)?;
    mkdir_mode(&dir, 0o700)?;
    let copied = DB_FILES
        .iter()
        .try_for_each(|name| copy_out(cfg, &data, name, &dir));
    if let Err(e) = copied {
        // No half snapshot left behind on a full disk.
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    prune_dirs(&base, cfg.keep_snapshots, &[&dir]);
    Ok(Some(dir))
}

/// `<data>/<name>` into the snapshot: `O_NOFOLLOW` (a link there is refused, not followed), a regular file with no
/// other hard links (one to someone else's file would be copied as root), owned by the data directory's owner.
fn copy_out(cfg: &Config, data: &Metadata, name: &str, dir: &Path) -> Result<()> {
    let from = cfg.data.join(name);
    let mut src = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&from)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(Error::Unsafe(format!(
                "{} can't be opened without following it: {e}",
                from.display()
            )));
        }
    };
    let m = src.metadata().map_err(Error::io("stat", &from))?;
    if !m.is_file() || m.nlink() != 1 || (cfg.as_root && m.uid() != data.uid()) {
        return Err(Error::Unsafe(format!(
            "{} is not a plain file of the data directory's owner (type {:?}, links {}, uid {})",
            from.display(),
            m.file_type(),
            m.nlink(),
            m.uid()
        )));
    }
    let to = dir.join(name);
    let mut dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&to)
        .map_err(Error::io("create", &to))?;
    io::copy(&mut src, &mut dst).map_err(Error::io("copy to", &to))?;
    dst.sync_all().map_err(Error::io("sync", &to))
}

/// Snapshot back into `<data>`: each file is written to a fresh `O_EXCL` temp file (never through a link), given to
/// the data directory's owner, and renamed over the target (which replaces a link instead of following it).
fn restore_db(cfg: &Config, snap: &Path) -> Result<()> {
    let data = data_dir(cfg)?;
    for name in DB_FILES {
        let (from, to) = (snap.join(name), cfg.data.join(name));
        if from.is_file() {
            let tmp = cfg.data.join(format!(".{name}.restore"));
            remove_entry(&tmp)?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)
                .map_err(Error::io("create", &tmp))?;
            if cfg.as_root {
                std::os::unix::fs::fchown(&dst, Some(data.uid()), Some(data.gid()))
                    .map_err(Error::io("chown", &tmp))?;
            }
            let mut src = File::open(&from).map_err(Error::io("open", &from))?;
            io::copy(&mut src, &mut dst).map_err(Error::io("copy to", &tmp))?;
            dst.sync_all().map_err(Error::io("sync", &tmp))?;
            fs::rename(&tmp, &to).map_err(Error::io("rename onto", &to))?;
        } else {
            // A -wal the failed run left behind would be replayed onto the restored db.
            remove_entry(&to)?;
        }
    }
    eprintln!("ut-deploy: restored ut.db from {}", snap.display());
    Ok(())
}

/// Remove a file or link in `<data>` (unlinking a link, never its target); a directory there is refused.
fn remove_entry(p: &Path) -> Result<()> {
    match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("stat", p)(e)),
        Ok(m) if m.is_dir() => Err(Error::Unsafe(format!("{} is a directory", p.display()))),
        Ok(_) => match fs::remove_file(p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(Error::io("remove", p)(e)),
            _ => Ok(()),
        },
    }
}

/// Only for paths in root-only directories (`releases/`, `state/`).
fn remove_tree(p: &Path) -> Result<()> {
    match fs::symlink_metadata(p) {
        Err(_) => Ok(()),
        Ok(m) if m.is_dir() => fs::remove_dir_all(p).map_err(Error::io("remove", p)),
        Ok(_) => fs::remove_file(p).map_err(Error::io("remove", p)),
    }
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

/// Keep the `keep` newest subdirectories (by mtime) plus `always`; hidden entries are left alone. Only ever called on
/// root-only directories (`releases/`, `state/backups/`).
fn prune_dirs(base: &Path, keep: usize, always: &[&Path]) {
    let Ok(rd) = fs::read_dir(base) else { return };
    let mut dirs: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| {
            // DirEntry::metadata does not follow links.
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

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(Error::io("chmod", path))
}

fn mkdir_mode(path: &Path, mode: u32) -> Result<()> {
    fs::create_dir(path).map_err(Error::io("create", path))?;
    set_mode(path, mode)
}

/// `root:root` on the release (the download may have left another owner), so no service account can rewrite the code
/// it runs.
fn chown_tree_root(dir: &Path) -> Result<()> {
    std::os::unix::fs::lchown(dir, Some(0), Some(0)).map_err(Error::io("chown", dir))?;
    for e in fs::read_dir(dir).map_err(Error::io("read", dir))?.flatten() {
        let p = e.path();
        std::os::unix::fs::lchown(&p, Some(0), Some(0)).map_err(Error::io("chown", &p))?;
    }
    Ok(())
}
