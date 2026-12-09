//! Relay wire contract shared by `ut-relay` and its endpoints: the hub, and peers (node, desktop,
//! Android). Frozen once merged: later versions only add (constants, close codes, link tags behind
//! [`HEADER_LINK_VERSION`]); nothing here changes meaning.
//!
//! - A peer opens one WebSocket per Noise session on `/v1/peer/<hub_id>/<channel_id>`; every binary
//!   message is one [`crate::frame::Envelope`] for that `channel_id`, forwarded verbatim.
//! - The hub keeps one WebSocket on [`HUB_PATH`] carrying all its sessions as [`link`] frames.
//! - `hub_id` = [`derive_hub_id`] of the hub's Noise static key (the key in the pairing code): the
//!   relay can only route a peer to the hub it named, and Noise NK proves that hub end to end (G5).
//!
//! The relay holds no keys and no history. It checks envelope headers and its own limits, and it
//! does **not** guarantee delivery across a reconnect (see *Loss and reconciliation*).
//!
//! # Peer: connect
//!
//! 1. `hub_id = derive_hub_id(&hub_static_pub)`; caches, drafts and cursors are keyed by it.
//! 2. New session = new random [`ChannelId`] (`ChannelId::random`; all-zero is refused). Dial
//!    `wss://<relay><peer_path(&hub_id, cid)>`: no query string, no [`HEADER_RESUME`].
//! 3. On `101` keep the [`HEADER_RESUME`] token from the response (32 lowercase hex) next to the
//!    Noise state; it is the only proof the session is yours.
//! 4. Send Noise message 1 as the only frame (≤ [`MAX_FIRST_FRAME_BYTES`]) and wait for message 2.
//!    The relay holds any further frame until the hub's first reply, and ends the session with
//!    [`close::FIRST_REPLY_TIMEOUT`] if the hub hasn't replied `first_reply_ms` (10 s) after it
//!    was told about the session.
//! 5. Read the socket continuously for the whole session (see *Keepalive*).
//!
//! # Peer: resume
//!
//! After a drop without a close code, or with a code whose action below is *resume*, redial the
//! **same** path with `x-ut-resume: <token>` within `resume_grace_s` (30 s):
//!
//! - `101` echoing the same token: the same session; keep the Noise state, then reconcile.
//! - `101` then close [`close::SESSION_GONE`] (4411): the session is gone; start over on a new
//!   channel. A `101` echoing a *different* token means the same (this relay never sends one).
//! - HTTP `409`: someone holds that channel with another token; start over on a new channel.
//!
//! *Start over on a new channel* = drop the old Noise state and token, pick a new random
//! `ChannelId`, handshake again, reconcile. Never handshake again on the old channel id.
//!
//! A newer socket of yours takes the session over; the relay closes the older one (if still open)
//! with [`close::REPLACED`]. A 4409 on a socket you already replaced is expected: don't touch the
//! session or its Noise state because of it.
//!
//! # Loss and reconciliation
//!
//! Frames in flight when a socket drops are lost, in both directions:
//!
//! - peer → hub: what the peer wrote that the relay had not read yet;
//! - hub → peer: what was queued in the relay or the kernel for the dead socket, plus every `Data`
//!   the hub sends while the session is `Detached` (dropped; see [`link`] for its credit).
//!
//! A hub link drop loses the same on the link (relay → hub frames queued on the old link, hub →
//! relay frames in flight) while every peer socket stays up and notices nothing. In all cases the
//! hub gets a `Resumed` for the session: from the peer's reconnect, from a takeover (no `Detached`
//! before it), or from the registration sync. So:
//!
//! - **Hub**: on every `Resumed` reconcile that session at once. A hub with no Noise state for it
//!   (restarted, already dropped it) answers `Close` with [`close::SESSION_GONE`] instead; the
//!   relay forwards 4411 and the peer starts over on a new channel. `/api/v1`: send a `Beat` with
//!   the current `seq` right away. `/node/v1`: send `HeartbeatAck` right away and re-send every
//!   `NodeCommand` without a `CommandResult` (the node runs a command id once).
//! - **Peer**: after its own resume, and on every `Beat` / `HeartbeatAck` (the peer can't see a
//!   hub-side re-registration), assume anything unanswered was lost. `/api/v1`: a `Beat.seq` past
//!   the cursor → `Subscribe { after: cursor }`; re-send every request without a reply (writes are
//!   idempotent by `client_op_id`, queries are reads); `Delta` gaps wait for the next `Snapshot`.
//!   Uploads continue from the first chunk without a reply (*Large payloads*, G3).
//! - **Half-reassembled messages**: a message sealed into several envelopes can lose some of them.
//!   `SecureChannel` keeps the parts (at most `DEFAULT_MAX_INFLIGHT_MESSAGES` such messages, then
//!   `TooManyInflightMessages`). Keep messages that may be in flight at a resume to one envelope
//!   (G3 chunks are sized for that), and treat `TooManyInflightMessages` as *start over on a new
//!   channel*.
//!
//! # Keepalive
//!
//! The relay pings every socket every `ping_s` (25 s). A socket it hears nothing from (no frame,
//! not even a pong) for two periods (50 s) is closed with [`close::IDLE`]; one that doesn't accept
//! a write for 50 s is dropped. WebSocket libraries answer pings only while the socket is being
//! read, so read continuously, even when idle. Peers may ping too; it counts as traffic.
//!
//! # Upgrade refusals (HTTP, before `101`)
//!
//! | status | route | meaning | do |
//! |---|---|---|---|
//! | 400 | any | query string, or malformed `x-ut-resume` | fix the client |
//! | 401 | hub | unknown `x-ut-hub-id` or wrong token; counts toward a ban | fix config; retry ≥ 60 s |
//! | 403 | hub | this IP is banned after repeated wrong tokens (the right token still works) | fix the token |
//! | 404 | any | unknown path, non-canonical `hub_id`/`channel_id`, all-zero channel | fix the client |
//! | 409 | peer | channel held by a session whose token you don't have | new channel |
//! | 429 | any | per-IP connection rate (`conn_per_min`, 20/min) | back off, see below |
//! | 503 | any | `max_connections`, `max_hubs`, `max_sessions_per_hub`, or relay shutting down | back off |
//!
//! Reconnect backoff for every endpoint: exponential with full jitter, **at least 3 s** before
//! the first retry after a 429 or 503 (the rate bucket refills one connection per 3 s), at most
//! 60 s. Everyone behind one NAT (or one IPv6 /64) shares one bucket, so don't burst on start-up:
//! space new sockets out, and resume rather than open new channels where you can.
//!
//! # Close codes (after `101`)
//!
//! See [`close`] for what each code means and what a peer or hub does with it. Codes from the hub
//! (`1000`, `4000..=4999`) are forwarded as-is (see [`sanitize_close`]); `4400..=4499` keep the
//! meanings in [`close`] whoever sends them, and hubs use `4000..=4399` for their own reasons.
//!
//! # Hub: connect
//!
//! Dial `wss://<relay>/v1/hub` with [`HEADER_HUB_ID`] and `Authorization: Bearer <relay token>`.
//! On `101` the relay first names every session it still holds (`Resumed` + `Credit`, or
//! `Detached`), then sends `Synced`; drop any session not named before `Synced`. Every
//! [`link::SendWindow`] starts at zero on each registration; spend one credit per `Data`. Details,
//! ordering and the per-session lifecycle: [`link`].
//!
//! After a drop (1001, 4410, network) re-register with backoff within `hub_grace_s` (15 s) so
//! sessions survive. After [`close::REPLACED`] (4409) another registration with this `hub_id` holds
//! the link: do **not** reconnect on your own (two hub processes would take it from each other
//! forever); report it and stop.
//!
//! # Versions
//!
//! New link tags or frame meanings are negotiated in the upgrade with [`HEADER_LINK_VERSION`]:
//! absent means version 1, which is everything in this module. An unknown tag is a protocol
//! error, so a relay never sends a tag the hub didn't ask for.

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
/// Hub upgrade header naming the link version it speaks; absent = [`LINK_VERSION`]. Reserved for
/// later link tags: version 1 relays ignore it.
pub const HEADER_LINK_VERSION: &str = "x-ut-link-version";
/// The link version described by [`link`].
pub const LINK_VERSION: u32 = 1;

