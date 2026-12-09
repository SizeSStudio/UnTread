//! Starting units and telling whether a particular start came up. systemd in production; tests run the binary.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use crate::{Error, Result};

/// First line of every unit `deploy/v030/install.sh` installs; the TS units of the same names lack it.
pub const MANAGED_BY: &str = "# managed-by: deploy/v030/install.sh";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// No `hub up` yet, still running.
    Starting,
    /// This run printed `hub up` and is still the unit's live process.
    Up,
    /// This run exited, failed, or was replaced by an automatic restart.
    Dead,
}

/// What a unit runs, and whether its file is one of ours.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitInfo {
    /// systemd knows the unit (`LoadState=loaded`).
    pub loaded: bool,
    /// The unit file carries [`MANAGED_BY`].
    pub managed: bool,
    /// `ExecStart` as `systemctl show` prints it.
    pub exec_start: String,
}

pub trait Service {
    /// Ok when the unit was not running.
    fn stop(&mut self, unit: &str) -> Result<()>;
    /// Start and return an id for this run, so output from an earlier run can't count.
    fn start(&mut self, unit: &str) -> Result<String>;
    /// `marker` must start a line of this run's output.
    fn health(&mut self, unit: &str, run: &str, marker: &str) -> Result<Health>;
    /// Restart if running, leave alone if not (units this host may not have, like `ut-relay`).
    fn try_restart(&mut self, unit: &str) -> Result<()>;
    /// `ActiveState`: `active`, `inactive`, `failed`, `activating`, …
    fn active_state(&mut self, unit: &str) -> Result<String>;
    fn unit_info(&mut self, unit: &str) -> Result<UnitInfo>;
}

/// `systemctl` + `journalctl`, matched on the start's `InvocationID`.
#[derive(Debug, Clone)]
pub struct Systemd {
    systemctl: PathBuf,
    journalctl: PathBuf,
}

impl Default for Systemd {
    fn default() -> Self {
        Self::with_programs("systemctl", "journalctl")
    }
}

impl Systemd {
    /// Other `systemctl` / `journalctl` (tests put stand-ins here).
    pub fn with_programs(systemctl: impl Into<PathBuf>, journalctl: impl Into<PathBuf>) -> Self {
        Self {
            systemctl: systemctl.into(),
            journalctl: journalctl.into(),
        }
    }

    fn systemctl(&self, args: &[&str]) -> Result<Output> {
        run(&self.systemctl, args)
    }

    fn show(&self, unit: &str, prop: &str) -> Result<String> {
        let out = self.systemctl(&["show", "-p", prop, "--value", unit])?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

impl Service for Systemd {
    fn stop(&mut self, unit: &str) -> Result<()> {
        ok(self.systemctl(&["stop", unit])?, "systemctl stop", unit)
    }

    fn start(&mut self, unit: &str) -> Result<String> {
        ok(self.systemctl(&["start", unit])?, "systemctl start", unit)?;
        let id = self.show(unit, "InvocationID")?;
        if id.is_empty() {
            return Err(Error::Service(format!(
                "{unit}: no InvocationID after start"
            )));
        }
        Ok(id)
    }

    fn health(&mut self, unit: &str, run_id: &str, marker: &str) -> Result<Health> {
        // Restart=always would bring a crashed hub back under a new invocation: that is a failed start, not a slow one.
        if self.show(unit, "InvocationID")? != run_id {
            return Ok(Health::Dead);
        }
        let active = self.show(unit, "ActiveState")?;
        let sub = self.show(unit, "SubState")?;
        if matches!(active.as_str(), "failed" | "inactive" | "deactivating")
            || sub == "auto-restart"
        {
            return Ok(Health::Dead);
        }
        let filter = format!("_SYSTEMD_INVOCATION_ID={run_id}");
        let out = run(
            &self.journalctl,
            &[&filter, "-o", "cat", "--no-pager", "-q"],
        )?;
        // At the start of a line: a log line that merely quotes the marker doesn't count.
        let printed = String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.starts_with(marker));
        Ok(if printed && active == "active" {
            Health::Up
        } else {
            Health::Starting
        })
    }

    fn try_restart(&mut self, unit: &str) -> Result<()> {
        ok(
            self.systemctl(&["try-restart", unit])?,
            "systemctl try-restart",
            unit,
        )
    }

    fn active_state(&mut self, unit: &str) -> Result<String> {
        self.show(unit, "ActiveState")
    }

    fn unit_info(&mut self, unit: &str) -> Result<UnitInfo> {
        let out = self.systemctl(&[
            "show",
            "-p",
            "LoadState",
            "-p",
            "FragmentPath",
            "-p",
            "ExecStart",
            unit,
        ])?;
        let text = String::from_utf8_lossy(&out.stdout);
        let prop = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let fragment = prop("FragmentPath");
        // Unit files live in root-owned directories; reading the head of one is safe as root.
        let managed = !fragment.is_empty()
            && std::fs::read_to_string(&fragment)
                .map(|t| t.lines().take(5).any(|l| l.starts_with(MANAGED_BY)))
                .unwrap_or(false);
        Ok(UnitInfo {
            loaded: prop("LoadState") == "loaded",
            managed,
            exec_start: prop("ExecStart"),
        })
    }
}

fn run(cmd: &std::path::Path, args: &[&str]) -> Result<Output> {
    Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::Service(format!("running {}: {e}", cmd.display())))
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
