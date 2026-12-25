//! The central dispatcher: merges raw messages, publishes finished rows to the TUI, overlay,
//! history and `--ws` feed, and owns reconnect/auto-recovery state.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::config::Options;
use crate::event::SourceEvent;
use crate::history::HistoryStore;
use crate::model::{EntryMerger, GiftMerger, Message, MsgKind};
use crate::official;
use crate::state::Shared;
use crate::stats;
use crate::web;
use crate::wire::wire_string;
use crate::ws_feed::WsHub;

pub struct CoreContext {
    pub opts: Options,
    pub shared: Shared,
    pub tui_tx: Option<std::sync::mpsc::Sender<Message>>,
    pub ws_tx: Option<WsHub>,
    pub history: Arc<Mutex<HistoryStore>>,
    pub stop: Arc<AtomicBool>,
    pub room_id: Arc<AtomicI64>,
    pub published: Arc<AtomicI64>,
}

fn now_ms() -> i64 {
    use std::sync::OnceLock;
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_millis() as i64
}

struct Publisher {
    ctx: CoreContext,
    entries: EntryMerger,
    gifts: GiftMerger,
}

impl Publisher {
    fn new(ctx: CoreContext) -> Self {
        let entries = EntryMerger::new(ctx.opts.entry_merge_ms);
        let gifts = GiftMerger::new(ctx.opts.gift_merge_ms);
        Self {
            ctx,
            entries,
            gifts,
        }
    }

    fn publish_row(&mut self, msg: Message) {
        // Shutdown is driven by dispatch_loop's top-of-loop stop check. Rows already pulled out
        // of a merger (or an event delivered just as `stop` was set) must still be published
        // instead of being silently dropped in the middle of a --count/signal race.
        if self.ctx.opts.count > 0
            && self.ctx.published.load(Ordering::Relaxed) >= i64::from(self.ctx.opts.count)
        {
            return;
        }
        if self.ctx.opts.verbose {
            eprintln!("[msg] {}: {}", msg.user, msg.plain_text());
        }
        {
            let mut shared = self.ctx.shared.lock().unwrap();
            shared.push(msg.clone());
        }
        if let Some(tx) = &self.ctx.tui_tx {
            let _ = tx.send(msg.clone());
        }
        if let Some(ws) = &self.ctx.ws_tx {
            let line = wire_string(&msg, self.ctx.opts.ws_rtf);
            ws.publish(line);
        }
        if msg.kind != MsgKind::Paid {
            let now = now_ms();
            let should_save = {
                let mut history = self.ctx.history.lock().unwrap();
                history.add(&msg, now)
            };
            if should_save {
                // Serialization and fsync can block for milliseconds; keep them off the async
                // dispatcher worker so heartbeats and reconnects stay responsive.
                tokio::task::block_in_place(|| {
                    let mut history = self.ctx.history.lock().unwrap();
                    history.save();
                });
            }
        }
        let n = self.ctx.published.fetch_add(1, Ordering::Relaxed) + 1;
        if self.ctx.opts.count > 0 && n >= i64::from(self.ctx.opts.count) {
            self.ctx.stop.store(true, Ordering::Relaxed);
        }
    }

    fn handle_message(&mut self, msg: Message) {
        match msg.kind {
            MsgKind::Entry => {
                if let Some(row) = self.entries.push(msg, now_ms()) {
                    self.publish_row(row);
                }
            }
            MsgKind::Gift => {
                let mut out = Vec::new();
                self.gifts.push(msg, now_ms(), &mut out);
                for row in out {
                    self.publish_row(row);
                }
            }
            _ => self.publish_row(msg),
        }
    }

    fn flush_due(&mut self) {
        let now = now_ms();
        if let Some(row) = self.entries.flush(now) {
            self.publish_row(row);
        }
        let mut out = Vec::new();
        self.gifts.flush(now, &mut out, false);
        for row in out {
            self.publish_row(row);
        }
    }

    /// Final flush for shutdown/disconnect. The `--count` ceiling in `publish_row` still caps
    /// the total; rows received before `stop` are published.
    fn flush_all(&mut self) {
        if let Some(row) = self.entries.flush_all() {
            self.publish_row(row);
        }
        let mut out = Vec::new();
        self.gifts.flush_all(&mut out);
        for row in out {
            self.publish_row(row);
        }
    }
}

