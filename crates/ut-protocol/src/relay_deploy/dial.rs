//! Peer-side dialing rules shared by `ut-node` and `ut-client`, so both ends read the frozen relay
//! contract (module docs above) the same way. Local helpers like [`super::spool`]: **not wire**,
//! free to change.
//!
//! - [`peer_url`]: a pairing link's `relay=` is either a relay base URL (the relay routes by
//!   `hub_id`) or the hub's own loopback entry ([`LOOPBACK_API_PATH`], one socket = one session,
//!   nothing to route or resume).
//! - [`on_close`] / [`on_http`]: what a peer does after a drop or a refused upgrade.
//! - [`check_hub_id`]: the `hub_id` a hub claims must be [`super::derive_hub_id`] of the key the
//!   peer pinned (G5); checked before signing anything for it.

use std::time::Duration;

use crate::api::types::HubId;
use crate::frame::ChannelId;
use crate::noise::NOISE_KEY_LEN;

use super::{close, derive_hub_id, peer_path};

/// Path of the hub's own loopback entry (`ut-hub` `UT_LOOPBACK`). A pairing link pointing here
/// dials the hub directly; anything else is a relay base URL.
pub const LOOPBACK_API_PATH: &str = "/v1/api";

/// Wait at least this long after a 429 / 503 / unlisted status (the relay's rate bucket refills
/// one connection per 3 s).
pub const MIN_BACKOFF_BUSY: Duration = Duration::from_secs(3);
/// Wait at least this long after a 401 / 403; not subject to [`MAX_BACKOFF`].
pub const MIN_BACKOFF_AUTH: Duration = Duration::from_secs(60);
/// Exponential backoff cap for everything else.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// `true` when `base` names the hub's loopback entry rather than a relay.
#[must_use]
pub fn is_direct(base: &str) -> bool {
    path_of(base).trim_end_matches('/') == LOOPBACK_API_PATH
}

/// The URL to dial for one session on `channel_id`: the relay's `/v1/peer/<hub_id>/<channel_id>`,
/// or `base` itself for the hub's loopback entry.
#[must_use]
pub fn peer_url(base: &str, hub_id: &HubId, channel_id: ChannelId) -> String {
    if is_direct(base) {
        return base.to_owned();
    }
    let root = base.trim_end_matches('/');
    format!("{root}{}", peer_path(hub_id, channel_id))
}

/// What a peer does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerAction {
    /// Redial the same path with the resume token (only if the handshake was complete).
    Resume,
    /// Drop the Noise state and token; handshake again on a new random channel.
    NewChannel,
    /// Retrying can't help without a fix (bad URL, malformed request).
    Stop,
}

/// After a socket ends after `101`. `None` = no close frame (EOF, reset, idle timeout of our own).
///
/// 4409 is treated as *new channel*: a peer that keeps one socket per session never has a newer
/// one of its own in flight when it reads it.
#[must_use]
pub fn on_close(code: Option<u16>) -> PeerAction {
    match code {
        None | Some(close::GOING_AWAY | close::IDLE) => PeerAction::Resume,
        _ => PeerAction::NewChannel,
    }
}

/// After a refused upgrade (HTTP status before `101`): the action and the least wait before it.
#[must_use]
pub fn on_http(status: u16) -> (PeerAction, Duration) {
    match status {
        400 | 404 => (PeerAction::Stop, Duration::ZERO),
        409 => (PeerAction::NewChannel, Duration::ZERO),
        401 | 403 => (PeerAction::NewChannel, MIN_BACKOFF_AUTH),
        // 429, 503 and anything not from the relay (a proxy's 502/504): back off, same plan.
        _ => (PeerAction::Resume, MIN_BACKOFF_BUSY),
    }
}

/// Full-jitter exponential backoff: `attempt` 0 → up to 1 s, doubling to [`MAX_BACKOFF`], never
/// below `floor`. `jitter` is any value in `0.0..=1.0` (callers bring their own randomness).
#[must_use]
pub fn backoff(attempt: u32, floor: Duration, jitter: f64) -> Duration {
    let cap = Duration::from_secs(1u64 << attempt.min(6)).min(MAX_BACKOFF);
    cap.mul_f64(jitter.clamp(0.0, 1.0)).max(floor)
}

/// `Err(derived)` when `claimed` is not the `hub_id` of `hub_static_pub`.
pub fn check_hub_id(hub_static_pub: &[u8; NOISE_KEY_LEN], claimed: &HubId) -> Result<(), HubId> {
    let derived = derive_hub_id(hub_static_pub);
    if &derived == claimed {
        Ok(())
    } else {
        Err(derived)
    }
}

/// Path part of a `ws://` / `wss://` URL (empty when there is none). No `url` dependency here:
/// query strings are not allowed on relay routes anyway.
fn path_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    rest.find('/').map_or("", |i| &rest[i..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_base_gets_peer_path_and_loopback_entry_is_dialled_as_is() {
        let hub = derive_hub_id(&[9; 32]);
        let cid = ChannelId::from_bytes([0x11; 16]);
        assert_eq!(
            peer_url("wss://relay.example.invalid/", &hub, cid),
            format!("wss://relay.example.invalid/v1/peer/{}/{cid}", hub.0)
        );
        assert_eq!(
            peer_url("ws://127.0.0.1:7841", &hub, cid),
            format!("ws://127.0.0.1:7841/v1/peer/{}/{cid}", hub.0)
        );
        assert_eq!(
            peer_url("ws://127.0.0.1:7840/v1/api", &hub, cid),
            "ws://127.0.0.1:7840/v1/api"
        );
        assert!(is_direct("ws://[::1]:7840/v1/api/"));
        assert!(!is_direct("wss://relay.example.invalid"));
    }

    #[test]
    fn close_and_http_actions_follow_the_contract() {
        assert_eq!(on_close(None), PeerAction::Resume);
        assert_eq!(on_close(Some(close::GOING_AWAY)), PeerAction::Resume);
        assert_eq!(on_close(Some(close::IDLE)), PeerAction::Resume);
        for c in [
            close::NORMAL,
            close::PROTOCOL,
            close::HUB_OFFLINE,
            close::FIRST_REPLY_TIMEOUT,
            close::REPLACED,
            close::SESSION_GONE,
            close::SLOW,
            4001,
        ] {
            assert_eq!(on_close(Some(c)), PeerAction::NewChannel, "{c}");
        }
        assert_eq!(on_http(404).0, PeerAction::Stop);
        assert_eq!(on_http(409), (PeerAction::NewChannel, Duration::ZERO));
        assert_eq!(on_http(401).1, MIN_BACKOFF_AUTH);
        assert_eq!(on_http(502), (PeerAction::Resume, MIN_BACKOFF_BUSY));
    }

    #[test]
    fn backoff_is_capped_and_floored() {
        assert_eq!(backoff(0, Duration::ZERO, 1.0), Duration::from_secs(1));
        assert_eq!(backoff(20, Duration::ZERO, 1.0), MAX_BACKOFF);
        assert_eq!(backoff(20, MIN_BACKOFF_AUTH * 2, 0.0), MIN_BACKOFF_AUTH * 2);
        assert_eq!(backoff(3, MIN_BACKOFF_BUSY, 0.0), MIN_BACKOFF_BUSY);
    }

    #[test]
    fn hub_id_must_derive_from_the_pinned_key() {
        let key = [5; 32];
        assert!(check_hub_id(&key, &derive_hub_id(&key)).is_ok());
        assert_eq!(
            check_hub_id(&key, &HubId("ab".repeat(16))),
            Err(derive_hub_id(&key))
        );
    }
}
