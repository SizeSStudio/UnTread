//! Hub link frames: the only framing on the hub's single `/v1/hub` WebSocket.
//!
//! `tag(1) | channel_id(16) | body`. The relay multiplexes every peer session of a hub over this
//! link and tells the hub when sessions open, drop, come back, or close.
//!
//! # Ordering
//!
//! Relay → hub frames leave in one queue, so per session the hub sees them in the order they
//! happened: every `Data` a peer sent before closing arrives before that session's `Close`, and
//! `Detached` always precedes the `Resumed` that undoes it.
//!
//! # Session lifecycle (relay → hub)
//!
//! ```text
//! Open, Credit ──► (Data | Credit)* ──► Detached ──► Resumed[, Credit] ──► (Data | Credit)* ──► Close
//!                                            └──────── resume grace expires ──────────────────► Close
//! ```
//!
//! On every registration of `/v1/hub` (first or re-registration) the relay first names each session
//! it still holds — `Resumed` + `Credit` if a peer is attached, `Detached` if not — then sends one
//! `Synced`. Any session the hub holds that was not named before `Synced` is gone (it ended while
//! the link was down, or the relay restarted): the hub drops its Noise state for it.
//!
//! # Flow control (hub → peer)
//!
//! The hub may send a session's `Data` only while it holds credit for that session; one `Data`
//! frame costs one credit, `Credit` frames add to it ([`SendWindow`]). A session's window starts
//! at zero on `Open` and on every link registration; `Detached`/`Resumed` do **not** reset it (the
//! relay accounts for frames it dropped while detached). A hub that sends `Data` without credit
//! loses that session (`Close` with [`super::close::PROTOCOL`]); the peer gets the frames already
//! queued, then [`super::close::SLOW`]. Peer → hub needs no credit: the relay pauses reading from
//! peers when the hub link is slow (TCP backpressure).
//!
//! `Data` bodies are untouched envelope bytes (ciphertext); everything else is relay metadata.
//! An unknown tag is a protocol error, so new tags need a new protocol version.

use crate::frame::{CHANNEL_ID_LEN, ChannelId, MAX_ENVELOPE_BYTES};

use super::MAX_CLOSE_REASON_BYTES;

/// `tag(1) | channel_id(16)`.
pub const LINK_HEADER_LEN: usize = 1 + CHANNEL_ID_LEN;
/// Largest link frame: header plus one maximal envelope.
pub const MAX_LINK_FRAME_BYTES: usize = LINK_HEADER_LEN + MAX_ENVELOPE_BYTES;
/// `Credit` body: `u32` big-endian, never zero.
pub const CREDIT_BODY_LEN: usize = 4;
/// Channel id carried by link-wide frames (`Synced`); never a real session (ids are random).
pub const LINK_CHANNEL: ChannelId = ChannelId::from_bytes([0; CHANNEL_ID_LEN]);

/// Link frame discriminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkTag {
    /// Both directions: one envelope for `channel_id`. Hub → relay costs one credit.
    Data = 0x01,
    /// Relay → hub: a new session attached; its credit window starts at zero.
    Open = 0x02,
    /// Relay → hub: the session continues (peer reconnected, or the hub link re-registered while
    /// the relay held the session). A hub with no Noise state for it answers `Close`.
    Resumed = 0x03,
    /// Relay → hub: the peer's socket dropped; the relay holds the slot for the resume grace.
    /// `Data` sent now is dropped; hold it until `Resumed`.
    Detached = 0x04,
    /// Both directions: the session ended. Body is `code(u16 BE) | reason`.
    Close = 0x05,
    /// Relay → hub: the hub may send this many more `Data` frames for the session. Body `u32 BE`.
    Credit = 0x06,
    /// Relay → hub, on [`LINK_CHANNEL`]: end of the registration sync (see module docs).
    Synced = 0x07,
}

impl TryFrom<u8> for LinkTag {
    type Error = LinkError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Ok(match value {
            0x01 => Self::Data,
            0x02 => Self::Open,
            0x03 => Self::Resumed,
            0x04 => Self::Detached,
            0x05 => Self::Close,
            0x06 => Self::Credit,
            0x07 => Self::Synced,
            other => return Err(LinkError::UnknownTag(other)),
        })
    }
}

/// Errors parsing or building link frames.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("link frame shorter than {LINK_HEADER_LEN} bytes")]
    Truncated,
    #[error("link frame too large: {0} bytes")]
    TooLarge(usize),
    #[error("unknown link tag 0x{0:02x}")]
    UnknownTag(u8),
    #[error("{0:?} frame must have an empty body")]
    UnexpectedBody(LinkTag),
    #[error("malformed close body")]
    BadClose,
    #[error("malformed credit body")]
    BadCredit,
}

