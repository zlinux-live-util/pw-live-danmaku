//! Loopback WebSocket outbound feed (`--ws [PORT]`), retained for Resonite/browser consumers.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{interval, timeout};
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Per-client bounded queues. A slow client that fills its queue loses the *newest* rows rather
/// than having older queued frames dropped (docs/ws-protocol.md §1): the byte stream always
/// carries a contiguous prefix of what was published.
const CLIENT_QUEUE: usize = 256;

#[derive(Clone, Default)]
pub struct WsHub {
    clients: Arc<Mutex<Vec<mpsc::Sender<String>>>>,
}

impl WsHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Non-blocking broadcast used by the publisher. Never waits on a slow client.
    pub fn publish(&self, line: String) {
        let Ok(mut clients) = self.clients.lock() else {
            return;
        };
        if clients.is_empty() {
            return;
        }
        clients.retain(|tx| !tx.is_closed());
        for tx in clients.iter() {
            let _ = tx.try_send(line.clone());
        }
    }

    fn subscribe(&self) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel(CLIENT_QUEUE);
        if let Ok(mut clients) = self.clients.lock() {
            // Reap signalled disconnects even if no messages were published in between.
            clients.retain(|tx| !tx.is_closed());
            clients.push(tx);
        }
        rx
    }
}

pub async fn run_ws_server(listener: TcpListener, hub: WsHub, stop: Arc<AtomicBool>) {
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        match timeout(Duration::from_millis(500), listener.accept()).await {
            Err(_) => continue,
            Ok(Ok((stream, _peer))) => {
                let hub = hub.clone();
                let stop = stop.clone();
                tokio::spawn(async move {
                    let Ok(ws) = timeout(
                        Duration::from_secs(10),
                        tokio_tungstenite::accept_async(stream),
                    )
                    .await
                    .unwrap_or_else(|_| Err(tokio_tungstenite::tungstenite::Error::ConnectionClosed))
                    else {
                        return;
                    };
                    serve_client(ws, hub, stop).await;
                });
            }
            Ok(Err(_)) => {
                // Persistent accept errors (for example EMFILE) must not spin at 100% CPU.
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn serve_client(
    mut ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    hub: WsHub,
    stop: Arc<AtomicBool>,
) {
    let mut rx = hub.subscribe();
    let mut stop_tick = interval(Duration::from_millis(250));
    stop_tick.tick().await;
    loop {
        tokio::select! {
            _ = stop_tick.tick() => {
                if stop.load(Ordering::Relaxed) {
                    let _ = timeout(Duration::from_secs(2), ws.close(None)).await;
                    return;
                }
            }
            line = rx.recv() => {
                match line {
                    Some(line) => {
                        let sent = timeout(
                            Duration::from_secs(10),
                            ws.send(WsMessage::Text(line.into())),
                        )
                        .await;
                        if !matches!(sent, Ok(Ok(()))) {
                            return;
                        }
                    }
                    None => return,
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Ping(p))) => {
                        let sent = timeout(
                            Duration::from_secs(10),
                            ws.send(WsMessage::Pong(p)),
                        )
                        .await;
                        if !matches!(sent, Ok(Ok(()))) {
                            return;
                        }
                    }
                    Some(Ok(WsMessage::Close(frame))) => {
                        // Echo the peer's close (including its status code), as documented.
                        let _ = timeout(Duration::from_secs(2), ws.close(frame)).await;
                        return;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return,
                }
            }
        }
    }
}