/// Domain separator for [`derive_hub_id`].
pub const HUB_ID_CONTEXT: &[u8] = b"ut-hub-id/1";
/// `hub_id` length in raw bytes before hex encoding (128 bits is plenty for a fingerprint label).
pub const HUB_ID_BYTES: usize = 16;
/// Resume token length in raw bytes (hex on the wire).
pub const RESUME_TOKEN_BYTES: usize = 16;
/// Largest envelope a peer may send before the hub's first reply (Noise message 1 plus slack);
/// later frames wait until the hub answers, so an unanswered session can't push data.
pub const MAX_FIRST_FRAME_BYTES: usize = 4096;

/// WebSocket close codes after `101`, with what the receiver does. *Resume* = redial with the
/// token (peer) or re-register (hub), with backoff; *new channel* = start over on a new channel
/// (module docs). A peer that gets no close frame at all (EOF, reset) resumes.
pub mod close {
    /// The session ended normally (hub or relay). Peer: new channel when it needs one again.
    pub const NORMAL: u16 = 1000;
    /// The relay is shutting down (deploy, restart). Peer: resume; a restarted relay has lost the
    /// session and answers 4411. Hub: re-register.
    pub const GOING_AWAY: u16 = 1001;
    /// The sender broke the protocol (bad envelope or link frame, oversized first frame). The
    /// session is over; it's a bug, so log it and don't loop. Peer: new channel. Hub: re-register.
    pub const PROTOCOL: u16 = 1002;
    /// Text frame on a binary-only socket; handled like [`PROTOCOL`].
    pub const UNSUPPORTED: u16 = 1003;
    /// Per-hub session cap reached; nothing was opened. Peer: new channel after backoff.
    pub const TRY_AGAIN: u16 = 1013;
    /// Hub not registered, or did not come back within its grace. Peer: back off, then resume
    /// (or a new channel if there is no session yet).
    pub const HUB_OFFLINE: u16 = 4404;
    /// The hub did not answer Noise message 1 in time; the session is over. Peer: new channel
    /// after backoff.
    pub const FIRST_REPLY_TIMEOUT: u16 = 4408;
    /// A newer connection took over. Peer: this socket was replaced by your own resume; leave the
    /// session alone. Hub: another registration holds this `hub_id`; don't reconnect on your own.
    pub const REPLACED: u16 = 4409;
    /// Nothing heard (not even a pong) for two ping periods. Peer: resume. Hub: re-register.
    pub const IDLE: u16 = 4410;
    /// The session is gone (expired, relay restarted, or the hub has no state for it). Peer: new
    /// channel. Hubs send this for a `Resumed` they hold no Noise state for.
    pub const SESSION_GONE: u16 = 4411;
    /// The hub sent `Data` beyond its credit; the session is over. Peer: new channel.
    pub const SLOW: u16 = 4429;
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

/// Parses `/v1/peer/<hub_id>/<channel_id>`; rejects anything non-canonical so routing is
/// unambiguous, and the all-zero channel ([`link::LINK_CHANNEL`], reserved for link-wide frames).
#[must_use]
pub fn parse_peer_path(path: &str) -> Option<(HubId, ChannelId)> {
    let tail = path.strip_prefix(PEER_PATH_PREFIX)?;
    let (hub, channel) = tail.split_once('/')?;
    if !is_canonical_hub_id(hub) || channel.contains('/') {
        return None;
    }
    let channel_id: ChannelId = channel.parse().ok()?;
    if channel_id == link::LINK_CHANNEL {
        return None;
    }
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
        assert_eq!(parse_peer_path(&peer_path(&hub, link::LINK_CHANNEL)), None);
    }

    #[test]
    fn hub_close_codes_are_sanitized() {
        assert_eq!(sanitize_close(4001, "auth"), (4001, "auth"));
        assert_eq!(sanitize_close(1011, "x"), (1000, "x"));
        assert_eq!(sanitize_close(4000, "Bad Reason!"), (4000, ""));
        assert_eq!(sanitize_close(1000, &"a".repeat(33)), (1000, ""));
    }
}
