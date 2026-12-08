//! Starting units and telling whether a particular start came up. systemd in production; tests run the binary.

use std::process::{Command, Output, Stdio};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// No `hub up` yet, still running.
    Starting,
    /// This run printed `hub up` and is still the unit's live process.
    Up,
    /// This run exited, failed, or was replaced by an automatic restart.
    Dead,
}

pub trait Service {
    /// Ok when the unit was not running.
    fn stop(&mut self, unit: &str) -> Result<()>;
    /// Start and return an id for this run, so output from an earlier run can't count.
    fn start(&mut self, unit: &str) -> Result<String>;
    fn health(&mut self, unit: &str, run: &str, marker: &str) -> Result<Health>;
    /// Restart if running, leave alone if not (units this host may not have, like `ut-relay`).
    fn try_restart(&mut self, unit: &str) -> Result<()>;
}

/// `systemctl` + `journalctl`, matched on the start's `InvocationID`.
#[derive(Debug, Default)]
pub struct Systemd;

impl Systemd {
    fn show(unit: &str, prop: &str) -> Result<String> {
        let out = run("systemctl", &["show", "-p", prop, "--value", unit])?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

impl Service for Systemd {
    fn stop(&mut self, unit: &str) -> Result<()> {
        ok(run("systemctl", &["stop", unit])?, "systemctl stop", unit)
    }

    fn start(&mut self, unit: &str) -> Result<String> {
        ok(run("systemctl", &["start", unit])?, "systemctl start", unit)?;
        let id = Self::show(unit, "InvocationID")?;
        if id.is_empty() {
            return Err(Error::Service(format!(
                "{unit}: no InvocationID after start"
            )));
        }
        Ok(id)
    }

    fn health(&mut self, unit: &str, run_id: &str, marker: &str) -> Result<Health> {
        // Restart=always would bring a crashed hub back under a new invocation: that is a failed start, not a slow one.
        if Self::show(unit, "InvocationID")? != run_id {
            return Ok(Health::Dead);
        }
        let active = Self::show(unit, "ActiveState")?;
        let sub = Self::show(unit, "SubState")?;
        if matches!(active.as_str(), "failed" | "inactive" | "deactivating")
            || sub == "auto-restart"
        {
            return Ok(Health::Dead);
        }
        let filter = format!("_SYSTEMD_INVOCATION_ID={run_id}");
        let out = run("journalctl", &[&filter, "-o", "cat", "--no-pager", "-q"])?;
        let printed = String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.contains(marker));
        Ok(if printed && active == "active" {
            Health::Up
        } else {
            Health::Starting
        })
    }

    fn try_restart(&mut self, unit: &str) -> Result<()> {
        ok(
            run("systemctl", &["try-restart", unit])?,
            "systemctl try-restart",
            unit,
        )
    }
}

fn run(cmd: &str, args: &[&str]) -> Result<Output> {
    Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::Service(format!("running {cmd}: {e}")))
}

fn ok(out: Output, what: &str, unit: &str) -> Result<()> {
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(Error::Service(format!(
        "{what} {unit}: {} {}",
        out.status,
        err.trim()
    )))
}
