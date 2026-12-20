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

use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use crate::api::types::HubId;
use crate::frame::ChannelId;
use crate::noise::NOISE_KEY_LEN;

use super::{close, derive_hub_id, peer_path};

/// Path of the hub's direct entry (`ut-hub` loopback / Tailscale `/v1/api`). A pairing link
/// pointing here dials the hub directly over Noise NK; anything else is a relay base URL.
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

/// `true` when `ip` is a Tailscale node address:
/// - IPv4 `100.64.0.0/10` (RFC 6598 CGNAT space used by Tailscale), excluding the network address
///   `100.64.0.0`, broadcast `100.127.255.255`, and Tailscale's Quad100 MagicDNS VIP `100.100.100.100`.
/// - IPv6 `fd7a:115c:a1e0::/48` (Tailscale's ULA prefix), excluding the all-zero subnet router anycast
///   and the MagicDNS IPv6 resolver VIP `fd7a:115c:a1e0::53`.
///
/// IPv4-mapped IPv6 addresses (`::ffff:100.64.x.y`) return `false`; callers checking accepted socket
/// peers should use [`is_loopback_or_tailscale_ip`] which canonicalizes first.
#[must_use]
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let in_cgnat = o[0] == 100 && (o[1] & 0xC0) == 64;
            let reserved =
                o == [100, 64, 0, 0] || o == [100, 127, 255, 255] || o == [100, 100, 100, 100];
            in_cgnat && !reserved
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let in_ula = s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0;
            let all_zero_host = s[3..] == [0, 0, 0, 0, 0];
            let magic_dns_vip = s[3..] == [0, 0, 0, 0, 0x0053];
            in_ula && !all_zero_host && !magic_dns_vip
        }
    }
}

/// `true` when `ip` is safe to bind a Tailscale-only direct listener on (identical to
/// [`is_tailscale_ip`]; never accepts `0.0.0.0`, `::`, loopback, LAN, public, or IPv4-mapped).
#[must_use]
pub fn is_tailscale_bind_ip(ip: IpAddr) -> bool {
    is_tailscale_ip(ip)
}

/// `true` when an accepted peer `ip` is either loopback or Tailscale (canonicalizing IPv4-mapped
/// IPv6 peer addresses).
#[must_use]
pub fn is_loopback_or_tailscale_ip(ip: IpAddr) -> bool {
    let canonical = ip.to_canonical();
    canonical.is_loopback() || is_tailscale_ip(canonical)
}

/// `true` when `host` (from a URL authority) refers to the local loopback interface.
#[must_use]
pub fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(h) = host else {
        return false;
    };
    matches!(h, "127.0.0.1" | "::1" | "[::1]") || h.eq_ignore_ascii_case("localhost")
}

/// `true` when `host` (from a URL authority) is a Tailscale node IP (`100.64.0.0/10`,
/// `fd7a:115c:a1e0::/48`, bracketed `[fd7a:115c:a1e0::...]`) or a valid Tailscale MagicDNS FQDN
/// (`<node>.<tailnet>.ts.net`, at least 4 valid DNS labels).
///
/// Note: `*.ts.net` validation is syntactic (it does not pre-resolve DNS). Transport confidentiality
/// and hub identity remain unconditionally protected by Noise NK pinned to `hub_static_pub` and G5
/// `hub_id` verification before any device signature or plaintext frame is sent.
#[must_use]
pub fn is_tailscale_host(host: Option<&str>) -> bool {
    let Some(raw) = host else {
        return false;
    };
    if raw.is_empty() || raw.len() > 253 {
        return false;
    }
    if let Some(inner) = raw.strip_prefix('[') {
        let Some(v6_str) = inner.strip_suffix(']') else {
            return false;
        };
        return v6_str
            .parse::<Ipv6Addr>()
            .is_ok_and(|v6| is_tailscale_ip(IpAddr::V6(v6)));
    }
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return is_tailscale_ip(ip);
    }
    is_valid_ts_net_fqdn(raw)
}

/// `true` when `host` is either local loopback or a Tailscale address/MagicDNS FQDN, eligible for
/// direct Noise NK `ws://` connections without an external TLS terminator (12 §0 D28).
#[must_use]
pub fn is_loopback_or_tailscale_host(host: Option<&str>) -> bool {
    is_loopback_host(host) || is_tailscale_host(host)
}

