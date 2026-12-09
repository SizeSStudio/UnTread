//! Hub link frames on the relay's `/v1/hub` WebSocket: `tag(1) | channel_id(16) | body`.
//!
//! TODO(#351): this is a hub-local copy of `ut_protocol::relay_deploy::link` as it stands on
//! `s1/relay-deploy-relay` (with the per-session credit flow control and the registration `Synced`
//! marker). Replace the whole module with a re-export once #351 merges; the tests below pin the bytes.
//!
//! - Relay → hub: `Open` (new session, credit 0), `Credit(n)`, `Data`, `Detached`, `Resumed`, `Close`,
//!   and on each registration the held sessions (`Resumed` + `Credit` if a peer is attached, `Detached`
//!   if not) followed by one `Synced`. A registration `Resumed` has no `Detached` before it.
//! - Hub → relay: `Data` (costs one credit) and `Close`. A hub with no Noise state for a session the
//!   relay names answers `Close` with [`close::SESSION_GONE`] so the peer handshakes on a new channel.

use ut_protocol::frame::{CHANNEL_ID_LEN, ChannelId, MAX_ENVELOPE_BYTES};

pub const HUB_PATH: &str = "/v1/hub";
pub const HEADER_HUB_ID: &str = "x-ut-hub-id";
/// Upgrade header naming the link version the hub speaks (version-1 relays ignore it).
pub const HEADER_LINK_VERSION: &str = "x-ut-link-version";
pub const LINK_VERSION: u32 = 1;
pub const LINK_HEADER_LEN: usize = 1 + CHANNEL_ID_LEN;
pub const MAX_LINK_FRAME_BYTES: usize = LINK_HEADER_LEN + MAX_ENVELOPE_BYTES;
const MAX_CLOSE_REASON_BYTES: usize = 32;
/// Channel id on link-wide frames (`Synced`); never a real session.
pub const LINK_CHANNEL: ChannelId = ChannelId::from_bytes([0; CHANNEL_ID_LEN]);

/// Close codes (relay passes 1000 and 4000–4999 through).
///
/// `AUTH` and `PROTOCOL` are hub-chosen and not in #351's `close` module yet; they move there once it
/// merges. The rest mirror `ut_protocol::relay_deploy::close` (TODO(#351): re-export).
pub mod close {
    pub const NORMAL: u16 = 1000;
    /// Link: malformed link frame (either side closes the link with it).
    pub const LINK_PROTOCOL: u16 = 1002;
    /// Hub-chosen: device removed or auth refused.
    pub const AUTH: u16 = 4001;
    /// Hub-chosen: malformed traffic on the session.
    pub const PROTOCOL: u16 = 4002;
    /// Relay → hub link: another connection took over this hub registration.
    pub const REPLACED: u16 = 4409;
    /// The session is gone on this side; the peer handshakes again on a new channel.
    pub const SESSION_GONE: u16 = 4411;
    /// The session's peer can't keep up (queue over the cap).
    pub const SLOW: u16 = 4429;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkTag {
    Data = 0x01,
    Open = 0x02,
    Resumed = 0x03,
    Detached = 0x04,
    Close = 0x05,
    Credit = 0x06,
    Synced = 0x07,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("link frame shorter than header")]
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

impl TryFrom<u8> for LinkTag {
    type Error = LinkError;
    fn try_from(v: u8) -> Result<Self, LinkError> {
        Ok(match v {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkFrame<'a> {
    pub tag: LinkTag,
    pub channel_id: ChannelId,
    pub body: &'a [u8],
}

impl<'a> LinkFrame<'a> {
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
                parse_close(body)?;
            }
            LinkTag::Credit => {
                parse_credit(body)?;
            }
            _ => {}
        }
        Ok(Self {
            tag,
            channel_id: ChannelId::from_bytes(cid),
            body,
        })
    }

    pub fn credit(&self) -> Option<u32> {
        (self.tag == LinkTag::Credit)
            .then(|| parse_credit(self.body).ok())
            .flatten()
    }

