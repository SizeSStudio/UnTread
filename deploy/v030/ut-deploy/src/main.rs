//! `ut-deploy [--if-new] [--version <tag>] [--from <dir>] [--no-restart]` · `ut-deploy --status`
//!
//! Runs as root from `ut-deploy.service` (`/srv/ut/current/ut-deploy --if-new`, so it updates itself with each
//! release). Settings come from `/etc/ut/deploy.env` via the unit; see `deploy/v030/README.md`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use ut_deploy::deploy::{self, Config, Outcome, Request};
use ut_deploy::service::Systemd;
use ut_deploy::source::{Dir, Https, Release, Source};
use ut_deploy::{Error, key};

const USAGE: &str =
    "usage: ut-deploy [--if-new] [--version <tag>] [--from <dir>] [--no-restart] | --status";
const DEFAULT_RELEASES: &str = "https://github.com/SizeSStudio/UnTread/releases";

struct Args {
    if_new: bool,
    version: Option<String>,
    from: Option<PathBuf>,
    restart: bool,
    status: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        if_new: false,
        version: None,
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

fn config() -> Result<Config, Error> {
    let mut cfg = Config::new(
        env_or("UT_DEPLOY_ROOT", "/srv/ut"),
        env_or("UT_DEPLOY_DATA", "/srv/data/ut-app"),
    );
    cfg.hub_unit = env_or("UT_DEPLOY_HUB_UNIT", "ut-hub.service");
    cfg.also_restart = env_or("UT_DEPLOY_ALSO_RESTART", "ut-relay.service")
        .split_whitespace()
        .filter(|u| *u != "-")
        .map(str::to_owned)
        .collect();
    cfg.group = Some(env_or("UT_DEPLOY_GROUP", "ut"));
    let secs = env_or("UT_DEPLOY_HEALTH_SECS", "15");
    cfg.health_timeout = Duration::from_secs(
        secs.parse()
            .map_err(|_| Error::Config(format!("UT_DEPLOY_HEALTH_SECS={secs}")))?,
    );
    Ok(cfg)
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
        Err(Error::Locked) => {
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
        print!("{}", deploy::status(&cfg.root));
        return Ok(ExitCode::SUCCESS);
    }
    let key = key::baked()?;
    let src: Box<dyn Source> = match &args.from {
        Some(dir) => Box::new(Dir::flat(dir)),
        None => Box::new(Https::new(&env_or(
            "UT_DEPLOY_RELEASES_URL",
            DEFAULT_RELEASES,
        ))?),
    };
    let req = Request {
        release: args
            .version
            .as_deref()
            .map_or(Release::Latest, Release::Tag),
        if_new: args.if_new,
        restart: args.restart,
    };
    let outcome = deploy::deploy(&cfg, &key, src.as_ref(), &mut Systemd, req)?;
    match &outcome {
        Outcome::Live { tag, prev } => {
            println!(
                "ut-deploy: {tag} is live (was {})",
                prev.as_deref().unwrap_or("-")
            );
        }
        Outcome::AlreadyLive(_) | Outcome::SkippedFailed(_) => {}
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
        Outcome::FailedNoPrev(tag) => {
            eprintln!("ut-deploy: {tag} did not come up; nothing to roll back to")
        }
    }
    Ok(if outcome.is_failure() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
