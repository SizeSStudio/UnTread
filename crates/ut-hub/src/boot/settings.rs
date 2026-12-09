//! Instance settings the hub boot reads from `$UT_HOME/config/` (not in the repo).
//!
//! - `people.yaml` `owner.ids.feishu`: the owner's `open_id` under this app (TS name, copied unchanged at
//!   the cutover). Unset: no Feishu message reaches a lane and no card click counts as the owner's.
//! - `channels.yaml` `feishu.mode`: `live` (default) or `shadow` (TS semantics, 12 §9.3.1 rehearsals: no
//!   long connection, no card callbacks, nothing sent).
//! - `hub.yaml` ※ (new in v0.30): the Rust hub's own knobs, every field optional (`docs/tech/v030/ut-home.md`).
//!   Unknown keys are refused so a typo does not silently keep a default.
//!
//! The TS files keep their other keys; only the ones above are read, the rest is ignored.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::feishu::cardkit::{StreamConfig, StreamConfigFile};
use crate::feishu::redact::Redactor;
use crate::home::UtHome;
use crate::outbox::sender::SenderConfig;
use crate::triage::TriageConfig;

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("{path}: {msg}")]
    Parse { path: PathBuf, msg: String },
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeishuMode {
    #[default]
    Live,
    Shadow,
}

// ---- TS files (only the keys we read; the rest passes) ----

#[derive(Debug, Default, Deserialize)]
struct PeopleFile {
    #[serde(default)]
    owner: Option<PeopleOwner>,
}

#[derive(Debug, Default, Deserialize)]
struct PeopleOwner {
    #[serde(default)]
    ids: Option<PeopleIds>,
}