/// Borrowed view of one link frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkFrame<'a> {
    pub tag: LinkTag,
    pub channel_id: ChannelId,
    pub body: &'a [u8],
}

impl<'a> LinkFrame<'a> {
    /// Parses a link frame without copying its body.
    pub fn parse(buf: &'a [u8]) -> Result<Self, LinkError> {
        if buf.len() > MAX_LINK_FRAME_BYTES {
            return Err(LinkError::TooLarge(buf.len()));
        }
        if buf.len() < LINK_HEADER_LEN {
            return Err(LinkError::Truncated);
        }
        let tag = LinkTag::try_from(buf[0])?;
        let mut cid = [0u8; CHANNEL_ID_LEN];
        cid.copy_from_slice(&buf[1..LINK_HEADER_LEN]);
        let body = &buf[LINK_HEADER_LEN..];
        match tag {
            LinkTag::Open | LinkTag::Resumed | LinkTag::Detached | LinkTag::Synced
                if !body.is_empty() =>
            {
                return Err(LinkError::UnexpectedBody(tag));
            }
            LinkTag::Close => {
                parse_close_body(body)?;
            }
            LinkTag::Credit => {
                parse_credit_body(body)?;
            }
            _ => {}
        }
        Ok(Self {
            tag,
            channel_id: ChannelId::from_bytes(cid),
            body,
        })
    }

    /// For `Close` frames: `(code, reason)`.
    pub fn close(&self) -> Option<(u16, &'a str)> {
        if self.tag == LinkTag::Close {
            parse_close_body(self.body).ok()
        } else {
            None
        }
    }

    /// For `Credit` frames: how many more `Data` frames the hub may send.
    pub fn credit(&self) -> Option<u32> {
        if self.tag == LinkTag::Credit {
            parse_credit_body(self.body).ok()
        } else {
            None
        }
    }
}

