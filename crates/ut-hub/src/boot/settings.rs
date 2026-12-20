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
//!
//! These files decide who the owner is, where the app secret is sent (`feishu.domain`) and which program
//! runs (`lark_cli.bin`), so each must be a regular file owned by the hub's user and not group/other
//! writable ※ (checked on the opened fd, `private_file`). `feishu.domain` must be `https://` (plain
//! `http://` only to a loopback address, for local fakes) with no user info, query or fragment.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::private_file::{Strictness, read_checked};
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
    /// What cards call the owner (TS `ownerName`); also an address `untread.send` resolves.
    #[serde(default)]
    name: Option<String>,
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
    #[serde(default)]
    observe: Option<bool>,
    #[serde(default)]
    dm: Option<bool>,
    #[serde(default)]
    mute_chats: Vec<String>,
}

// ---- hub.yaml ----

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HubFile {
    /// IANA zone for cron timers and triage clock text, when `UT_TZ` is not set (default: the system zone).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    pub feishu: FeishuFile,
    pub outbox: OutboxFile,
    pub triage: TriageFile,
    pub lark_cli: LarkCliFile,
    /// Android FCM push toggle (default off per DESIGN §底线 & 12 §5.2; requires `secrets.env` FCM credentials).
    #[serde(default)]
    pub fcm: FcmFile,
    /// Optional Tailscale-only direct `/v1/api` listener (12 §0 D28; default `"auto"`).
    #[serde(default, skip_serializing_if = "TailscaleFile::is_empty")]
    pub tailscale: TailscaleFile,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TailscaleFile {
    /// `"auto"` (default), `"off"`, or an explicit Tailscale IP / `ip:port`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct: Option<String>,
}

impl TailscaleFile {
    pub fn is_empty(&self) -> bool {
        self.direct.is_none()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FcmFile {
    /// Explicit opt-in for FCM push delivery; defaults to `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeishuFile {
    /// Open platform base URL. Production default; tests point it at a local fake.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// The owner↔bot DM `chat_id`, when known: only that chat reaches the main lane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_dm_chat: Option<String>,
    /// Startup catch-up never reaches further back than this (default 24 h, `feishu::ingest`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backfill_max_lookback_s: Option<u64>,
    /// Re-read this much before a drop (default 30 s).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backfill_slack_s: Option<u64>,
    /// CardKit throttle (`feishu::cardkit`).
    pub cardkit: StreamConfigFile,
    /// Stream main-lane replies to the owner's DM as CardKit cards (default on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_replies: Option<bool>,
    /// WS timing unit in ms (tests shrink the server's seconds); default 1000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing_unit_ms: Option<u64>,
    /// Emoji reaction on the owner's DM while a run handles it (`feishu::reaction`).
    pub ack_reaction: AckReactionFile,
    /// Observe groups where the owner is present via `lark-cli --as user` (default on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observe: Option<bool>,
    /// Observe 1-on-1 Feishu DMs with others via `lark-cli --as user` (default off per DESIGN §读2.2; bot DM always excluded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dm: Option<bool>,
    /// Chat IDs or names silenced for the user observer (`Some(v)` overrides `channels.yaml`, `None` inherits it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute_chats: Option<Vec<String>>,
    /// User observer poll interval in seconds (default 120).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observer_interval_s: Option<u64>,
    /// Initial lookback window in seconds when no observer cursor exists yet (default 3600).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observer_lookback_s: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AckReactionFile {
    /// Default on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Feishu `emoji_type` while handled (default `OnIt`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    /// Put on when done, after the working one comes off (default: none, just take it off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done_emoji: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutboxFile {
    /// Sender safety-net period (it also runs on every approval).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tick_ms: Option<u64>,
    /// Approval-card sync safety-net period (it also runs on every outbox change).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_tick_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backoff_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_backoff_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_recheck_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_auth_waits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TriageFile {
    /// Off: messages are stored but nobody sorts them. Default on when Feishu is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// How often a pass runs (it also runs soon after new messages land).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tz_offset_min: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_timeout_s: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LarkCliFile {
    /// Binary (default `lark-cli` on `PATH`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bin: Option<PathBuf>,
    /// `HOME` for the CLI, where the owner's user login lives (default `$UT_HOME/lark`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

/// Everything boot needs from `config/`.
#[derive(Debug, Clone)]
pub struct Settings {
    pub owner_feishu: Option<String>,
    /// `people.yaml` `owner.name`, trimmed; `None` when unset or blank.
    pub owner_name: Option<String>,
    pub feishu_mode: FeishuMode,
    /// True when `channels.yaml` defines `feishu:` or `hub.yaml` configures observer/lark_cli keys.
    pub feishu_configured: bool,
    pub feishu_observe: bool,
    pub feishu_dm: bool,
    pub feishu_mute_chats: std::collections::BTreeSet<String>,
    pub hub: HubFile,
    pub config_dir: PathBuf,
    pub ut_home: PathBuf,
}

impl Settings {
    pub fn load(home: &UtHome) -> Result<Self, SettingsError> {
        let dir = home.config_dir();
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            // Allowed (some setups link config from elsewhere) but the target's permissions are then
            // outside UT_HOME's 0700.
            tracing::warn!(path = %dir.display(), "config/ is a symlink; make sure its target is not writable by others");
        }
        let people: PeopleFile = read_yaml(&dir.join("people.yaml"))?.unwrap_or_default();
        let channels: ChannelsFile = read_yaml(&dir.join("channels.yaml"))?.unwrap_or_default();
        let hub_path = dir.join("hub.yaml");
        let hub: HubFile = read_yaml(&hub_path)?.unwrap_or_default();
        if let Some(d) = &hub.feishu.domain {
            check_domain(d).map_err(|msg| SettingsError::Parse {
                path: hub_path.clone(),
                msg: format!("feishu.domain: {msg}"),
            })?;
        }
        if let Some(ts) = &hub.tailscale.direct {
            crate::api::loopback::TailscaleDirectMode::parse(ts).map_err(|msg| {
                SettingsError::Parse {
                    path: hub_path.clone(),
                    msg: format!("tailscale.direct: {msg}"),
                }
            })?;
        }
        let owner = people.owner.unwrap_or_default();
        let owner_name = owner
            .name
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let owner_feishu = owner
            .ids
            .and_then(|i| i.feishu)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let has_channels_feishu = channels.feishu.is_some();
        let ch_feishu = channels.feishu.unwrap_or_default();
        let feishu_configured = has_channels_feishu
            || hub.feishu.observe.is_some()
            || hub.feishu.dm.is_some()
            || hub.feishu.owner_dm_chat.is_some()
            || hub.lark_cli.bin.is_some();
        let feishu_observe = hub.feishu.observe.or(ch_feishu.observe).unwrap_or(true);
        // DESIGN §读2.1 / §读2.2: 1-on-1 Feishu DMs with others default OFF unless explicitly enabled.
        let feishu_dm = hub.feishu.dm.or(ch_feishu.dm).unwrap_or(false);
        let feishu_mute_chats: std::collections::BTreeSet<String> = ch_feishu
            .mute_chats
            .into_iter()
            .chain(hub.feishu.mute_chats.iter().flatten().cloned())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        Ok(Self {
            owner_feishu,
            owner_name,
            feishu_mode: ch_feishu.mode.unwrap_or_default(),
            feishu_configured,
            feishu_observe,
            feishu_dm,
            feishu_mute_chats,
            hub,
            config_dir: dir,
            ut_home: home.root().to_owned(),
        })
    }

    /// `None` when `feishu.ack_reaction.enabled` is `false`.
    pub fn ack_reaction(&self) -> Option<crate::feishu::reaction::ReactionConfig> {
        let f = &self.hub.feishu.ack_reaction;
        if f.enabled == Some(false) {
            return None;
        }
        let pick = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let d = crate::feishu::reaction::ReactionConfig::default();
        Some(crate::feishu::reaction::ReactionConfig {
            working: pick(&f.emoji).unwrap_or(d.working),
            done: pick(&f.done_emoji),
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
            lease: d.lease,
        }
    }

    pub fn outbox_tick(&self) -> Duration {
        Duration::from_millis(self.hub.outbox.tick_ms.unwrap_or(30_000).max(50))
    }

    pub fn card_tick(&self) -> Duration {
        Duration::from_millis(self.hub.outbox.card_tick_ms.unwrap_or(30_000).max(50))
    }

    /// The one clock for timers and triage: `UT_TZ` > `hub.yaml` `tz` > system zone.
    pub fn timer_clock(&self) -> crate::timers::TimerClock {
        crate::timers::TimerClock::from_env_or(self.hub.tz.as_deref())
    }

    /// `clock` is [`Self::timer_clock`]: triage writes message times in the same zone the timers use,
    /// unless `triage.tz_offset_min` pins an offset.
    pub fn triage(&self, clock: &crate::timers::TimerClock) -> TriageConfig {
        let t = &self.hub.triage;
        let d = TriageConfig::default();
        let zone_offset = clock.tz.to_offset(jiff::Timestamp::now()).seconds() / 60;
        TriageConfig {
            batch: t.batch.unwrap_or(d.batch).max(1),
            tz_offset_min: t.tz_offset_min.unwrap_or(zone_offset),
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

    /// Whether `hub.yaml` explicitly enabled FCM push delivery (defaults to `false`).
    pub fn fcm_enabled(&self) -> bool {
        self.hub.fcm.enabled.unwrap_or(false)
    }

    /// Configured `tailscale.direct` mode in `hub.yaml`, if present (`auto`, `off`, or Tailscale IP).
    pub fn tailscale_direct(&self) -> Option<&str> {
        self.hub.tailscale.direct.as_deref()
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

    /// Whether the Feishu user observer is eligible to run on this hub (even if both `observe`
    /// and `dm` start off, so hot-enabling via Settings wakes it immediately).
    /// Whether the Feishu user-observer background task can be spawned at boot (sleeping silently
    /// until `feishu_observer_available && (feishu_observe || feishu_dm)` becomes true via hot-reload).
    pub fn feishu_observer_can_spawn(&self) -> bool {
        self.feishu_mode != FeishuMode::Shadow && cli_bin_available(&self.lark_cli_bin())
    }

    /// Whether the Feishu user-observer subsystem is available on this host (non-shadow, Feishu
    /// configured or bot active, and `lark-cli` resolvable).
    pub fn feishu_observer_available(&self, feishu_bot_on: bool) -> bool {
        if !self.feishu_observer_can_spawn() {
            return false;
        }
        feishu_bot_on || self.feishu_configured
    }

    /// Base config for [`FeishuUserObserver`] regardless of initial `observe`/`dm` toggle state.
    pub fn feishu_observer_base(
        &self,
        clock: &crate::timers::TimerClock,
    ) -> crate::feishu::observer::ObserverConfig {
        let d = crate::feishu::observer::ObserverConfig::default();
        let tz_offset_min = self
            .hub
            .triage
            .tz_offset_min
            .unwrap_or_else(|| clock.tz.to_offset(jiff::Timestamp::now()).seconds() / 60);
        let tz = self
            .hub
            .triage
            .tz_offset_min
            .is_none()
            .then(|| clock.tz.clone());
        crate::feishu::observer::ObserverConfig {
            bin: self.lark_cli_bin(),
            home: self.lark_cli_home(),
            timeout: self
                .hub
                .lark_cli
                .timeout_s
                .map_or(d.timeout, |s| Duration::from_secs(s.max(5))),
            owner_open_id: self.owner_feishu.clone(),
            owner_dm_chat: self.hub.feishu.owner_dm_chat.clone(),
            observe_groups: self.feishu_observe,
            observe_dm: self.feishu_dm,
            mute_chats: self.feishu_mute_chats.clone(),
            interval: self
                .hub
                .feishu
                .observer_interval_s
                .map_or(d.interval, |s| Duration::from_secs(s.max(10))),
            initial_lookback: self
                .hub
                .feishu
                .observer_lookback_s
                .map_or(d.initial_lookback, |s| Duration::from_secs(s.max(60))),
            overlap: d.overlap,
            tz_offset_min,
            tz,
        }
    }

    /// Owner-identity Feishu observer config (`None` in shadow mode, when disabled, when Feishu
    /// is not configured on this hub, or when `lark-cli` is not installed).
    pub fn feishu_observer(
        &self,
        clock: &crate::timers::TimerClock,
        feishu_bot_on: bool,
    ) -> Option<crate::feishu::observer::ObserverConfig> {
        if !self.feishu_observer_available(feishu_bot_on)
            || (!self.feishu_observe && !self.feishu_dm)
        {
            return None;
        }
        Some(self.feishu_observer_base(clock))
    }
}

/// Largest config file read.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// `None` when the file does not exist. Parse errors are redacted (they can quote a value).
fn read_yaml<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, SettingsError> {
    let bytes = match read_checked(path, MAX_CONFIG_BYTES, Strictness::NoForeignWrite) {
        Ok(Some(b)) => b,
        Ok(None) => return Ok(None),
        Err(e) => {
            return Err(SettingsError::Parse {
                path: path.to_owned(),
                msg: e.to_string(),
            });
        }
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| SettingsError::Parse {
        path: path.to_owned(),
        msg: "not UTF-8".into(),
    })?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_yaml_ng::from_str::<Option<T>>(text).map_err(|e| SettingsError::Parse {
        path: path.to_owned(),
        msg: Redactor::new(Vec::<String>::new()).redact(&e.to_string()),
    })
}

/// The app secret goes to this host: TLS only, except a loopback fake in tests and rehearsals.
fn check_domain(raw: &str) -> Result<(), String> {
    let u = url::Url::parse(raw.trim()).map_err(|e| format!("not a URL ({e})"))?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err("must not contain user info".into());
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err("must not contain a query or fragment".into());
    }
    let loopback = match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => return Err("needs a host".into()),
    };
    match u.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        s => Err(format!("must be https:// (got {s}://)")),
    }
}

pub(crate) fn cli_bin_available(bin: &Path) -> bool {
    if bin.as_os_str().is_empty() {
        return false;
    }
    if bin.components().count() > 1 {
        return bin.is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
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
        assert_eq!(s.owner_name, None);
        assert_eq!(s.feishu_mode, FeishuMode::Live);
        assert_eq!(s.cardkit(), StreamConfig::default());
        assert_eq!(s.lark_cli_home(), dir.path().join("lark"));
        assert_eq!(
            s.ack_reaction(),
            Some(crate::feishu::reaction::ReactionConfig::default())
        );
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
        assert_eq!(s.owner_name.as_deref(), Some("Fake Owner"));
        assert_eq!(s.feishu_mode, FeishuMode::Shadow);
        assert_eq!(s.cardkit().min_interval, Duration::from_millis(250));
        assert_eq!(s.outbox_tick(), Duration::from_millis(500));
        assert_eq!(s.sender().max_attempts, 2);
        assert_eq!(s.triage_interval(), Duration::from_secs(5));
        assert_eq!(
            s.triage(&crate::timers::TimerClock::default())
                .owner_ref
                .as_deref(),
            Some("ou_fake_owner")
        );
    }

    #[test]
    fn ack_reaction_can_be_turned_off_or_changed() {
        let (_d, home) = home_with(&[(
            "hub.yaml",
            "feishu:\n  ack_reaction: { emoji: Typing, done_emoji: DONE }\n",
        )]);
        let r = Settings::load(&home).unwrap().ack_reaction().unwrap();
        assert_eq!(
            (r.working.as_str(), r.done.as_deref()),
            ("Typing", Some("DONE"))
        );
        let (_d, home) =
            home_with(&[("hub.yaml", "feishu:\n  ack_reaction: { enabled: false }\n")]);
        assert_eq!(Settings::load(&home).unwrap().ack_reaction(), None);
        let (_d, home) = home_with(&[("hub.yaml", "feishu:\n  ack_reaction: { emojii: x }\n")]);
        assert!(Settings::load(&home).is_err(), "typos are refused");
    }

    #[test]
    fn non_ascii_keys_give_a_clean_error_not_a_panic() {
        let (_d, home) = home_with(&[("hub.yaml", "飞书:\n  域名: 机器人\n")]);
        let e = Settings::load(&home).unwrap_err().to_string();
        assert!(e.contains("hub.yaml"), "{e}");
        let (_d, home) = home_with(&[("people.yaml", "owner: 机器人不在群里 [\n")]);
        let e = Settings::load(&home).unwrap_err().to_string();
        assert!(e.contains("people.yaml"), "{e}");
    }

    #[test]
    fn feishu_domain_must_be_https_without_userinfo() {
        for (d, ok) in [
            ("https://open.feishu.example", true),
            ("http://127.0.0.1:9", true),
            ("http://localhost:9", true),
            ("http://[::1]:9", true),
            ("http://open.feishu.example", false),
            ("https://user:pw@localhost", false),
            ("https://x@localhost", false),
            ("https://open.feishu.example/?a=b", false),
            ("ftp://open.feishu.example", false),
            ("not a url", false),
        ] {
            let (_d, home) = home_with(&[("hub.yaml", &format!("feishu:\n  domain: \"{d}\"\n"))]);
            let r = Settings::load(&home);
            assert_eq!(r.is_ok(), ok, "{d}: {r:?}");
            if let Err(e) = r {
                assert!(!e.to_string().contains("pw@"), "{e}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn writable_or_linked_config_files_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let (d, home) = home_with(&[("hub.yaml", "outbox: { tick_ms: 500 }\n")]);
        let p = home.config_dir().join("hub.yaml");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o666)).unwrap();
        let e = Settings::load(&home).unwrap_err().to_string();
        assert!(e.contains("hub.yaml") && e.contains("writable"), "{e}");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Settings::load(&home).is_ok());
        let other = d.path().join("elsewhere.yaml");
        std::fs::write(&other, "owner: { ids: { feishu: ou_fake_other } }\n").unwrap();
        std::os::unix::fs::symlink(&other, home.config_dir().join("people.yaml")).unwrap();
        let e = Settings::load(&home).unwrap_err().to_string();
        assert!(e.contains("people.yaml") && e.contains("symlink"), "{e}");
    }

    #[test]
    fn hub_yaml_typos_are_refused_with_the_file_named() {
        let (_d, home) = home_with(&[("hub.yaml", "feishu:\n  domian: http://x\n")]);
        let e = Settings::load(&home).unwrap_err().to_string();
        assert!(e.contains("hub.yaml"), "{e}");
    }

    #[test]
    fn tailscale_direct_setting_validates_strictly() {
        for (val, ok) in [
            ("auto", true),
            ("off", true),
            ("100.64.0.10", true),
            ("100.64.0.10:17860", true),
            ("[fd7a:115c:a1e0::1]:17860", true),
            ("0.0.0.0:17860", false),
            ("127.0.0.1:17860", false),
            ("192.168.1.5:17860", false),
            ("100.100.100.100:17860", false),
        ] {
            let (_d, home) =
                home_with(&[("hub.yaml", &format!("tailscale:\n  direct: \"{val}\"\n"))]);
            let r = Settings::load(&home);
            assert_eq!(r.is_ok(), ok, "{val}: {r:?}");
            if ok {
                assert_eq!(r.unwrap().tailscale_direct(), Some(val));
            }
        }
    }
}
