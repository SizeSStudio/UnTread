//! `ut-deploy [--if-new] [--version <tag> [--allow-downgrade]] [--from <dir>] [--no-restart]` · `ut-deploy --status`
//!
//! Runs as root from `ut-deploy.service` (`/srv/data/ut-app/current/ut-deploy --if-new`, so it updates itself with
//! each release). Settings come from `/etc/ut/deploy.env` via the unit; see `deploy/v030/README.md`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use ut_deploy::deploy::{self, Config, Outcome, Request};
use ut_deploy::service::Systemd;
use ut_deploy::source::{Dir, Https, Release, Source};
use ut_deploy::{Error, key};

const USAGE: &str = "usage: ut-deploy [--if-new] [--version <tag> [--allow-downgrade]] [--from <dir>] [--no-restart] | --status";
const DEFAULT_RELEASES: &str = "https://github.com/SizeSStudio/UnTread/releases";

struct Args {
    if_new: bool,
    version: Option<String>,
    allow_downgrade: bool,
    from: Option<PathBuf>,
    restart: bool,
    status: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        if_new: false,
        version: None,
        allow_downgrade: false,
        from: None,
        restart: true,
        status: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--if-new" => a.if_new = true,
            "--no-restart" => a.restart = false,
            "--status" => a.status = true,
            "--allow-downgrade" => a.allow_downgrade = true,
            "--version" => a.version = Some(it.next().ok_or("--version needs a tag")?),
            "--from" => a.from = Some(it.next().ok_or("--from needs a directory")?.into()),
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn secs(name: &str, default: &str) -> Result<Duration, Error> {
    let v = env_or(name, default);
    v.parse()
        .map(Duration::from_secs)
        .map_err(|_| Error::Config(format!("{name}={v}")))
}

fn config() -> Result<Config, Error> {
    // 12 §9.2: code and releases under /srv/data/ut-app (old /srv/data/sbot-app), the hub's home at /srv/ut (old
    // /srv/sbot).
    let mut cfg = Config::new(
        env_or("UT_DEPLOY_ROOT", "/srv/data/ut-app"),
        env_or("UT_DEPLOY_DATA", "/srv/ut"),
    );
    if let Ok(state) = std::env::var("UT_DEPLOY_STATE")
        && !state.is_empty()
    {
        cfg.state = state.into();
    }
    cfg.hub_unit = env_or("UT_DEPLOY_HUB_UNIT", "ut-hub.service");
    cfg.also_restart = env_or("UT_DEPLOY_ALSO_RESTART", "ut-relay.service")
        .split_whitespace()
        .filter(|u| *u != "-")
        .map(str::to_owned)
        .collect();
    cfg.as_root = running_as_root()?;
    cfg.health_timeout = secs("UT_DEPLOY_HEALTH_SECS", "15")?;
    cfg.settle = secs("UT_DEPLOY_SETTLE_SECS", "5")?;
    Ok(cfg)
}

/// The root-only checks (`root:root` releases, a 0700 `state/`, file owners in UT_HOME) guard against root being
/// tricked; a deployer run by anyone else can't hurt root's files, and can't chown anyway (rehearsals under
/// `install.sh --prefix`). std has no geteuid and libc's would need `unsafe`, so: who owns a file we just created.
fn running_as_root() -> Result<bool, Error> {
    use std::os::unix::fs::MetadataExt;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!(".ut-deploy-uid-{}-{nanos}", std::process::id()));
    // create_new: never through a link someone planted under that name.
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
        .map_err(|e| Error::Config(format!("can't tell who runs this ({}: {e})", p.display())))?;
    let uid = f.metadata().map(|m| m.uid());
    let _ = std::fs::remove_file(&p);
    uid.map(|u| u == 0)
        .map_err(|e| Error::Config(format!("can't tell who runs this: {e}")))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("ut-deploy: {msg}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(code) => code,
        // The timer just tries again in 5 minutes; someone at the keyboard needs to know nothing happened.
        Err(Error::Locked) if args.if_new => {
            println!("ut-deploy: another deploy is running");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ut-deploy: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<ExitCode, Error> {
    let cfg = config()?;
    if args.status {
        print!("{}", deploy::status(&cfg));
        return Ok(ExitCode::SUCCESS);
    }
    let keys = key::baked()?;
    let src: Box<dyn Source> = match &args.from {
        Some(dir) => Box::new(Dir::flat(dir)),
        None => {
            let base = env_or("UT_DEPLOY_RELEASES_URL", DEFAULT_RELEASES);
            Box::new(match std::env::var("UT_DEPLOY_RELEASES_API") {
                Ok(api) if !api.is_empty() => Https::with_urls(&base, &api)?,
                _ => Https::new(&base)?,
            })
        }
    };
    let req = Request {
        release: args
            .version
            .as_deref()
            .map_or(Release::Newest, Release::Tag),
        if_new: args.if_new,
        restart: args.restart,
        allow_downgrade: args.allow_downgrade,
    };
    let outcome = deploy::deploy(&cfg, &keys, src.as_ref(), &mut Systemd::default(), req)?;
    match &outcome {
        Outcome::Live { tag, prev } => {
            println!(
                "ut-deploy: {tag} is live (was {})",
                prev.as_deref().unwrap_or("-")
            );
        }
        Outcome::AlreadyLive(_)
        | Outcome::SkippedFailed(_)
        | Outcome::SkippedNotNewer { .. }
        | Outcome::SkippedBackoff(_) => {
            if !args.if_new {
                println!("ut-deploy: nothing to do ({outcome:?})");
            }
        }
        Outcome::Staged(tag) => {
            println!("ut-deploy: {tag} staged as current; services not restarted")
        }
        Outcome::RolledBack { failed, to } => {
            eprintln!("ut-deploy: {failed} did not come up; rolled back to {to}");
        }
        Outcome::RollbackUnhealthy { failed, to } => {
            eprintln!(
                "ut-deploy: {failed} did not come up; rolled back to {to}, which is not up either"
            );
        }
        Outcome::SwitchBackFailed { failed, to } => {
            eprintln!(
                "ut-deploy: {failed} did not come up and switching back to {to} failed; the hub is stopped"
            );
        }
        Outcome::FailedNoPrev(tag) => {
            eprintln!("ut-deploy: {tag} did not come up; nothing to roll back to")
        }
        Outcome::Restarted(tag) => {
            println!("ut-deploy: {tag} was not running; started, and it is up")
        }
        Outcome::StillDown(tag) => {
            eprintln!("ut-deploy: {tag} is live but does not come up; the hub is stopped")
        }
    }
    Ok(if outcome.is_failure() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
