//! Hub link frames on the relay's `/v1/hub` WebSocket: the frozen contract in
//! `ut_protocol::relay_deploy::link` (#351), re-exported so the hub and the relay can't drift, plus the
//! hub's own close reasons.
//!
//! - Relay → hub: `Open` (new session, credit 0), `Credit(n)`, `Data`, `Detached`, `Resumed`, `Close`,
//!   and on each registration the held sessions (`Resumed` + `Credit` if a peer is attached, `Detached`
//!   if not) followed by one `Synced`. A registration `Resumed` has no `Detached` before it.
//! - Hub → relay: `Data` (costs one credit) and `Close`. A hub with no Noise state for a session the
//!   relay names answers `Close` with [`close::SESSION_GONE`] so the peer handshakes on a new channel.

use ut_protocol::frame::ChannelId;
pub use ut_protocol::relay_deploy::link::{
    LINK_CHANNEL, LinkError, LinkFrame, LinkTag, MAX_LINK_FRAME_BYTES, SendWindow, encode_close,
    encode_credit, encode_event, encode_synced,
};
pub use ut_protocol::relay_deploy::{HEADER_HUB_ID, HEADER_LINK_VERSION, HUB_PATH, LINK_VERSION};

/// Close codes. The relay passes 1000 and 4000–4999 through; `4400..=4499` mean what
/// `ut_protocol::relay_deploy::close` says whoever sends them, `4000..=4399` are the hub's own.
pub mod close {
    pub use ut_protocol::relay_deploy::close::{NORMAL, REPLACED, SESSION_GONE, SLOW};
    /// Link: malformed link frame (either side closes the link with it).
    pub const LINK_PROTOCOL: u16 = ut_protocol::relay_deploy::close::PROTOCOL;
    /// Hub-chosen: device removed or auth refused.
    pub const AUTH: u16 = 4001;
    /// Hub-chosen: malformed traffic on the session.
    pub const PROTOCOL: u16 = 4002;
}

/// `Data` frame for one envelope.
pub fn encode_data(cid: ChannelId, envelope: &[u8]) -> Result<Vec<u8>, LinkError> {
    ut_protocol::relay_deploy::link::encode(LinkTag::Data, cid, envelope)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_close_reasons_stay_in_the_hub_range() {
        for c in [close::AUTH, close::PROTOCOL] {
            assert!((4000..=4399).contains(&c), "{c}");
            assert_eq!(ut_protocol::relay_deploy::sanitize_close(c, "x").0, c);
        }
    }

    #[test]
    fn data_frames_use_the_shared_layout() {
        let cid = ChannelId::from_bytes([3; 16]);
        let data = encode_data(cid, b"ct").unwrap();
        let f = LinkFrame::parse(&data).unwrap();
        assert_eq!(
            (f.tag, f.channel_id, f.body),
            (LinkTag::Data, cid, &b"ct"[..])
        );
    }
}
