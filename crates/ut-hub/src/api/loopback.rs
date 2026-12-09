//! Loopback entry: a WebSocket on 127.0.0.1 / ::1, one connection = one Noise session.
//!
//! Same envelopes as through the relay (the desktop on the hub's own machine, the co-located VPS node),
//! so auth is identical; binding loopback only keeps it off the network.

use std::net::SocketAddr;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use ut_protocol::frame::MAX_ENVELOPE_BYTES;

use super::Api;
use super::session::{self, Out, Wire};

/// Inbound envelopes buffered per connection before the socket read pauses (TCP backpressure).
const QUEUE: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum LoopbackError {
    #[error("refusing to listen on non-loopback address {0}")]
    NotLoopback(SocketAddr),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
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
    let task = tokio::spawn(async move {
        loop {
            let (tcp, peer) = match listener.accept().await {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!(error = %e, "loopback accept failed");
                    continue;
                }
            };
            if !peer.ip().is_loopback() {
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
                        tracing::debug!(error = %e, "loopback websocket upgrade failed");
                        return;
                    }
                };
                connection(api, ws).await;
            });
        }
    });
    Ok((local, task))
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
