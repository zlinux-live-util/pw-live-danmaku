//! Loopback WebSocket outbound feed (`--ws [PORT]`), retained for Resonite/browser consumers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message as WsMessage;

pub async fn run_ws_server(
    listener: TcpListener,
    tx: broadcast::Sender<String>,
    stop: Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let accept = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await;
        let Ok(Ok((stream, _peer))) = accept else {
            continue;
        };
        let tx = tx.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            let mut rx = tx.subscribe();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {
                        if stop.load(Ordering::Relaxed) {
                            let _ = ws.close(None).await;
                            return;
                        }
                    }
                    line = rx.recv() => {
                        match line {
                            Ok(line) => {
                                if ws.send(WsMessage::Text(line.into())).await.is_err() {
                                    return;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => return,
                        }
                    }
                    incoming = ws.next() => {
                        match incoming {
                            Some(Ok(WsMessage::Ping(p))) => {
                                if ws.send(WsMessage::Pong(p)).await.is_err() { return; }
                            }
                            Some(Ok(WsMessage::Close(_))) | None => return,
                            Some(Ok(_)) => {}
                            Some(Err(_)) => return,
                        }
                    }
                }
            }
        });
    }
}
