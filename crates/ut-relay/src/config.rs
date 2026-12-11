//! `relay.yaml`: instance config. Lives on the server (`/etc/ut/relay.yaml`), never in the repo.
//!
//! ```yaml
//! listen: 127.0.0.1:7840
//! trust_proxy: true            # honour X-Real-IP only when the TCP peer is loopback (nginx in front)
//! hubs:
//!   - hub_id: <32 hex, derive_hub_id(hub static pubkey)>
//!     token_sha256: <64 hex, sha256 of the hub's relay token>
//! limits: { ... }              # every key optional; defaults protect the relay, they don't limit the owner
//! ```

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use serde::Deserialize;
use ut_protocol::api::types::HubId;
use ut_protocol::relay_deploy::is_canonical_hub_id;

/// Default loopback port (same as the TS relay, so nginx config carries over).
pub const DEFAULT_RELAY_PORT: u16 = 7840;

/// Errors loading `relay.yaml`; messages name the key, never the value (tokens stay out of logs).
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("relay.yaml: {0}")]
    Parse(String),
    #[error("relay.yaml: {0}")]
    Invalid(String),
}

/// Self-protection limits. Defaults follow the TS relay where it had one (proven in W2 smoke tests).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// All sockets (hub links + peers + handshakes in progress).
    pub max_connections: usize,
    /// Hubs registered at once (online or within hub grace).
    pub max_hubs: usize,
    /// Live + detached sessions per hub (devices and nodes).
    pub max_sessions_per_hub: usize,
    /// New connections per IP per minute (token bucket).
    pub conn_per_min: u32,
    /// This many auth failures from one IP inside `auth_fail_window_s` bans it for `ban_s`.
    pub auth_fail_max: u32,
    pub auth_fail_window_s: u64,
    pub ban_s: u64,
    /// TCP accept → WebSocket upgrade done.
    pub handshake_timeout_ms: u64,
    /// After `Open`, the hub must send its first `Data` (Noise message 2) within this.
    pub first_reply_ms: u64,
    /// A peer whose socket dropped may resume its session within this.
    pub resume_grace_s: u64,
    /// Sessions survive a hub link drop for this long, paused, waiting for it to re-register.
    pub hub_grace_s: u64,
    /// Keepalive ping period; a side silent for two periods is dropped.
    pub ping_s: u64,
    /// Peer → hub bytes per session, sustained and burst.
    pub session_bytes_per_s: u64,
    pub session_burst_bytes: u64,
    /// Frames queued towards one peer (≈ 64 KiB each); also the hub's credit window per session.
    pub peer_queue_frames: usize,
    /// Data frames queued towards one hub link; full = peers pause (backpressure, no buffering).
    /// Lifecycle frames queue behind these, so this also bounds how late a hub hears `Open`:
    /// 32 × 64 KiB = 2 MiB, about 2 s on a hub link reading 1 MiB/s (the first-reply clock only
    /// starts once `Open` is written, so a slow link delays a new session but can't time it out).
    pub hub_queue_frames: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 2048,
            max_hubs: 16,
            max_sessions_per_hub: 512,
            conn_per_min: 20,
            auth_fail_max: 10,
            auth_fail_window_s: 600,
            ban_s: 3600,
            handshake_timeout_ms: 10_000,
            first_reply_ms: 10_000,
            resume_grace_s: 30,
            hub_grace_s: 15,
            ping_s: 25,
            session_bytes_per_s: 4_000_000,
            session_burst_bytes: 16_000_000,
            peer_queue_frames: 256,
            hub_queue_frames: 32,
        }
    }
}

impl Limits {
    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        let checks: [(&str, u64); 16] = [
            ("max_connections", self.max_connections as u64),
            ("max_hubs", self.max_hubs as u64),
            ("max_sessions_per_hub", self.max_sessions_per_hub as u64),
            ("conn_per_min", u64::from(self.conn_per_min)),
            ("auth_fail_max", u64::from(self.auth_fail_max)),
            ("auth_fail_window_s", self.auth_fail_window_s),
            ("ban_s", self.ban_s),
            ("handshake_timeout_ms", self.handshake_timeout_ms),
            ("first_reply_ms", self.first_reply_ms),
            ("resume_grace_s", self.resume_grace_s),
            ("hub_grace_s", self.hub_grace_s),
            ("ping_s", self.ping_s),
            ("session_bytes_per_s", self.session_bytes_per_s),
            ("session_burst_bytes", self.session_burst_bytes),
            ("peer_queue_frames", self.peer_queue_frames as u64),
            ("hub_queue_frames", self.hub_queue_frames as u64),
        ];
        for (key, v) in checks {
            if v == 0 {
                return Err(ConfigError::Invalid(format!(
                    "limits.{key} must be a positive number"
                )));
            }
        }
        Ok(())
    }

    pub(crate) const fn first_reply(&self) -> Duration {
        Duration::from_millis(self.first_reply_ms)
    }
    pub(crate) const fn resume_grace(&self) -> Duration {
        Duration::from_secs(self.resume_grace_s)
    }
    pub(crate) const fn hub_grace(&self) -> Duration {
        Duration::from_secs(self.hub_grace_s)
    }
    pub(crate) const fn ping(&self) -> Duration {
        Duration::from_secs(self.ping_s)
    }
    /// Two ping periods: longest a socket may stay silent, or take to accept one write.
    pub(crate) const fn idle(&self) -> Duration {
        Duration::from_secs(self.ping_s.saturating_mul(2))
    }
    pub(crate) const fn handshake_timeout(&self) -> Duration {
        Duration::from_millis(self.handshake_timeout_ms)
    }
}

