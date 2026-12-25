mod config;
mod core;
mod demo;
mod event;
mod history;
mod http_util;
mod images_tui;
mod model;
mod official;
mod overlay;
mod pb;
mod pipewire;
mod protocol_line;
mod render_tui;
mod state;
mod stats;
mod tui;
mod web;
mod wire;
mod ws_feed;

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use clap::Parser;

use crate::config::{Cli, Options};
use crate::history::HistoryStore;
use crate::model::Message;
use crate::overlay::{OverlayContext, OverlayRenderer, OverlayTokens};
use crate::state::{RankEntry, RoomStats, SharedState};
use crate::wire::wire_string;

fn overlay_tokens(opts: &Options) -> OverlayTokens {
    let mut tok = OverlayTokens::default();
    if !opts.font.is_empty() {
        tok.font = opts.font.clone();
    }
    if !opts.font_files.is_empty() {
        tok.font_files = opts.font_files.clone();
    }
    if opts.font_size > 0.0 {
        tok.font_body = opts.font_size;
        tok.font_user = opts.font_size;
        tok.font_card_amount = opts.font_size;
        tok.font_card_name = opts.font_size + 2.0;
    }
    if opts.card_font_size > 0.0 {
        tok.font_card_name = opts.card_font_size;
        tok.font_card_amount = opts.card_font_size;
    }
    tok
}

fn write_png(path: &str, width: i32, height: i32, bgra: &[u8]) -> Result<()> {
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for (i, px) in bgra.chunks_exact(4).enumerate() {
        let b = px[0];
        let g = px[1];
        let r = px[2];
        let a = px[3];
        let off = i * 4;
        if a == 0 {
            continue;
        }
        let a32 = u32::from(a);
        rgba[off] = ((u32::from(r) * 255 + a32 / 2) / a32).min(255) as u8;
        rgba[off + 1] = ((u32::from(g) * 255 + a32 / 2) / a32).min(255) as u8;
        rgba[off + 2] = ((u32::from(b) * 255 + a32 / 2) / a32).min(255) as u8;
        rgba[off + 3] = a;
    }
    image::save_buffer(path, &rgba, width as u32, height as u32, image::ColorType::Rgba8)?;
    Ok(())
}

fn title_of(opts: &Options) -> String {
    if opts.demo {
        return "demo".into();
    }
    if opts.room.is_empty() {
        "official (room from identity code)".into()
    } else {
        format!("{} {}", opts.source, opts.room)
    }
}

struct OverlayHandle {
    bridge: Option<pipewire::PwBridge>,
    thread: Option<std::thread::JoinHandle<()>>,
    ctx: Option<*mut OverlayContext>,
    ptr: usize,
}

