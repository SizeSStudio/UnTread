//! Hub link frames: the only framing on the hub's single `/v1/hub` WebSocket.
//!
//! `tag(1) | channel_id(16) | body`. The relay multiplexes every peer session of a hub over this
//! link and tells the hub when sessions open, drop, come back, or close. Session lifecycle:
//!
//! ```text
//! Open ──► (Data)* ──► Detached ──► Resumed ──► (Data)* ──► Close
//!                          └──────── resume grace expires ──► Close
//! ```
//!
//! `Data` bodies are untouched envelope bytes (ciphertext); everything else is relay metadata.

use crate::frame::{CHANNEL_ID_LEN, ChannelId, MAX_ENVELOPE_BYTES};

use super::MAX_CLOSE_REASON_BYTES;

/// `tag(1) | channel_id(16)`.
pub const LINK_HEADER_LEN: usize = 1 + CHANNEL_ID_LEN;
/// Largest link frame: header plus one maximal envelope.
pub const MAX_LINK_FRAME_BYTES: usize = LINK_HEADER_LEN + MAX_ENVELOPE_BYTES;

/// Link frame discriminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkTag {
    /// Both directions: one envelope for `channel_id`.
    Data = 0x01,
    /// Relay → hub: a new session attached.
    Open = 0x02,
    /// Relay → hub: the session continues (peer reconnected, or the hub link re-registered while
    /// the relay held the session). A hub with no Noise state for it answers `Close`.
    Resumed = 0x03,
    /// Relay → hub: the peer's socket dropped; the relay holds the slot for the resume grace.
    Detached = 0x04,
    /// Both directions: the session ended. Body is `code(u16 BE) | reason`.
    Close = 0x05,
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
            LinkTag::Open | LinkTag::Resumed | LinkTag::Detached if !body.is_empty() => {
                return Err(LinkError::UnexpectedBody(tag));
            }
            LinkTag::Close => {
                parse_close_body(body)?;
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

/// Encodes a body-less lifecycle frame (`Open`, `Resumed`, `Detached`).
#[must_use]
pub fn encode_event(tag: LinkTag, channel_id: ChannelId) -> Vec<u8> {
    let mut out = Vec::with_capacity(LINK_HEADER_LEN);
    out.push(tag as u8);
    out.extend_from_slice(channel_id.as_bytes());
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
        let mut short_close = encode_event(LinkTag::Close, cid);
        short_close.push(0);
        assert_eq!(LinkFrame::parse(&short_close), Err(LinkError::BadClose));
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
}