#[derive(Debug, Default, Deserialize)]
struct PeopleIds {
    #[serde(default)]
    feishu: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ChannelsFile {
    #[serde(default)]
    feishu: Option<ChannelsFeishu>,
}

#[derive(Debug, Default, Deserialize)]
struct ChannelsFeishu {
    #[serde(default)]
    mode: Option<FeishuMode>,
}

// ---- hub.yaml ----

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HubFile {
    pub feishu: FeishuFile,
    pub outbox: OutboxFile,
    pub triage: TriageFile,
    pub lark_cli: LarkCliFile,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeishuFile {
    /// Open platform base URL. Production default; tests point it at a local fake.
    pub domain: Option<String>,
    /// The owner↔bot DM `chat_id`, when known: only that chat reaches the main lane.
    pub owner_dm_chat: Option<String>,
    /// Startup catch-up never reaches further back than this (default 24 h, `feishu::ingest`).
    pub backfill_max_lookback_s: Option<u64>,
    /// Re-read this much before a drop (default 30 s).
    pub backfill_slack_s: Option<u64>,
    /// CardKit throttle (`feishu::cardkit`).
    pub cardkit: StreamConfigFile,
    /// Stream main-lane replies to the owner's DM as CardKit cards (default on).
    pub stream_replies: Option<bool>,
    /// WS timing unit in ms (tests shrink the server's seconds); default 1000.
    pub timing_unit_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutboxFile {
    /// Sender safety-net period (it also runs on every approval).
    pub tick_ms: Option<u64>,
    /// Approval-card sync safety-net period (it also runs on every outbox change).
    pub card_tick_ms: Option<u64>,
    pub max_attempts: Option<u32>,
    pub backoff_ms: Option<u64>,
    pub max_backoff_ms: Option<u64>,
    pub auth_recheck_ms: Option<u64>,
    pub max_auth_waits: Option<u32>,
    pub batch: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TriageFile {
    /// Off: messages are stored but nobody sorts them. Default on when Feishu is.
    pub enabled: Option<bool>,
    /// How often a pass runs (it also runs soon after new messages land).
    pub interval_s: Option<u64>,
    pub batch: Option<usize>,
    pub tz_offset_min: Option<i32>,
    pub agent_timeout_s: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LarkCliFile {
    /// Binary (default `lark-cli` on `PATH`).
    pub bin: Option<PathBuf>,
    /// `HOME` for the CLI, where the owner's user login lives (default `$UT_HOME/lark`).
    pub home: Option<PathBuf>,
    pub timeout_s: Option<u64>,
}

/// Everything boot needs from `config/`.
#[derive(Debug, Clone)]
pub struct Settings {
    pub owner_feishu: Option<String>,
    pub feishu_mode: FeishuMode,
    pub hub: HubFile,
    pub config_dir: PathBuf,
    pub ut_home: PathBuf,
}

impl Settings {
    pub fn load(home: &UtHome) -> Result<Self, SettingsError> {
        let dir = home.config_dir();
        let people: PeopleFile = read_yaml(&dir.join("people.yaml"))?.unwrap_or_default();
        let channels: ChannelsFile = read_yaml(&dir.join("channels.yaml"))?.unwrap_or_default();
        let hub: HubFile = read_yaml(&dir.join("hub.yaml"))?.unwrap_or_default();
        let owner_feishu = people
            .owner
            .and_then(|o| o.ids)
            .and_then(|i| i.feishu)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        Ok(Self {
            owner_feishu,
            feishu_mode: channels.feishu.and_then(|f| f.mode).unwrap_or_default(),
            hub,
            config_dir: dir,
            ut_home: home.root().to_owned(),
        })
    }

    pub fn cardkit(&self) -> StreamConfig {
        self.hub.feishu.cardkit.clone().into()
    }

    pub fn sender(&self) -> SenderConfig {
        let o = &self.hub.outbox;
        let d = SenderConfig::default();
        SenderConfig {
            max_attempts: o.max_attempts.unwrap_or(d.max_attempts),
            backoff: o.backoff_ms.map_or(d.backoff, Duration::from_millis),
            max_backoff: o
                .max_backoff_ms
                .map_or(d.max_backoff, Duration::from_millis),
            auth_recheck: o
                .auth_recheck_ms
                .map_or(d.auth_recheck, Duration::from_millis),
            max_auth_waits: o.max_auth_waits.unwrap_or(d.max_auth_waits),
            batch: o.batch.unwrap_or(d.batch).max(1),
        }
    }

    pub fn outbox_tick(&self) -> Duration {
        Duration::from_millis(self.hub.outbox.tick_ms.unwrap_or(30_000).max(50))
    }

    pub fn card_tick(&self) -> Duration {
        Duration::from_millis(self.hub.outbox.card_tick_ms.unwrap_or(30_000).max(50))
    }

    pub fn triage(&self) -> TriageConfig {
        let t = &self.hub.triage;
        let d = TriageConfig::default();
        TriageConfig {
            batch: t.batch.unwrap_or(d.batch).max(1),
            tz_offset_min: t.tz_offset_min.unwrap_or(d.tz_offset_min),
            owner_ref: self.owner_feishu.clone(),
            agent_timeout: t
                .agent_timeout_s
                .map_or(d.agent_timeout, Duration::from_secs),
            ..d
        }
    }

    pub fn triage_interval(&self) -> Duration {
        Duration::from_secs(self.hub.triage.interval_s.unwrap_or(60).max(1))
    }

    pub fn lark_cli_bin(&self) -> PathBuf {
        self.hub
            .lark_cli
            .bin
            .clone()
            .unwrap_or_else(|| PathBuf::from("lark-cli"))
    }

    pub fn lark_cli_home(&self) -> PathBuf {
        self.hub
            .lark_cli
            .home
            .clone()
            .unwrap_or_else(|| self.ut_home.join("lark"))
    }
}

/// `None` when the file does not exist. Parse errors are redacted (they can quote a value).
fn read_yaml<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, SettingsError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(SettingsError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_yaml_ng::from_str::<Option<T>>(&text).map_err(|e| SettingsError::Parse {
        path: path.to_owned(),
        msg: Redactor::new(Vec::<String>::new()).redact(&e.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_with(files: &[(&str, &str)]) -> (tempfile::TempDir, UtHome) {
        let dir = tempfile::TempDir::new().unwrap();
        let home = UtHome::new(dir.path());
        std::fs::create_dir_all(home.config_dir()).unwrap();
        for (name, body) in files {
            std::fs::write(home.config_dir().join(name), body).unwrap();
        }
        (dir, home)
    }

    #[test]
    fn empty_home_is_all_defaults() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Settings::load(&UtHome::new(dir.path())).unwrap();
        assert_eq!(s.owner_feishu, None);
        assert_eq!(s.feishu_mode, FeishuMode::Live);
        assert_eq!(s.cardkit(), StreamConfig::default());
        assert_eq!(s.lark_cli_home(), dir.path().join("lark"));
    }

    #[test]
    fn reads_ts_files_ignoring_their_other_keys() {
        let (_d, home) = home_with(&[
            (
                "people.yaml",
                "owner:\n  name: Fake Owner\n  ids:\n    feishu: ou_fake_owner\n    wechat: x\nothers: []\n",
            ),
            (
                "channels.yaml",
                "outlets: { main: [client] }\nfeishu:\n  mode: shadow\n  admin_chat: oc_fake\n",
            ),
            (
                "hub.yaml",
                "feishu:\n  cardkit: { min_interval_ms: 250 }\noutbox: { tick_ms: 500, max_attempts: 2 }\ntriage: { interval_s: 5 }\n",
            ),
        ]);
        let s = Settings::load(&home).unwrap();
        assert_eq!(s.owner_feishu.as_deref(), Some("ou_fake_owner"));
        assert_eq!(s.feishu_mode, FeishuMode::Shadow);
        assert_eq!(s.cardkit().min_interval, Duration::from_millis(250));
        assert_eq!(s.outbox_tick(), Duration::from_millis(500));
        assert_eq!(s.sender().max_attempts, 2);
        assert_eq!(s.triage_interval(), Duration::from_secs(5));
        assert_eq!(s.triage().owner_ref.as_deref(), Some("ou_fake_owner"));
    }

    #[test]
    fn hub_yaml_typos_are_refused_with_the_file_named() {
        let (_d, home) = home_with(&[("hub.yaml", "feishu:\n  domian: http://x\n")]);
        let e = Settings::load(&home).unwrap_err().to_string();
        assert!(e.contains("hub.yaml"), "{e}");
    }
}