impl OverlayHandle {
    fn empty() -> Self {
        Self {
            bridge: None,
            thread: None,
            ctx: None,
            ptr: 0,
        }
    }
    fn stop(&mut self) {
        if self.ptr != 0 {
            pipewire::quit_bridge(self.ptr);
        }
        if let Some(th) = self.thread.take() {
            let _ = th.join();
        }
        self.bridge.take();
        if let Some(ptr) = self.ctx.take() {
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }
        self.ptr = 0;
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let opts = config::load(&cli)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    let shared = Arc::new(Mutex::new(SharedState::default()));
    let stop = Arc::new(AtomicBool::new(false));
    spawn_signal_handler(&runtime, stop.clone());
    let room_id = Arc::new(AtomicI64::new(0));
    let published = Arc::new(AtomicI64::new(0));

    // History: restore before anything starts, and seed the window so short runs do not shrink it.
    let history_path = if opts.history_file.is_empty() {
        HistoryStore::default_path()
    } else {
        opts.history_file.clone()
    };
    let mut history = HistoryStore::new(history_path, opts.history_rows.max(0) as usize);
    history.set_room(&opts.room);
    let past = if opts.demo { Vec::new() } else { history.restore() };
    let history = Arc::new(Mutex::new(history));

    let (tui_tx, tui_rx) = std::sync::mpsc::channel::<Message>();
    let tui_tx_opt = if opts.tui { Some(tui_tx.clone()) } else { None };
    if !past.is_empty() {
        {
            let mut st = shared.lock().unwrap();
            for m in &past {
                st.messages.push_back(m.clone());
            }
        }
        if let Some(tx) = &tui_tx_opt {
            for m in &past {
                let _ = tx.send(m.clone());
            }
        }
    }

    // --ws output feed (loopback WebSocket, kept for Resonite/browser consumers).
    let mut ws_tx_opt = None;
    if opts.ws_port > 0 {
        let std_listener = std::net::TcpListener::bind(("127.0.0.1", opts.ws_port))
            .map_err(|e| anyhow!("cannot serve the --ws feed on 127.0.0.1:{}: {e}", opts.ws_port))?;
        std_listener.set_nonblocking(true)?;
        let _guard = runtime.enter();
        let listener = tokio::net::TcpListener::from_std(std_listener)?;
        let (ws_tx, _) = tokio::sync::broadcast::channel::<String>(256);
        runtime.spawn(ws_feed::run_ws_server(listener, ws_tx.clone(), stop.clone()));
        ws_tx_opt = Some(ws_tx);
    }

    // Demo messages bypass the network and history, but still go to the TUI/overlay/--ws.
    if opts.demo {
        for m in demo::demo_messages() {
            {
                let mut st = shared.lock().unwrap();
                st.push(m.clone());
            }
            if let Some(tx) = &tui_tx_opt {
                let _ = tx.send(m.clone());
            }
            if let Some(ws) = &ws_tx_opt {
                let _ = ws.send(wire_string(&m, opts.ws_rtf));
            }
        }
        let mut st = shared.lock().unwrap();
        st.connected = true;
        st.status = "demo".into();
        st.stats = RoomStats {
            online: Some(1234),
            watched: Some(5678),
            audience: Some(321),
            rank1: Some(RankEntry {
                uid: 1,
                name: "榜一大哥".into(),
                score: 123456,
                rank: 1,
            }),
        };
        drop(st);
    } else {
        let ctx = core::CoreContext {
            opts: opts.clone(),
            shared: shared.clone(),
            tui_tx: tui_tx_opt.clone(),
            ws_tx: ws_tx_opt.clone(),
            history: history.clone(),
            stop: stop.clone(),
            room_id: room_id.clone(),
            published: published.clone(),
        };
        core::spawn(&runtime, ctx);
    }

    let mut overlay_handle = OverlayHandle::empty();

    // --dump renders one frame and exits (no PipeWire required).
    if !opts.dump.is_empty() {
        let want = if opts.count > 0 {
            opts.count as i64
        } else {
            6
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        while !stop.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
            let n = {
                let st = shared.lock().unwrap();
                st.total as i64
            };
            if n >= want {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        stop.store(true, Ordering::Relaxed);
        let messages = {
            let st = shared.lock().unwrap();
            st.messages.iter().cloned().collect::<Vec<_>>()
        };
        let mut renderer = OverlayRenderer::new(opts.width, opts.height, overlay_tokens(&opts))?;
        let mut buf = vec![0u8; (opts.width as usize) * (opts.height as usize) * 4];
        renderer.render_to(
            buf.as_mut_ptr(),
            opts.width * 4,
            opts.width,
            opts.height,
            messages,
        );
        write_png(&opts.dump, opts.width, opts.height, &buf)?;
        history.lock().unwrap().save();
        println!("Wrote {} ({}x{})", opts.dump, opts.width, opts.height);
        return Ok(());
    }

    if opts.overlay {
        let renderer = OverlayRenderer::new(opts.width, opts.height, overlay_tokens(&opts))?;
        let ctx = Box::new(OverlayContext {
            shared: shared.clone(),
            renderer,
        });
        let ctx_ptr = Box::into_raw(ctx);
        let bridge = pipewire::PwBridge::create(
            opts.width,
            opts.height,
            opts.fps,
            &opts.node,
            &opts.desc,
            opts.verbose,
            overlay::frame_callback,
            Some(overlay::state_callback),
            ctx_ptr as *mut std::ffi::c_void,
        )
        .map_err(|e| {
            unsafe { drop(Box::from_raw(ctx_ptr)) };
            anyhow!(e)
        })?;
        bridge.start().map_err(|e| anyhow!(e))?;
        let ptr = bridge.raw_usize();
        let thread = std::thread::spawn(move || pipewire::run_bridge(ptr));
        overlay_handle = OverlayHandle {
            bridge: Some(bridge),
            thread: Some(thread),
            ctx: Some(ctx_ptr),
            ptr,
        };
        println!(
            "pw-live-danmaku overlay started\n  PipeWire node: {}\n  Desc: {}\n  Size: {}x{} @ {} fps",
            opts.node, opts.desc, opts.width, opts.height, opts.fps
        );
    }

    if opts.tui {
        let title = title_of(&opts);
        let topts = tui::TuiOptions {
            images: opts.tui_images,
            max_messages: opts.max_messages,
            title,
        };
        let result = tui::run(topts, shared.clone(), tui_rx, stop.clone());
        stop.store(true, Ordering::Relaxed);
        overlay_handle.stop();
        history.lock().unwrap().save();
        runtime.shutdown_timeout(Duration::from_secs(2));
        return result;
    }

    if opts.overlay {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        stop.store(true, Ordering::Relaxed);
        overlay_handle.stop();
        history.lock().unwrap().save();
        runtime.shutdown_timeout(Duration::from_secs(2));
        return Ok(());
    }

    // Should be unreachable because config::load defaults to TUI when neither flag is set.
    stop.store(true, Ordering::Relaxed);
    overlay_handle.stop();
    history.lock().unwrap().save();
    Ok(())
}

fn spawn_signal_handler(runtime: &tokio::runtime::Runtime, stop: Arc<AtomicBool>) {
    runtime.spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let mut sighup = signal(SignalKind::hangup()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    match sigterm.as_mut() {
                        Some(s) => { s.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {}
                _ = async {
                    match sighup.as_mut() {
                        Some(s) => { s.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        stop.store(true, Ordering::Relaxed);
    });
}

// Keep the stats type imported for downstream helpers.
#[allow(dead_code)]
fn _stats_type(_: RoomStats) {}