/// A hub allowed to register, and the SHA-256 of its relay token.
#[derive(Clone, PartialEq, Eq)]
pub struct HubEntry {
    pub hub_id: HubId,
    pub token_sha256: [u8; 32],
}

impl std::fmt::Debug for HubEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The digest is not the token, but keep it out of debug output anyway.
        f.debug_struct("HubEntry")
            .field("hub_id", &self.hub_id)
            .finish_non_exhaustive()
    }
}

/// Runtime configuration for [`crate::RelayServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayConfig {
    pub bind_addr: SocketAddr,
    pub trust_proxy: bool,
    pub hubs: Vec<HubEntry>,
    pub limits: Limits,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_RELAY_PORT),
            trust_proxy: true,
            hubs: Vec::new(),
            limits: Limits::default(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    listen: Option<SocketAddr>,
    #[serde(default)]
    trust_proxy: Option<bool>,
    #[serde(default)]
    hubs: Vec<FileHub>,
    #[serde(default)]
    limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileHub {
    hub_id: String,
    token_sha256: String,
}

impl RelayConfig {
    /// Parses and validates `relay.yaml` text.
    pub fn from_yaml(text: &str) -> Result<Self, ConfigError> {
        // serde_yaml_ng errors can quote the offending scalar; report only the location.
        let file: FileConfig = serde_yaml_ng::from_str(text).map_err(|e| {
            ConfigError::Parse(match e.location() {
                Some(loc) => format!("invalid at line {} column {}", loc.line(), loc.column()),
                None => "invalid document".to_owned(),
            })
        })?;
        file.limits.validate()?;
        let mut seen = HashSet::new();
        let mut hubs = Vec::with_capacity(file.hubs.len());
        for (i, h) in file.hubs.into_iter().enumerate() {
            if !is_canonical_hub_id(&h.hub_id) {
                return Err(ConfigError::Invalid(format!(
                    "hubs[{i}].hub_id is not 32 lowercase hex chars"
                )));
            }
            let Some(token_sha256) = parse_hex32(&h.token_sha256) else {
                return Err(ConfigError::Invalid(format!(
                    "hubs[{i}].token_sha256 is not 64 lowercase hex chars"
                )));
            };
            if !seen.insert(h.hub_id.clone()) {
                return Err(ConfigError::Invalid(format!(
                    "hubs[{i}].hub_id is listed twice"
                )));
            }
            hubs.push(HubEntry {
                hub_id: HubId(h.hub_id),
                token_sha256,
            });
        }
        let defaults = Self::default();
        Ok(Self {
            bind_addr: file.listen.unwrap_or(defaults.bind_addr),
            trust_proxy: file.trust_proxy.unwrap_or(defaults.trust_proxy),
            hubs,
            limits: file.limits,
        })
    }
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_val(s.as_bytes()[i * 2])?;
        let lo = hex_val(s.as_bytes()[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HUB: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn empty_file_gives_defaults() {
        let c = RelayConfig::from_yaml("{}").unwrap();
        assert_eq!(c, RelayConfig::default());
    }

    #[test]
    fn full_file_parses() {
        let text = format!(
            "listen: 127.0.0.1:9000\ntrust_proxy: false\nhubs:\n  - hub_id: {HUB}\n    token_sha256: {}\nlimits:\n  conn_per_min: 5\n",
            "ab".repeat(32)
        );
        let c = RelayConfig::from_yaml(&text).unwrap();
        assert_eq!(c.bind_addr.port(), 9000);
        assert!(!c.trust_proxy);
        assert_eq!(c.hubs[0].hub_id.0, HUB);
        assert_eq!(c.hubs[0].token_sha256, [0xab; 32]);
        assert_eq!(c.limits.conn_per_min, 5);
        assert_eq!(c.limits.ping_s, Limits::default().ping_s);
    }

    #[test]
    fn bad_values_name_the_key_not_the_value() {
        let secretish = "zz".repeat(32);
        let text = format!("hubs:\n  - hub_id: {HUB}\n    token_sha256: {secretish}\n");
        let err = RelayConfig::from_yaml(&text).unwrap_err().to_string();
        assert!(err.contains("hubs[0].token_sha256"), "{err}");
        assert!(!err.contains(&secretish));

        let err = RelayConfig::from_yaml("limits:\n  ping_s: 0\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("limits.ping_s"), "{err}");

        assert!(RelayConfig::from_yaml("limits:\n  nope: 1\n").is_err());
        let dup = format!(
            "hubs:\n  - {{hub_id: {HUB}, token_sha256: {t}}}\n  - {{hub_id: {HUB}, token_sha256: {t}}}\n",
            t = "ab".repeat(32)
        );
        assert!(
            RelayConfig::from_yaml(&dup)
                .unwrap_err()
                .to_string()
                .contains("twice")
        );
    }
}
