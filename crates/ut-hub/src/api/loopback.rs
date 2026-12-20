//! Direct `/v1/api` entry: loopback (`127.0.0.1` / `::1`) and optional Tailscale-only
//! (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`, 12 §0 D28), one connection = one Noise NK session.
//!
//! Same envelopes as through the relay (the desktop on the hub's own machine, the co-located VPS node,
//! or devices on the owner's Tailscale mesh), so Noise NK + Ed25519 device auth + G5 `hub_id` pinning
//! are identical. Binding is strictly restricted to loopback or Tailscale interfaces — never `0.0.0.0`,
//! `::`, LAN, or public IPs.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use ut_protocol::frame::MAX_ENVELOPE_BYTES;
use ut_protocol::relay_deploy::dial::{is_loopback_or_tailscale_ip, is_tailscale_bind_ip};

use super::Api;
use super::session::{self, Out, Wire};
use crate::ffi::IfAddrRecord;

/// Inbound envelopes buffered per connection before the socket read pauses (TCP backpressure).
const QUEUE: usize = 64;
/// Bound pre-auth WebSocket HTTP upgrade time so slowloris peers cannot hold FDs open indefinitely.
const WS_UPGRADE_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap concurrent direct WebSocket connections per listener to prevent FD exhaustion.
const MAX_DIRECT_CONNS: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum LoopbackError {
    #[error("refusing to listen on non-loopback address {0}")]
    NotLoopback(SocketAddr),
    #[error("refusing to listen on non-Tailscale address {0}")]
    NotTailscale(SocketAddr),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Configuration for the optional Tailscale-only direct `/v1/api` listener (12 §0 D28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TailscaleDirectMode {
    /// Disabled: listen on loopback only.
    Off,
    /// Auto-detect a local Tailscale tunnel IP (native Tailscale or FlClash-integrated Tailscale)
    /// and listen on the same port as loopback when loopback uses a non-ephemeral port.
    #[default]
    Auto,
    /// Bind one explicit Tailscale address (`<ip>` uses the loopback port; `<ip>:<port>` overrides it).
    Explicit { ip: IpAddr, port: Option<u16> },
}

impl TailscaleDirectMode {
    /// Parses `UT_TAILSCALE_DIRECT` or `hub.yaml tailscale.direct`.
    ///
    /// Accepts `auto` (empty), `off` (`0`/`false`/`none`/`disabled`), or an explicit Tailscale IP /
    /// `ip:port`. Any non-Tailscale IP (`0.0.0.0`, `127.0.0.1`, LAN, public, `100.100.100.100`) is
    /// rejected.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed == "0"
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("disabled")
        {
            return Ok(Self::Off);
        }
        if let Ok(addr) = trimmed.parse::<SocketAddr>() {
            if !is_tailscale_bind_ip(addr.ip()) {
                return Err(format!(
                    "`{trimmed}` is not a Tailscale IP (expected 100.64.0.0/10 or fd7a:115c:a1e0::/48)"
                ));
            }
            return Ok(Self::Explicit {
                ip: addr.ip(),
                port: Some(addr.port()),
            });
        }
        let ip_str = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        if let Ok(ip) = ip_str.parse::<IpAddr>() {
            if trimmed.starts_with('[') && !ip.is_ipv6() {
                return Err(format!(
                    "`{trimmed}`: brackets are only valid for IPv6 addresses"
                ));
            }
            if !is_tailscale_bind_ip(ip) {
                return Err(format!(
                    "`{trimmed}` is not a Tailscale IP (expected 100.64.0.0/10 or fd7a:115c:a1e0::/48)"
                ));
            }
            return Ok(Self::Explicit { ip, port: None });
        }
        Err(format!(
            "`{trimmed}`: expected `auto`, `off`, or a Tailscale `<ip>` / `<ip>:<port>`"
        ))
    }
}

#[derive(Default)]
struct IfaceBucket {
    is_p2p: bool,
    v4: Vec<IpAddr>,
    v6: Vec<IpAddr>,
}

/// Returns `true` when an interface name belongs to a cellular modem or dial-up PPP link rather
/// than a local Tailscale/TUN overlay.
fn is_cellular_or_ppp(lower_name: &str) -> bool {
    lower_name.starts_with("pdp_ip")
        || lower_name.starts_with("rmnet")
        || lower_name.starts_with("wwan")
        || lower_name.starts_with("wwp")
        || lower_name.starts_with("ppp")
}

/// Selects the best local Tailscale bind IP from interface snapshots without falling for ISP CGNAT
/// or spoofed LAN/Wi-Fi Router Advertisements:
/// - **All tiers** require a non-cellular point-to-point tunnel (`is_p2p`) or a `tailscale*`-named
///   interface, so broadcast Ethernet/Wi-Fi (`en0`/`eth0`/`wlan0`) can never be auto-selected even
///   if a hostile LAN advertises `fd7a:115c:a1e0::/48` and DHCP `100.64.0.0/10`.
/// 1. Eligible tunnel carrying BOTH a Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`) and a Tailscale
///    IPv4 (`100.64.0.0/10`) -> prefer its IPv4 (highest confidence; native Tailscale & FlClash).
/// 2. Eligible tunnel carrying a Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`) -> use its IPv6.
/// 3. IPv4-only fallback: restricted to `tailscale*`, `utun*`, or `tun*` tunnel interfaces (so
///    other `100.64/10` overlays like `wg*`/`wt0` or cellular interfaces are skipped).
pub(crate) fn select_tailscale_ip(records: &[IfAddrRecord]) -> Option<IpAddr> {
    let mut by_iface: BTreeMap<&str, IfaceBucket> = BTreeMap::new();
    for rec in records {
        if !is_tailscale_bind_ip(rec.ip) {
            continue;
        }
        let lower = rec.name.to_ascii_lowercase();
        let eligible_tunnel =
            (rec.is_p2p && !is_cellular_or_ppp(&lower)) || lower.starts_with("tailscale");
        if !eligible_tunnel {
            continue;
        }
        let bucket = by_iface.entry(rec.name.as_str()).or_default();
        bucket.is_p2p |= rec.is_p2p;
        match rec.ip {
            IpAddr::V4(_) => bucket.v4.push(rec.ip),
            IpAddr::V6(_) => bucket.v6.push(rec.ip),
        }
    }
    for bucket in by_iface.values_mut() {
        bucket.v4.sort();
        bucket.v4.dedup();
        bucket.v6.sort();
        bucket.v6.dedup();
    }

    // Tier 1: dual-stack Tailscale tunnel (ULA fd7a:115c:a1e0::/48 + 100.64/10 on a p2p/tailscale iface).
    for bucket in by_iface.values() {
        if !bucket.v6.is_empty()
            && let Some(&ip) = bucket.v4.first()
        {
            return Some(ip);
        }
    }
    // Tier 2: Tailscale IPv6-only ULA on an eligible tunnel interface.
    for bucket in by_iface.values() {
        if let Some(&ip) = bucket.v6.first() {
            return Some(ip);
        }
    }
    // Tier 3: IPv4-only fallback, narrowed to `tailscale*` / `utun*` / `tun*` names.
    for (name, bucket) in &by_iface {
        let lower = name.to_ascii_lowercase();
        let is_named_ts_tun = lower.starts_with("tailscale")
            || (bucket.is_p2p && (lower.starts_with("utun") || lower.starts_with("tun")));
        if is_named_ts_tun && let Some(&ip) = bucket.v4.first() {
            return Some(ip);
        }
    }
    None
}

/// Detects the host's local Tailscale interface IP without spawning external binaries (works for
/// both native `tailscaled` and FlClash/mihomo integrated Tailscale TUNs).
#[must_use]
pub fn detect_local_tailscale_ip() -> Option<IpAddr> {
    let records = crate::ffi::list_active_non_loopback_ifaddrs();
    select_tailscale_ip(&records)
}

/// Binds `addr` (must be loopback) and serves until the task is aborted. Returns the bound address
/// (port 0 picks one) and the accept loop.
pub async fn serve(
    api: Api,
    addr: SocketAddr,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), LoopbackError> {
    if !addr.ip().is_loopback() {
        return Err(LoopbackError::NotLoopback(addr));
    }
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let task = serve_listener(api, listener, "loopback", |peer| peer.ip().is_loopback());
    Ok((local, task))
}

/// Binds `addr` (must be a Tailscale IP in `100.64.0.0/10` or `fd7a:115c:a1e0::/48`) and serves
/// Noise NK `/v1/api` sessions until the task is aborted. Only loopback or Tailscale peer IPs are
/// accepted; all other peers are dropped before WebSocket upgrade.
pub async fn serve_tailscale(
    api: Api,
    addr: SocketAddr,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), LoopbackError> {
    if !is_tailscale_bind_ip(addr.ip()) {
        return Err(LoopbackError::NotTailscale(addr));
    }
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let task = serve_listener(api, listener, "tailscale", |peer| {
        is_loopback_or_tailscale_ip(peer.ip())
    });
    Ok((local, task))
}

fn serve_listener(
    api: Api,
    listener: TcpListener,
    label: &'static str,
    allow_peer: fn(SocketAddr) -> bool,
) -> tokio::task::JoinHandle<()> {
    let conn_slots = Arc::new(Semaphore::new(MAX_DIRECT_CONNS));
    tokio::spawn(async move {
        loop {
            let (tcp, peer) = match listener.accept().await {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!(entry = label, error = %e, "direct accept failed");
                    continue;
                }
            };
            if !allow_peer(peer) {
                tracing::debug!(
                    entry = label,
                    "dropped direct connection from disallowed peer"
                );
                continue;
            }
            let Ok(permit) = conn_slots.clone().try_acquire_owned() else {
                tracing::debug!(
                    entry = label,
                    "direct connection cap reached; dropping incoming socket"
                );
                continue;
            };
            let api = api.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let mut cfg = WebSocketConfig::default();
                cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
                cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);
                let ws = match tokio::time::timeout(
                    WS_UPGRADE_TIMEOUT,
                    tokio_tungstenite::accept_async_with_config(tcp, Some(cfg)),
                )
                .await
                {
                    Ok(Ok(ws)) => ws,
                    Ok(Err(e)) => {
                        tracing::debug!(entry = label, error = %e, "direct websocket upgrade failed");
                        return;
                    }
                    Err(_) => {
                        tracing::debug!(entry = label, "direct websocket upgrade timed out");
                        return;
                    }
                };
                connection(api, ws).await;
            });
        }
    })
}

