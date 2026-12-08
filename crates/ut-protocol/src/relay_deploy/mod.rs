//! Relay wire contract shared by `ut-relay` and its endpoints (hub, node, desktop/Android client).
//!
//! - Peers (devices and nodes) open one WebSocket per session on `/v1/peer/<hub_id>/<channel_id>`;
//!   every binary message is one [`crate::frame::Envelope`], forwarded verbatim.
//! - The hub keeps one WebSocket on `/v1/hub` that carries every session of that hub; each message is
//!   a [`link`] frame tagged with the session's `channel_id` (ordering, sync and credit rules there).
//! - `hub_id` is derived from the hub's Noise static public key (the key in the pairing code), so a
//!   relay can only route a peer to the hub it asked for, and Noise NK proves it end to end (12 §7.2 G5).
//!
//! The relay never sees keys or plaintext; it only checks envelope headers and its own limits.
//!
//! # Connecting a peer (node, desktop, Android)
//!
//! 1. `hub_id = derive_hub_id(&hub_static_pub)` from the pairing code; key caches by it.
//! 2. Pick a random [`ChannelId`] per Noise session; dial `wss://<relay><peer_path(&hub_id, cid)>`.
//! 3. Keep the [`HEADER_RESUME`] value from the upgrade response. After a drop, redial the same path
//!    with that header: the same token back means the session (and its Noise state) continues; a
//!    different token means the relay started a new session, so run the handshake again.
//! 4. Send Noise message 1 as the only frame (≤ [`MAX_FIRST_FRAME_BYTES`]) and wait for message 2;
//!    the relay holds anything else until the hub has answered.
//! 5. Close codes in [`close`]: `SESSION_GONE` → new channel and handshake; `REPLACED` → another
//!    connection holds the session, don't fight it; `HUB_OFFLINE`/`TRY_AGAIN`/`SLOW`/`IDLE` → back
//!    off and retry (resume while the token is valid).
//!
//! # Connecting the hub
//!
//! Dial `wss://<relay>/v1/hub` with [`HEADER_HUB_ID`] and `Authorization: Bearer <relay token>`,
//! then follow [`link`]: reset every [`link::SendWindow`] on registration, rebuild the session table
//! from the sync up to `Synced`, and spend one credit per `Data`.

pub mod link;

use sha2::{Digest, Sha256};

use crate::api::types::HubId;
use crate::frame::ChannelId;
use crate::noise::NOISE_KEY_LEN;

/// Hub registration route.
pub const HUB_PATH: &str = "/v1/hub";
/// Peer session route prefix: `/v1/peer/<hub_id>/<channel_id>`.
pub const PEER_PATH_PREFIX: &str = "/v1/peer/";
/// Plain-HTTP liveness probe (no WebSocket).
pub const HEALTH_PATH: &str = "/healthz";

/// Header the hub sends on `/v1/hub` naming the `hub_id` it registers.
pub const HEADER_HUB_ID: &str = "x-ut-hub-id";
/// Upgrade response header carrying a session's resume token (32 lowercase hex); peers echo it on
/// the request when reconnecting the same `channel_id`.
pub const HEADER_RESUME: &str = "x-ut-resume";
/// Set by a reverse proxy on loopback; only trusted when the TCP peer is loopback.
pub const HEADER_REAL_IP: &str = "x-real-ip";

/// Domain separator for [`derive_hub_id`].
pub const HUB_ID_CONTEXT: &[u8] = b"ut-hub-id/1";
/// `hub_id` length in raw bytes before hex encoding (128 bits is plenty for a fingerprint label).
pub const HUB_ID_BYTES: usize = 16;
/// Resume token length in raw bytes (hex on the wire).
pub const RESUME_TOKEN_BYTES: usize = 16;
/// Largest envelope a peer may send before the hub's first reply (Noise message 1 plus slack);
/// later frames wait until the hub answers, so an unanswered session can't push data.
pub const MAX_FIRST_FRAME_BYTES: usize = 4096;

/// WebSocket close codes the relay sends to peers. Hub-chosen codes pass through when they are
/// `1000` or `4000..=4999` (see [`sanitize_close`]).
pub mod close {
    /// Hub not registered, or did not come back within the hub grace period.
    pub const HUB_OFFLINE: u16 = 4404;
    /// The hub did not answer a new session (Noise message 2) in time.
    pub const FIRST_REPLY_TIMEOUT: u16 = 4408;
    /// Another connection took over this session (resume) or this hub registration.
    pub const REPLACED: u16 = 4409;
    /// No frame (not even a pong) inside the idle window.
    pub const IDLE: u16 = 4410;
    /// The far side could not keep up; reconnect and resume.
    pub const SLOW: u16 = 4429;
    /// Hub id no longer listed in the relay config.
    pub const UNLISTED: u16 = 4403;
    /// Relay shutting down.
    pub const GOING_AWAY: u16 = 1001;
    /// Malformed frame or envelope.
    pub const PROTOCOL: u16 = 1002;
    /// Text frame on a binary-only link.
    pub const UNSUPPORTED: u16 = 1003;
    /// Normal end of a session.
    pub const NORMAL: u16 = 1000;
    /// The session a resume token named is gone; handshake again on a new channel.
    pub const SESSION_GONE: u16 = 4411;
    /// Per-hub session cap reached; try later.
    pub const TRY_AGAIN: u16 = 1013;
}

