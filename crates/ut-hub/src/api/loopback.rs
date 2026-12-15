//! Direct `/v1/api` entry: loopback (`127.0.0.1` / `::1`) and optional Tailscale-only
//! (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`, 12 §0 D28), one connection = one Noise NK session.
//!
//! Same envelopes as through the relay (the desktop on the hub's own machine, the co-located VPS node,
//! or devices on the owner's Tailscale mesh), so Noise NK + Ed25519 device auth + G5 `hub_id` pinning
//! are identical. Binding is strictly restricted to loopback or Tailscale interfaces — never `0.0.0.0`,
//! `::`, LAN, or public IPs.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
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
                return Err(format!("`{trimmed}`: brackets are only valid for IPv6 addresses"));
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

/// Selects the best local Tailscale bind IP from interface snapshots without falling for ISP CGNAT
/// on Ethernet/Wi-Fi/cellular interfaces:
/// 1. Interface carrying BOTH a Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`) and a Tailscale IPv4
///    (`100.64.0.0/10`) -> prefer its IPv4 (highest confidence; native Tailscale & FlClash).
/// 2. Interface carrying a Tailscale IPv6 ULA (`fd7a:115c:a1e0::/48`) -> use its IPv6.
/// 3. Point-to-point tunnel (or `tailscale*`-named) interface carrying a Tailscale IPv4, excluding
///    cellular/PPP prefixes (`pdp_ip`, `rmnet`, `wwan`, `ppp`).
pub(crate) fn select_tailscale_ip(records: &[IfAddrRecord]) -> Option<IpAddr> {
    let mut by_iface: BTreeMap<&str, IfaceBucket> = BTreeMap::new();
    for rec in records {
        if !is_tailscale_bind_ip(rec.ip) {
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

    // Tier 1: dual-stack Tailscale interface (ULA fd7a:115c:a1e0::/48 proves it is Tailscale, not ISP CGNAT).
    for bucket in by_iface.values() {
        if !bucket.v6.is_empty()
            && let Some(&ip) = bucket.v4.first()
        {
            return Some(ip);
        }
    }
    // Tier 2: Tailscale IPv6-only ULA.
    for bucket in by_iface.values() {
        if let Some(&ip) = bucket.v6.first() {
            return Some(ip);
        }
    }
    // Tier 3: IPv4-only Tailscale tunnel (p2p non-cellular, or explicitly `tailscale*`-named).
    for (name, bucket) in &by_iface {
        let lower = name.to_ascii_lowercase();
        let is_cellular_or_ppp = lower.starts_with("pdp_ip")
            || lower.starts_with("rmnet")
            || lower.starts_with("wwan")
            || lower.starts_with("ppp");
        let is_tunnel = (bucket.is_p2p && !is_cellular_or_ppp) || lower.starts_with("tailscale");
        if is_tunnel && let Some(&ip) = bucket.v4.first() {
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
                tracing::warn!(entry = label, "dropped direct connection from disallowed peer");
                continue;
            }
            let api = api.clone();
            tokio::spawn(async move {
                let mut cfg = WebSocketConfig::default();
                cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
                cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);
                let ws = match tokio_tungstenite::accept_async_with_config(tcp, Some(cfg)).await {
                    Ok(ws) => ws,
                    Err(e) => {
                        tracing::debug!(entry = label, error = %e, "direct websocket upgrade failed");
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

        // 1. ISP CGNAT on Ethernet/Wi-Fi or cellular must NEVER be auto-selected.
        let cgnat_only = vec![
            rec("en0", false, "100.64.5.10"),
            rec("eth0", false, "100.65.1.2"),
            rec("pdp_ip0", true, "100.70.1.2"),
            rec("rmnet0", true, "100.71.1.2"),
            rec("utun1", true, "100.100.100.100"), // Quad100 VIP ignored
        ];
        assert_eq!(select_tailscale_ip(&cgnat_only), None);

        // 2. Dual-stack Tailscale interface (FlClash / native macOS utun) beats IPv4-only tunnel.
        let mixed = vec![
            rec("en0", false, "100.64.1.1"),
            rec("utun2", true, "100.64.2.2"),
            rec("utun4", true, "100.64.9.9"),
            rec("utun4", true, "fd7a:115c:a1e0::9"),
        ];
        assert_eq!(
            select_tailscale_ip(&mixed),
            Some("100.64.9.9".parse().unwrap())
        );

        // 3. IPv6-only Tailscale ULA works when IPv4 is absent.
        let v6_only = vec![
            rec("en0", false, "100.64.1.1"),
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