async fn connection<S>(api: Api, ws: tokio_tungstenite::WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();
    let (in_tx, in_rx) = mpsc::channel(QUEUE);
    let (out_tx, mut out_rx) = mpsc::channel(QUEUE);
    let sess = tokio::spawn(session::run(
        api,
        Wire {
            inbound: in_rx,
            outbound: out_tx,
            // One socket = one session: nothing is lost behind its back, so nothing to resync.
            resync: None,
        },
    ));
    let writer = tokio::spawn(async move {
        while let Some(out) = out_rx.recv().await {
            match out {
                Out::Data(b) => {
                    if sink.send(Message::Binary(b.into())).await.is_err() {
                        return;
                    }
                }
                Out::Close(code, reason) => {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame {
                            code: CloseCode::from(code),
                            reason: reason.into(),
                        })))
                        .await;
                    return;
                }
            }
        }
        let _ = sink.close().await;
    });
    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Binary(b)) => {
                if in_tx.send(b.to_vec()).await.is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            // Text frames are not part of the protocol; pings are answered by tungstenite.
            Ok(_) => {}
        }
    }
    drop(in_tx);
    let _ = sess.await;
    let _ = writer.await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailscale_direct_mode_parses_valid_and_rejects_unsafe_addresses() {
        assert_eq!(
            TailscaleDirectMode::parse("").unwrap(),
            TailscaleDirectMode::Auto
        );
        assert_eq!(
            TailscaleDirectMode::parse("auto").unwrap(),
            TailscaleDirectMode::Auto
        );
        assert_eq!(
            TailscaleDirectMode::parse("OFF").unwrap(),
            TailscaleDirectMode::Off
        );
        assert_eq!(
            TailscaleDirectMode::parse("false").unwrap(),
            TailscaleDirectMode::Off
        );
        assert_eq!(
            TailscaleDirectMode::parse("100.64.0.10").unwrap(),
            TailscaleDirectMode::Explicit {
                ip: "100.64.0.10".parse().unwrap(),
                port: None,
            }
        );
        assert_eq!(
            TailscaleDirectMode::parse("100.64.0.10:17860").unwrap(),
            TailscaleDirectMode::Explicit {
                ip: "100.64.0.10".parse().unwrap(),
                port: Some(17860),
            }
        );
        assert_eq!(
            TailscaleDirectMode::parse("[fd7a:115c:a1e0::1]:17860").unwrap(),
            TailscaleDirectMode::Explicit {
                ip: "fd7a:115c:a1e0::1".parse().unwrap(),
                port: Some(17860),
            }
        );
        assert_eq!(
            TailscaleDirectMode::parse("fd7a:115c:a1e0::1").unwrap(),
            TailscaleDirectMode::Explicit {
                ip: "fd7a:115c:a1e0::1".parse().unwrap(),
                port: None,
            }
        );

        for bad in [
            "0.0.0.0",
            "0.0.0.0:7840",
            "::",
            "[::]:7840",
            "127.0.0.1",
            "127.0.0.1:7840",
            "192.168.1.5:7840",
            "100.63.255.255:7840",
            "100.100.100.100",
            "100.100.100.100:7840",
            "100.128.0.1",
            "[100.64.0.10]",
            "not-an-ip",
        ] {
            assert!(
                TailscaleDirectMode::parse(bad).is_err(),
                "must reject `{bad}`"
            );
        }
    }

    #[test]
    fn select_tailscale_ip_avoids_isp_cgnat_and_prefers_dual_stack_tunnel() {
        let rec = |name: &str, is_p2p: bool, ip: &str| IfAddrRecord {
            name: name.into(),
            is_p2p,
            ip: ip.parse().unwrap(),
        };

        // 1. ISP CGNAT, cellular modems, other overlays (wg*/wt*), or a hostile LAN advertising
        //    both Tailscale ULA (via RA) and 100.64/10 (via DHCP) on en0/eth0 must NEVER match.
        let hostile_and_non_ts = vec![
            rec("en0", false, "100.64.5.10"),
            rec("en0", false, "fd7a:115c:a1e0::10"),
            rec("eth0", false, "100.65.1.2"),
            rec("eth0", false, "fd7a:115c:a1e0::2"),
            rec("pdp_ip0", true, "100.70.1.2"),
            rec("rmnet0", true, "100.71.1.2"),
            rec("wwp0s20f0u1", true, "100.72.1.2"),
            rec("wg0", true, "100.73.1.2"),
            rec("wt0", true, "100.74.1.2"),
            rec("utun1", true, "100.100.100.100"), // Quad100 VIP ignored
            rec("utun1", true, "fd7a:115c:a1e0::53"), // IPv6 MagicDNS VIP ignored
        ];
        assert_eq!(select_tailscale_ip(&hostile_and_non_ts), None);

        // 2. Hostile dual-stack en0 sorting before utun4 must NOT beat real Tailscale utun4.
        let mixed = vec![
            rec("en0", false, "100.64.1.1"),
            rec("en0", false, "fd7a:115c:a1e0::1"),
            rec("utun2", true, "100.64.2.2"),
            rec("utun4", true, "100.64.9.9"),
            rec("utun4", true, "fd7a:115c:a1e0::9"),
        ];
        assert_eq!(
            select_tailscale_ip(&mixed),
            Some("100.64.9.9".parse().unwrap())
        );

        // 3. IPv6-only Tailscale ULA works when IPv4 is absent (still requires tunnel interface).
        let v6_only = vec![
            rec("en0", false, "fd7a:115c:a1e0::1"),
            rec("utun5", true, "fd7a:115c:a1e0::42"),
        ];
        assert_eq!(
            select_tailscale_ip(&v6_only),
            Some("fd7a:115c:a1e0::42".parse().unwrap())
        );

        // 4. IPv4-only Tailscale tunnel (`tailscale0` or `utun` with p2p) is selected as Tier 3.
        let v4_tunnel = vec![
            rec("eth0", false, "100.64.1.1"),
            rec("tailscale0", true, "100.64.7.7"),
        ];
        assert_eq!(
            select_tailscale_ip(&v4_tunnel),
            Some("100.64.7.7".parse().unwrap())
        );
    }
}