/// Longest close reason the relay forwards (WebSocket allows 123 bytes; keep logs short).
pub const MAX_CLOSE_REASON_BYTES: usize = 32;

/// Derives the hub's `hub_id` from its Noise static public key:
/// lowercase hex of `sha256("ut-hub-id/1" || pubkey)[..16]`.
///
/// Clients isolate caches, drafts and cursors by this value and never silently switch to another (G5).
#[must_use]
pub fn derive_hub_id(hub_static_pub: &[u8; NOISE_KEY_LEN]) -> HubId {
    let mut h = Sha256::new();
    h.update(HUB_ID_CONTEXT);
    h.update(hub_static_pub);
    let digest = h.finalize();
    HubId(to_hex(&digest[..HUB_ID_BYTES]))
}

/// `true` when `s` is a canonical `hub_id` (32 lowercase hex chars), the only form the relay routes.
#[must_use]
pub fn is_canonical_hub_id(s: &str) -> bool {
    is_lower_hex(s, HUB_ID_BYTES * 2)
}

/// `true` when `s` is a canonical resume token (32 lowercase hex chars).
#[must_use]
pub fn is_canonical_resume_token(s: &str) -> bool {
    is_lower_hex(s, RESUME_TOKEN_BYTES * 2)
}

/// Builds the peer route for one session.
#[must_use]
pub fn peer_path(hub_id: &HubId, channel_id: ChannelId) -> String {
    format!("{PEER_PATH_PREFIX}{}/{channel_id}", hub_id.0)
}

/// Parses `/v1/peer/<hub_id>/<channel_id>`; rejects anything non-canonical so routing is unambiguous.
#[must_use]
pub fn parse_peer_path(path: &str) -> Option<(HubId, ChannelId)> {
    let tail = path.strip_prefix(PEER_PATH_PREFIX)?;
    let (hub, channel) = tail.split_once('/')?;
    if !is_canonical_hub_id(hub) || channel.contains('/') {
        return None;
    }
    let channel_id = channel.parse().ok()?;
    Some((HubId(hub.to_owned()), channel_id))
}

/// SHA-256 of a hub's relay registration token; the relay config stores only this digest
/// (`printf %s "$TOKEN" | sha256sum`).
#[must_use]
pub fn relay_token_digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Maps a hub-chosen close to what the relay forwards to the peer: only `1000` and
/// `4000..=4999` pass; reasons must be `[a-z_]{1,32}` or are dropped.
#[must_use]
pub fn sanitize_close(code: u16, reason: &str) -> (u16, &str) {
    let code = if code == close::NORMAL || (4000..=4999).contains(&code) {
        code
    } else {
        close::NORMAL
    };
    let ok = !reason.is_empty()
        && reason.len() <= MAX_CLOSE_REASON_BYTES
        && reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    (code, if ok { reason } else { "" })
}

/// Lowercase hex encoding (kept local: two call sites don't justify a dependency).
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_id_is_stable_canonical_and_key_bound() {
        let a = derive_hub_id(&[7; 32]);
        assert_eq!(a, derive_hub_id(&[7; 32]));
        assert!(is_canonical_hub_id(&a.0));
        assert_ne!(a, derive_hub_id(&[8; 32]));
    }

    #[test]
    fn peer_path_round_trips_and_rejects_non_canonical() {
        let hub = derive_hub_id(&[1; 32]);
        let cid = ChannelId::from_bytes([0xab; 16]);
        let path = peer_path(&hub, cid);
        assert_eq!(parse_peer_path(&path), Some((hub.clone(), cid)));
        assert_eq!(parse_peer_path(&path.to_uppercase()), None);
        assert_eq!(parse_peer_path(&format!("{path}/x")), None);
        assert_eq!(
            parse_peer_path(&format!("{PEER_PATH_PREFIX}{}", hub.0)),
            None
        );
        assert_eq!(parse_peer_path("/v1/peer/../../etc/passwd"), None);
    }

    #[test]
    fn hub_close_codes_are_sanitized() {
        assert_eq!(sanitize_close(4001, "auth"), (4001, "auth"));
        assert_eq!(sanitize_close(1011, "x"), (1000, "x"));
        assert_eq!(sanitize_close(4000, "Bad Reason!"), (4000, ""));
        assert_eq!(sanitize_close(1000, &"a".repeat(33)), (1000, ""));
    }
}