    pub fn close(&self) -> Option<(u16, &'a str)> {
        (self.tag == LinkTag::Close)
            .then(|| parse_close(self.body).ok())
            .flatten()
    }
}

fn header(tag: LinkTag, cid: ChannelId, extra: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(LINK_HEADER_LEN + extra);
    out.push(tag as u8);
    out.extend_from_slice(cid.as_bytes());
    out
}

pub fn encode_data(cid: ChannelId, envelope: &[u8]) -> Result<Vec<u8>, LinkError> {
    if LINK_HEADER_LEN + envelope.len() > MAX_LINK_FRAME_BYTES {
        return Err(LinkError::TooLarge(LINK_HEADER_LEN + envelope.len()));
    }
    let mut out = header(LinkTag::Data, cid, envelope.len());
    out.extend_from_slice(envelope);
    Ok(out)
}

pub fn encode_event(tag: LinkTag, cid: ChannelId) -> Vec<u8> {
    header(tag, cid, 0)
}

pub fn encode_credit(cid: ChannelId, n: u32) -> Vec<u8> {
    let mut out = header(LinkTag::Credit, cid, 4);
    out.extend_from_slice(&n.to_be_bytes());
    out
}

pub fn encode_synced() -> Vec<u8> {
    header(LinkTag::Synced, LINK_CHANNEL, 0)
}

pub fn encode_close(cid: ChannelId, code: u16, reason: &str) -> Vec<u8> {
    let mut cut = reason.len().min(MAX_CLOSE_REASON_BYTES);
    while !reason.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = header(LinkTag::Close, cid, 2 + cut);
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&reason.as_bytes()[..cut]);
    out
}

fn parse_close(body: &[u8]) -> Result<(u16, &str), LinkError> {
    if body.len() < 2 || body.len() > 2 + MAX_CLOSE_REASON_BYTES {
        return Err(LinkError::BadClose);
    }
    let code = u16::from_be_bytes([body[0], body[1]]);
    let reason = std::str::from_utf8(&body[2..]).map_err(|_| LinkError::BadClose)?;
    Ok((code, reason))
}

fn parse_credit(body: &[u8]) -> Result<u32, LinkError> {
    let b: [u8; 4] = body.try_into().map_err(|_| LinkError::BadCredit)?;
    match u32::from_be_bytes(b) {
        0 => Err(LinkError::BadCredit),
        n => Ok(n),
    }
}

/// Hub-side credit for one session: reset on `Open` and on every link registration, grant on `Credit`,
/// take one per `Data`. `Detached`/`Resumed` leave it alone.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SendWindow(u64);

impl SendWindow {
    pub fn reset(&mut self) {
        self.0 = 0;
    }
    pub fn grant(&mut self, n: u32) {
        self.0 = self.0.saturating_add(u64::from(n));
    }
    pub fn take(&mut self) -> bool {
        if self.0 == 0 {
            return false;
        }
        self.0 -= 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_match_the_relay_layout() {
        let cid = ChannelId::from_bytes([3; 16]);
        let data = encode_data(cid, b"ct").unwrap();
        assert_eq!(data[0], 0x01);
        assert_eq!(&data[1..17], &[3u8; 16]);
        assert_eq!(&data[17..], b"ct");
        let f = LinkFrame::parse(&data).unwrap();
        assert_eq!(
            (f.tag, f.channel_id, f.body),
            (LinkTag::Data, cid, &b"ct"[..])
        );

        let credit = encode_credit(cid, 256);
        assert_eq!(&credit[17..], &256u32.to_be_bytes());
        assert_eq!(LinkFrame::parse(&credit).unwrap().credit(), Some(256));

        let close = encode_close(cid, 4001, "auth");
        assert_eq!(
            LinkFrame::parse(&close).unwrap().close(),
            Some((4001, "auth"))
        );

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
        let mut open = encode_event(LinkTag::Open, cid);
        open.push(0);
        assert_eq!(
            LinkFrame::parse(&open),
            Err(LinkError::UnexpectedBody(LinkTag::Open))
        );
        let mut zero = encode_event(LinkTag::Credit, cid);
        zero.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(LinkFrame::parse(&zero), Err(LinkError::BadCredit));
    }

    #[test]
    fn window_spends_and_resets() {
        let mut w = SendWindow::default();
        assert!(!w.take());
        w.grant(2);
        assert!(w.take() && w.take() && !w.take());
        w.grant(5);
        w.reset();
        assert!(!w.take());
    }
}