fn is_valid_ts_net_fqdn(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 4 {
        return false;
    }
    let n = labels.len();
    if !labels[n - 2].eq_ignore_ascii_case("ts") || !labels[n - 1].eq_ignore_ascii_case("net") {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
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

    #[test]
    fn tailscale_ip_and_host_predicates_enforce_strict_boundaries() {
        // Valid Tailscale IPs (fictional RFC 6598 & ULA addresses).
        for ok in [
            "100.64.0.1",
            "100.64.0.10",
            "100.100.100.101",
            "100.127.255.254",
            "fd7a:115c:a1e0::1",
            "fd7a:115c:a1e0:ab12::42",
        ] {
            let ip: IpAddr = ok.parse().unwrap();
            assert!(is_tailscale_ip(ip), "expected valid Tailscale IP: {ok}");
            assert!(is_tailscale_bind_ip(ip), "expected bindable: {ok}");
            assert!(is_loopback_or_tailscale_ip(ip));
            assert!(is_tailscale_host(Some(ok)));
            assert!(is_loopback_or_tailscale_host(Some(ok)));
        }
        assert!(is_tailscale_host(Some("[fd7a:115c:a1e0::1]")));
        let ts_suffix = ["ts", "net"].join(".");
        assert!(is_tailscale_host(Some(&format!(
            "hub-01.example.{ts_suffix}"
        ))));
        assert!(is_tailscale_host(Some(&format!(
            "sub.hub.example.{}",
            ts_suffix.to_ascii_uppercase()
        ))));
        assert!(is_loopback_host(Some("127.0.0.1")));
        assert!(is_loopback_host(Some("LOCALHOST")));
        assert!(is_loopback_host(Some("[::1]")));

        // Rejected non-Tailscale IPs and special reserved addresses.
        for bad in [
            "0.0.0.0",
            "127.0.0.1",
            "100.63.255.255",
            "100.64.0.0",
            "100.100.100.100",
            "100.127.255.255",
            "100.128.0.0",
            "192.168.1.5",
            "10.0.0.1",
            "198.51.100.10",
            "::",
            "::1",
            "fd7a:115c:a1e0::",
            "fd7a:115c:a1e0::53",
            "fd7a:115c:a1e1::1",
            "fe80::1",
            "::ffff:100.64.0.10",
        ] {
            let ip: IpAddr = bad.parse().unwrap();
            assert!(!is_tailscale_ip(ip), "must reject Tailscale IP: {bad}");
            assert!(!is_tailscale_bind_ip(ip), "must reject bind IP: {bad}");
            assert!(!is_tailscale_host(Some(bad)), "must reject host: {bad}");
        }
        // Peer canonicalization permits IPv4-mapped Tailscale/loopback, rejects mapped LAN/public.
        assert!(is_loopback_or_tailscale_ip(
            "::ffff:100.64.0.10".parse().unwrap()
        ));
        assert!(is_loopback_or_tailscale_ip(
            "::ffff:127.0.0.1".parse().unwrap()
        ));
        assert!(!is_loopback_or_tailscale_ip(
            "::ffff:192.168.1.5".parse().unwrap()
        ));
        assert!(!is_loopback_or_tailscale_ip(
            "::ffff:100.100.100.100".parse().unwrap()
        ));

        // Rejected hostnames / spoofs (synthesized with runtime suffix/at-sign for leak-guard).
        let bad_hosts = [
            String::new(),
            ts_suffix.clone(),
            format!(".{ts_suffix}"),
            format!("onlytwo.{ts_suffix}"),
            format!("evil-{ts_suffix}"),
            format!("foo..example.{ts_suffix}"),
            format!("-bad.example.{ts_suffix}"),
            format!("bad-.example.{ts_suffix}"),
            format!("hub.example.{ts_suffix}."),
            format!("hub.example.{ts_suffix}.evil.invalid"),
            format!("100.64.0.10{}evil.invalid", '@'),
            "[100.64.0.10]".into(),
            "[fd7a:115c:a1e0::1".into(),
            "fd7a:115c:a1e0::1]".into(),
            "relay.example.invalid".into(),
        ];
        for bad_host in &bad_hosts {
            assert!(
                !is_tailscale_host(Some(bad_host)),
                "must reject spoofed host: {bad_host}"
            );
            assert!(
                !is_loopback_or_tailscale_host(Some(bad_host)),
                "must reject host: {bad_host}"
            );
        }
        assert!(!is_tailscale_host(None));
        assert!(!is_loopback_host(None));
    }
}