/// Encodes a frame with an arbitrary body (`Data` envelope bytes or a [`close_body`]).
pub fn encode(tag: LinkTag, channel_id: ChannelId, body: &[u8]) -> Result<Vec<u8>, LinkError> {
    let len = LINK_HEADER_LEN + body.len();
    if len > MAX_LINK_FRAME_BYTES {
        return Err(LinkError::TooLarge(len));
    }
    let mut out = Vec::with_capacity(len);
    out.push(tag as u8);
    out.extend_from_slice(channel_id.as_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Encodes a body-less frame (`Open`, `Resumed`, `Detached`; `Synced` via [`encode_synced`]).
#[must_use]
pub fn encode_event(tag: LinkTag, channel_id: ChannelId) -> Vec<u8> {
    let mut out = Vec::with_capacity(LINK_HEADER_LEN);
    out.push(tag as u8);
    out.extend_from_slice(channel_id.as_bytes());
    out
}

/// Encodes the end-of-sync marker.
#[must_use]
pub fn encode_synced() -> Vec<u8> {
    encode_event(LinkTag::Synced, LINK_CHANNEL)
}

/// Encodes a `Credit` frame; `n` must be positive (zero credit is malformed).
#[must_use]
pub fn encode_credit(channel_id: ChannelId, n: u32) -> Vec<u8> {
    debug_assert!(n > 0, "zero credit");
    let mut out = encode_event(LinkTag::Credit, channel_id);
    out.extend_from_slice(&n.to_be_bytes());
    out
}

/// Encodes a `Close` frame; over-long reasons are truncated at a char boundary.
#[must_use]
pub fn encode_close(channel_id: ChannelId, code: u16, reason: &str) -> Vec<u8> {
    let mut out = encode_event(LinkTag::Close, channel_id);
    out.extend_from_slice(&close_body(code, reason));
    out
}

/// `code(u16 BE) | reason` (reason ≤ [`MAX_CLOSE_REASON_BYTES`]).
#[must_use]
pub fn close_body(code: u16, reason: &str) -> Vec<u8> {
    let mut cut = reason.len().min(MAX_CLOSE_REASON_BYTES);
    while !reason.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = Vec::with_capacity(2 + cut);
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&reason.as_bytes()[..cut]);
    out
}

fn parse_close_body(body: &[u8]) -> Result<(u16, &str), LinkError> {
    if body.len() < 2 || body.len() > 2 + MAX_CLOSE_REASON_BYTES {
        return Err(LinkError::BadClose);
    }
    let code = u16::from_be_bytes([body[0], body[1]]);
    let reason = std::str::from_utf8(&body[2..]).map_err(|_| LinkError::BadClose)?;
    Ok((code, reason))
}

fn parse_credit_body(body: &[u8]) -> Result<u32, LinkError> {
    let bytes: [u8; CREDIT_BODY_LEN] = body.try_into().map_err(|_| LinkError::BadCredit)?;
    match u32::from_be_bytes(bytes) {
        0 => Err(LinkError::BadCredit),
        n => Ok(n),
    }
}

/// Hub-side credit for one session (hub → peer `Data`).
///
/// [`reset`](Self::reset) on `Open` and when the hub link (re-)registers; [`grant`](Self::grant)
/// on `Credit`; [`take`](Self::take) before each `Data` and queue the frame while it returns
/// `false`. Leave it alone on `Detached`/`Resumed`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SendWindow(u64);

impl SendWindow {
    /// Back to zero credit.
    pub const fn reset(&mut self) {
        self.0 = 0;
    }

    /// Adds the credit from one `Credit` frame.
    pub const fn grant(&mut self, n: u32) {
        self.0 = self.0.saturating_add(n as u64);
    }

    /// Spends one credit; `false` means wait for the next `Credit`.
    pub const fn take(&mut self) -> bool {
        if self.0 == 0 {
            return false;
        }
        self.0 -= 1;
        true
    }

    /// Credit left.
    #[must_use]
    pub const fn available(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let cid = ChannelId::from_bytes([3; 16]);
        let data = encode(LinkTag::Data, cid, b"ciphertext").unwrap();
        let f = LinkFrame::parse(&data).unwrap();
        assert_eq!(
            (f.tag, f.channel_id, f.body),
            (LinkTag::Data, cid, &b"ciphertext"[..])
        );

        let open = encode_event(LinkTag::Open, cid);
        assert_eq!(LinkFrame::parse(&open).unwrap().tag, LinkTag::Open);

        let close = encode_close(cid, 4001, "auth");
        assert_eq!(
            LinkFrame::parse(&close).unwrap().close(),
            Some((4001, "auth"))
        );

        let credit = encode_credit(cid, 256);
        assert_eq!(LinkFrame::parse(&credit).unwrap().credit(), Some(256));

        let synced = encode_synced();
        let synced = LinkFrame::parse(&synced).unwrap();
        assert_eq!(
            (synced.tag, synced.channel_id),
            (LinkTag::Synced, LINK_CHANNEL)
        );
    }

    #[test]
    fn malformed_frames_are_rejected() {
        let cid = ChannelId::from_bytes([3; 16]);
        assert_eq!(LinkFrame::parse(&[1, 2]), Err(LinkError::Truncated));
        let mut bad = encode_event(LinkTag::Open, cid);
        bad[0] = 0x7f;
        assert_eq!(LinkFrame::parse(&bad), Err(LinkError::UnknownTag(0x7f)));
        let mut body = encode_event(LinkTag::Open, cid);
        body.push(0);
        assert_eq!(
            LinkFrame::parse(&body),
            Err(LinkError::UnexpectedBody(LinkTag::Open))
        );
        let mut synced = encode_synced();
        synced.push(0);
        assert_eq!(
            LinkFrame::parse(&synced),
            Err(LinkError::UnexpectedBody(LinkTag::Synced))
        );
        let mut short_close = encode_event(LinkTag::Close, cid);
        short_close.push(0);
        assert_eq!(LinkFrame::parse(&short_close), Err(LinkError::BadClose));
        let mut zero = encode_event(LinkTag::Credit, cid);
        zero.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(LinkFrame::parse(&zero), Err(LinkError::BadCredit));
        let mut short_credit = encode_event(LinkTag::Credit, cid);
        short_credit.extend_from_slice(&[0, 1]);
        assert_eq!(LinkFrame::parse(&short_credit), Err(LinkError::BadCredit));
        let huge = vec![0u8; MAX_ENVELOPE_BYTES + 1];
        assert!(matches!(
            encode(LinkTag::Data, cid, &huge),
            Err(LinkError::TooLarge(_))
        ));
    }

    #[test]
    fn close_reason_truncates_on_char_boundary() {
        let body = close_body(1000, &"禅".repeat(20));
        assert!(body.len() <= 2 + MAX_CLOSE_REASON_BYTES);
        assert!(std::str::from_utf8(&body[2..]).is_ok());
    }

    #[test]
    fn send_window_counts_credit() {
        let mut w = SendWindow::default();
        assert!(!w.take());
        w.grant(2);
        assert!(w.take() && w.take() && !w.take());
        w.grant(u32::MAX);
        w.grant(u32::MAX);
        assert_eq!(w.available(), 2 * u64::from(u32::MAX));
        w.reset();
        assert_eq!(w.available(), 0);
    }
}