async fn dispatch_loop(
    mut rx: UnboundedReceiver<SourceEvent>,
    ctx: CoreContext,
) {
    let mut publisher = Publisher::new(ctx);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.tick().await;
    let mut stop_tick = tokio::time::interval(Duration::from_millis(100));
    stop_tick.tick().await;
    loop {
        if publisher.ctx.stop.load(Ordering::Relaxed) {
            // Flush whatever finished before stopping so --count/exit is consistent.
            publisher.flush_all();
            break;
        }
        tokio::select! {
            _ = stop_tick.tick() => {}
            _ = tick.tick() => {
                publisher.flush_due();
            }
            ev = rx.recv() => {
                match ev {
                    Some(SourceEvent::Message(m)) => publisher.handle_message(m),
                    Some(SourceEvent::Stats(st)) => {
                        let mut shared = publisher.ctx.shared.lock().unwrap();
                        if st.online.is_some() { shared.stats.online = st.online; }
                        if st.watched.is_some() { shared.stats.watched = st.watched; }
                        if st.audience.is_some() { shared.stats.audience = st.audience; }
                        if st.rank1.is_some() { shared.stats.rank1 = st.rank1; }
                    }
                    Some(SourceEvent::Connected(text)) => {
                        if publisher.ctx.opts.verbose { eprintln!("[source] connected: {text}"); }
                        let _ = publisher.ctx.tx_connected(text);
                    }
                    Some(SourceEvent::Disconnected(text)) => {
                        if publisher.ctx.opts.verbose { eprintln!("[source] disconnected: {text}"); }
                        publisher.flush_all();
                        let mut shared = publisher.ctx.shared.lock().unwrap();
                        shared.connected = false;
                        shared.status = format!("disconnected: {text}");
                    }
                    Some(SourceEvent::Status(text)) => {
                        if publisher.ctx.opts.verbose { eprintln!("[source] status: {text}"); }
                        let mut shared = publisher.ctx.shared.lock().unwrap();
                        shared.status = text;
                    }
                    None => {
                        publisher.flush_all();
                        break;
                    }
                }
            }
        }
    }
}

impl CoreContext {
    fn tx_connected(&self, text: String) {
        let mut shared = self.shared.lock().unwrap();
        shared.connected = true;
        shared.status = text;
    }
}

/// Handles for the two tasks that must finish before the main thread snapshots final rows and
/// saves history: the dispatcher (which owns the pending merge flush) and the source (which
/// for the official source performs `/v2/app/end` cleanup).
pub struct CoreTasks {
    dispatch: tokio::task::JoinHandle<()>,
    source: tokio::task::JoinHandle<()>,
}

impl CoreTasks {
    /// Waits for stop-driven shutdown of the dispatcher and source, bounded so a wedged network
    /// call cannot keep the process alive forever.
    pub fn wait(&mut self, runtime: &tokio::runtime::Runtime, timeout: Duration) {
        runtime.block_on(async {
            let _ = tokio::time::timeout(timeout, &mut self.dispatch).await;
            let _ = tokio::time::timeout(timeout, &mut self.source).await;
        });
    }
}

/// Starts the background source, dispatcher, stats poller and seconds timer. Shutdown is driven
/// by `stop`; callers await `CoreTasks::wait` before taking the final snapshot/saving history.
pub fn spawn(runtime: &tokio::runtime::Runtime, ctx: CoreContext) -> Option<CoreTasks> {
    if ctx.opts.demo {
        return None;
    }
    let (tx, rx) = unbounded_channel::<SourceEvent>();
    let dispatch_ctx = CoreContext {
        opts: ctx.opts.clone(),
        shared: ctx.shared.clone(),
        tui_tx: ctx.tui_tx.clone(),
        ws_tx: ctx.ws_tx.clone(),
        history: ctx.history.clone(),
        stop: ctx.stop.clone(),
        room_id: ctx.room_id.clone(),
        published: ctx.published.clone(),
    };
    let dispatch = runtime.spawn(dispatch_loop(rx, dispatch_ctx));

    stats::spawn_poller(ctx.shared.clone(), ctx.room_id.clone(), ctx.stop.clone());

    let tx_source = tx.clone();
    let stop = ctx.stop.clone();
    let room_id = ctx.room_id.clone();
    // Seed the stats poller with a plain numeric room for either source; the official source
    // will overwrite this with the anchor room reported by /v2/app/start if it differs.
    if let Ok(n) = ctx.opts.room.trim().parse::<i64>() {
        if n > 0 {
            room_id.store(n, Ordering::Relaxed);
        }
    }
    let source = match ctx.opts.source.as_str() {
        "official" => {
            let ak = ctx.opts.access_key_id.clone();
            let sk = ctx.opts.access_key_secret.clone();
            let pid = ctx.opts.project_id;
            let code = ctx.opts.identity_code.clone();
            let expected_room = ctx.opts.room.trim().parse::<i64>().ok().filter(|n| *n > 0);
            let verbose = ctx.opts.verbose;
            runtime.spawn(official::run_official(
                ak,
                sk,
                pid,
                code,
                tx_source,
                stop,
                room_id,
                expected_room,
                verbose,
            ))
        }
        _ => {
            let cookie = ctx.opts.cookie.clone();
            let room = ctx.opts.room.clone();
            runtime.spawn(web::run_web(cookie, room, tx_source, stop, room_id))
        }
    };

    if ctx.opts.seconds > 0 {
        let stop = ctx.stop.clone();
        let secs = ctx.opts.seconds as u64;
        runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            stop.store(true, Ordering::Relaxed);
        });
    }
    Some(CoreTasks { dispatch, source })
}
