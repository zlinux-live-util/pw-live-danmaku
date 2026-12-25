//! Optional PipeWire overlay rendered offscreen with CPUI.
//!
//! The visual language follows the original C++ panel: transparent background, bottom-aligned chat,
//! left role bar, circular avatars, dimmed ambient rows, opaque membership cards, cyan pinned super
//! chats at the top. Viewer statistics are TUI-only.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use cpui::{
    App, Bitmap, Color, Context, FontSet, FontSpec, GenericFamily, Offscreen, Place, RichTextUi,
    Theme, Ui,
};
use image::DynamicImage;

use crate::http_util::agent;
use crate::model::{FragmentKind, Message, MsgKind, UserType, https_url};
use crate::state::Shared;
use crate::wire::gift_verb_and_name;

const PAD_X: f32 = 20.0;
const PAD_RIGHT: f32 = 6.0;
const ROW_GAP: f32 = 4.0;
const BAR_WIDTH: f32 = 8.0;
const DIM_ALPHA: f32 = 0.5;
const FADE_MS: i64 = 600;

const WHITE: Color = Color::hex(0xffffff);
const TEXT_COLOR: Color = Color::hex(0xf0f2f5);
const NAME_NORMAL: Color = Color::hex(0x9aa0a6);
const NAME_MEMBER: Color = Color::hex(0x0f9d58);
const NAME_MODERATOR: Color = Color::hex(0x5e84f1);
const NAME_OWNER: Color = Color::hex(0xffd600);
const GIFT_VERB: Color = Color::hex(0xf5c542);
const GIFT_NAME: Color = Color::hex(0xfb7299);
const GUARD_GREEN: Color = Color::hex(0x0f9d58);
const PAID_CYAN: Color = Color::hex(0x00b8d4);
const AVATAR_PLACEHOLDER: Color = Color::hex(0x8c949e);

#[derive(Clone)]
pub struct OverlayTokens {
    pub font: String,
    pub font_files: Vec<String>,
    pub font_body: f64,
    pub font_user: f64,
    pub font_card_name: f64,
    pub font_card_amount: f64,
}

impl Default for OverlayTokens {
    fn default() -> Self {
        Self {
            font: "Noto Sans CJK SC,Sarasa Mono CL,DejaVu Sans,sans-serif".into(),
            font_files: Vec::new(),
            font_body: 28.0,
            font_user: 28.0,
            font_card_name: 30.0,
            font_card_amount: 28.0,
        }
    }
}

struct Pinned {
    msg: Message,
    shown_ms: i64,
}

pub struct OverlayRenderer {
    width: i32,
    height: i32,
    ctx: Context,
    target: Offscreen,
    fonts: FontSet,
    app: OverlayApp,
}

impl OverlayRenderer {
    pub fn new(width: i32, height: i32, tokens: OverlayTokens) -> anyhow::Result<Self> {
        let width = width.max(1);
        let height = height.max(1);
        let mut fonts = FontSet::default();
        for raw in tokens.font.split(',') {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            fonts.ui.push(font_spec(name));
        }
        for path in &tokens.font_files {
            let path = path.trim();
            if !path.is_empty() {
                fonts.ui.push(FontSpec::Path(path.into()));
            }
        }
        let target = Offscreen::with_fonts(width as f32, height as f32, 1.0, &fonts)
            .map_err(|e| anyhow!("cannot create cpui offscreen target: {e}"))?
            .transparent(true);
        let ctx = Context::new(Theme::dark());
        let app = OverlayApp {
            width: width as f32,
            height: height as f32,
            tok: tokens,
            messages: Arc::new(Vec::new()),
            images: ImageCache::new(),
            pinned: Vec::new(),
            pinned_seen: HashSet::new(),
            now: 0,
        };
        Ok(Self {
            width,
            height,
            ctx,
            target,
            fonts,
            app,
        })
    }

    pub fn render_to(
        &mut self,
        dst: *mut u8,
        dst_stride: i32,
        w: i32,
        h: i32,
        messages: Arc<Vec<Message>>,
    ) {
        if dst.is_null() || dst_stride < 0 || w <= 0 || h <= 0 {
            return;
        }
        // PipeWire hands us the negotiated size, which may differ from the configured size.
        // Re-layout at that size instead of clipping the top-left of a larger canvas (which
        // would cut off the newest, bottom-aligned rows).
        if w != self.width || h != self.height {
            if let Ok(target) = Offscreen::with_fonts(w as f32, h as f32, 1.0, &self.fonts) {
                self.target = target.transparent(true);
                self.width = w;
                self.height = h;
                self.app.width = w as f32;
                self.app.height = h as f32;
            }
        }
        let now = now_ms();
        self.app.now = now;
        self.app.images.poll();
        self.app.request_images(messages.as_slice());
        self.app.ingest_pinned(messages.as_slice(), now);
        self.app.messages = messages;
        self.app.pinned.retain(|p| {
            let dwell = if p.msg.duration_ms > 0 {
                p.msg.duration_ms
            } else {
                dwell_for(p.msg.amount_value)
            };
            now - p.shown_ms < dwell.saturating_add(FADE_MS)
        });

        let Self {
            width,
            height,
            ctx,
            target,
            app,
            ..
        } = self;
        let _ = ctx.frame(target, app);

        let snapshot = target.snapshot();
        let copy_w = w.min(snapshot.width as i32).min(*width);
        let copy_h = h.min(snapshot.height as i32).min(*height);
        if copy_w <= 0 || copy_h <= 0 {
            return;
        }
        let row_bytes = copy_w * 4;
        if dst_stride < row_bytes {
            return;
        }
        let src_stride = snapshot.width as usize;
        let copy_w = copy_w as usize;
        for y in 0..copy_h as usize {
            let start = y * src_stride;
            let Some(row) = snapshot.pixels.get(start..start + copy_w) else {
                return;
            };
            let bytes =
                unsafe { std::slice::from_raw_parts(row.as_ptr().cast::<u8>(), copy_w * 4) };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    dst.add(y * dst_stride as usize),
                    bytes.len(),
                );
            }
        }
    }
}

fn font_spec(name: &str) -> FontSpec {
    match GenericFamily::from_name(name) {
        Some(family) => FontSpec::Generic(family),
        None => FontSpec::Name(name.to_owned()),
    }
}

struct OverlayApp {
    width: f32,
    height: f32,
    tok: OverlayTokens,
    messages: Arc<Vec<Message>>,
    images: ImageCache,
    pinned: Vec<Pinned>,
    pinned_seen: HashSet<u64>,
    now: i64,
}

fn pin_key(m: &Message) -> u64 {
    if m.seq != 0 {
        return m.seq;
    }
    // Synthetic messages (tests/--demo before SharedState) have no sequence number. Hash the
    // identifying content so equal rows still deduplicate deterministically.
    let mut h: u64 = 1469598103934665603;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(1099511628211);
        }
    };
    feed(&m.ts_ms.to_le_bytes());
    feed(m.user.as_bytes());
    feed(m.plain_text().as_bytes());
    h
}

impl OverlayApp {
    fn request_images(&mut self, messages: &[Message]) {
        // Only avatars that `draw_plain_row` will actually look up are fetched; emote/gift-icon
        // fragments are text tokens and card rows (Paid/Membership) never draw an avatar. Keep
        // the cache bounded to the active snapshot instead of growing for the process lifetime.
        let needed: HashSet<&str> = messages
            .iter()
            .filter(|m| m.kind != MsgKind::Paid && has_avatar_box(m.kind) && !m.avatar_url.is_empty())
            .map(|m| m.avatar_url.as_str())
            .collect();
        self.images.retain_urls(&needed);
        for m in messages.iter().rev() {
            if m.kind != MsgKind::Paid
                && has_avatar_box(m.kind)
                && !m.avatar_url.is_empty()
            {
                self.images.request(&m.avatar_url);
            }
        }
    }

    fn ingest_pinned(&mut self, messages: &[Message], now: i64) {
        // Remember which paid rows have already been pinned. The set is pruned to paid rows
        // still present in the window, so it stays bounded while still preventing an expired
        // card from being re-ingested every frame while its row remains in the scrollback.
        self.pinned_seen.retain(|key| {
            messages
                .iter()
                .any(|m| m.kind == MsgKind::Paid && pin_key(m) == *key)
        });
        for m in messages {
            if m.kind != MsgKind::Paid {
                continue;
            }
            let key = pin_key(m);
            if !self.pinned_seen.insert(key) {
                continue;
            }
            self.pinned.insert(
                0,
                Pinned {
                    msg: m.clone(),
                    shown_ms: now,
                },
            );
            if self.pinned.len() > 8 {
                self.pinned.truncate(8);
            }
        }
    }
}

impl App for OverlayApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let w = self.width;
        let h = self.height;
        let tok = &self.tok;
        let images = &self.images;
        let pinned = &self.pinned;
        let messages = self.messages.as_slice();
        let now = self.now;
        let body = (tok.font_body as f32).max(1.0);

        // Only declare rows that could possibly fit at the minimum row height; the rest are
        // clipped above the top edge by the bottom-aligned container.
        let min_row = (body + ROW_GAP).max(1.0);
        let max_rows = ((h / min_row).ceil() as usize).max(1) + 2;
        let mut selected = 0usize;
        let mut start = messages.len();
        for (i, m) in messages.iter().enumerate().rev() {
            if m.kind == MsgKind::Paid {
                continue;
            }
            start = i;
            selected += 1;
            if selected >= max_rows {
                break;
            }
        }

        ui.column()
            .w(w)
            .h(h)
            .overflow_hidden()
            .children(|ui| {
                // Anchor the stack to the bottom with absolute positioning: a bottom-justified
                // column stops offsetting once its children exceed the height, which would clip
                // the newest row at the bottom instead of the oldest row at the top.
                ui.column()
                    .absolute()
                    .left(0.0)
                    .bottom(ROW_GAP)
                    .w(w)
                    .gap(ROW_GAP)
                    .children(|ui| {
                        for m in messages[start..].iter().filter(|m| m.kind != MsgKind::Paid) {
                            draw_chat_row(ui, w, tok, images, m);
                        }
                    });
            });

        if !pinned.is_empty() {
            ui.overlay(Place::At(0.0, 0.0))
                .w(w)
                .h(h)
                .gap(ROW_GAP)
                .overflow_hidden()
                .children(|ui| {
                    for p in pinned {
                        let alpha = pinned_alpha(p, now);
                        if alpha <= 0.0 {
                            continue;
                        }
                        draw_pinned_card(ui, w, tok, &p.msg, alpha);
                    }
                });
        }
    }
}

fn pinned_alpha(p: &Pinned, now: i64) -> f32 {
    let dwell = if p.msg.duration_ms > 0 {
        p.msg.duration_ms
    } else {
        dwell_for(p.msg.amount_value)
    };
    let held = now - p.shown_ms;
    if held <= dwell {
        1.0
    } else {
        (1.0 - (held - dwell) as f32 / FADE_MS as f32).clamp(0.0, 1.0)
    }
}

fn draw_chat_row(ui: &mut Ui<'_>, w: f32, tok: &OverlayTokens, images: &ImageCache, m: &Message) {
    if m.kind.is_card() {
        let bg = if m.kind == MsgKind::Membership {
            GUARD_GREEN
        } else {
            PAID_CYAN
        };
        draw_card(ui, w, tok, m, bg, 1.0);
    } else {
        draw_plain_row(ui, w, tok, images, m);
    }
}

fn draw_plain_row(ui: &mut Ui<'_>, w: f32, tok: &OverlayTokens, images: &ImageCache, m: &Message) {
    let body = (tok.font_body as f32).max(1.0);
    let avatar_box = (body * 0.95).max(18.0);
    let has_avatar = has_avatar_box(m.kind) && !m.avatar_url.is_empty();
    let has_bar = has_bar(m.kind);
    let ambient = m.kind.is_ambient();

    let row = ui.row().w(w).items_start().gap(0.0);
    let row = if ambient { row.opacity(DIM_ALPHA) } else { row };
    row.children(|ui| {
        if has_bar {
            let (color, alpha) = bar_color(m);
            ui.column()
                .w(BAR_WIDTH)
                .self_stretch()
                .bg(color.alpha(alpha));
        }
        let left_pad = if has_bar { PAD_X - BAR_WIDTH } else { PAD_X };
        let content = ui.row().w_fill().pl(left_pad).pr(PAD_RIGHT).items_start();
        let content = if has_avatar {
            content.gap(10.0)
        } else {
            content.gap(0.0)
        };
        content.children(|ui| {
            if has_avatar {
                if let Some(bitmap) = images.get(&m.avatar_url) {
                    ui.avatar(&m.user).image(bitmap).size(avatar_box);
                } else {
                    ui.stack()
                        .size(avatar_box, avatar_box)
                        .rounded_full()
                        .bg(AVATAR_PLACEHOLDER);
                }
            }
            ui.rich_text::<()>(|t| emit_row_runs(t, m))
                .w_fill()
                .text_size(body);
        });
    });
}

fn draw_card(ui: &mut Ui<'_>, w: f32, tok: &OverlayTokens, m: &Message, bg: Color, alpha: f32) {
    let card = ui
        .column()
        .w(w)
        .px(PAD_X)
        .py(ROW_GAP)
        .gap(0.0)
        .rounded(6.0)
        .bg(bg);
    let card = if alpha < 1.0 {
        card.opacity(alpha)
    } else {
        card
    };
    card.children(|ui| {
        if !m.user.is_empty() {
            ui.text(&m.user)
                .text_size(tok.font_card_name as f32)
                .font_bold()
                .text_color(TEXT_COLOR)
                .w_fill();
        }
        if !m.amount.is_empty() {
            ui.text(&m.amount)
                .text_size(tok.font_card_amount as f32)
                .font_bold()
                .text_color(TEXT_COLOR)
                .w_fill();
        }
        if m.parts.iter().any(|f| !f.text.is_empty()) {
            ui.rich_text::<()>(|t| {
                for f in &m.parts {
                    if !f.text.is_empty() {
                        push_run(t, &f.text, TEXT_COLOR);
                    }
                }
            })
            .w_fill()
            .text_size(tok.font_body as f32);
        }
    });
}

fn draw_pinned_card(ui: &mut Ui<'_>, w: f32, tok: &OverlayTokens, m: &Message, alpha: f32) {
    draw_card(ui, w, tok, m, PAID_CYAN, alpha);
}

fn user_color(m: &Message) -> Color {
    if m.user_color != 0 {
        Color::hex(m.user_color & 0x00ff_ffff)
    } else {
        match m.user_type {
            UserType::Owner => NAME_OWNER,
            UserType::Moderator => NAME_MODERATOR,
            UserType::Member => NAME_MEMBER,
            UserType::Normal => NAME_NORMAL,
        }
    }
}

fn bar_color(m: &Message) -> (Color, f32) {
    if m.kind == MsgKind::Gift {
        return (GIFT_VERB, 1.0);
    }
    match m.user_type {
        UserType::Owner => (NAME_OWNER, 1.0),
        UserType::Moderator => (NAME_MODERATOR, 1.0),
        UserType::Member => (NAME_MEMBER, 1.0),
        UserType::Normal => (WHITE, 0.5),
    }
}

fn push_run(t: &mut RichTextUi<'_, '_, ()>, text: impl std::fmt::Display, color: Color) {
    t.text(text).font_bold().text_color(color);
}

fn emit_row_runs(t: &mut RichTextUi<'_, '_, ()>, m: &Message) {
    let color = user_color(m);
    match m.kind {
        MsgKind::Gift => {
            let (verb, name) = gift_verb_and_name(m);
            let verb = if verb.is_empty() {
                "送出".to_owned()
            } else {
                verb
            };
            push_run(t, &m.user, color);
            push_run(t, " ", TEXT_COLOR);
            push_run(t, verb, GIFT_VERB);
            push_run(t, " ", TEXT_COLOR);
            push_run(t, name, GIFT_NAME);
            if m.count > 1 {
                push_run(t, " ", TEXT_COLOR);
                push_run(t, format_args!("×{}", m.count), GIFT_VERB);
            }
        }
        MsgKind::Like | MsgKind::Follow | MsgKind::Share | MsgKind::Entry => {
            push_run(t, &m.user, color);
            push_run(t, " ", color);
            for f in &m.parts {
                if !f.text.is_empty() {
                    push_run(t, &f.text, color);
                }
            }
        }
        MsgKind::Paid => {
            push_run(t, &m.user, TEXT_COLOR);
            push_run(t, ": ", TEXT_COLOR);
            for f in &m.parts {
                if !f.text.is_empty() {
                    push_run(t, &f.text, TEXT_COLOR);
                }
            }
        }
        _ => {
            push_run(t, format_args!("{}:", m.user), color);
            push_run(t, " ", TEXT_COLOR);
            for f in &m.parts {
                let run_color = if f.verb {
                    GIFT_VERB
                } else if m.kind == MsgKind::Gift && f.kind == FragmentKind::Emote {
                    GIFT_NAME
                } else {
                    WHITE
                };
                push_run(t, &f.text, run_color);
            }
        }
    }
}

fn has_avatar_box(kind: MsgKind) -> bool {
    !matches!(
        kind,
        MsgKind::Entry | MsgKind::Follow | MsgKind::Share | MsgKind::Membership
    )
}

fn has_bar(kind: MsgKind) -> bool {
    !kind.is_ambient()
}

fn dwell_for(amount: i64) -> i64 {
    if amount >= 2000 {
        2 * 60 * 60 * 1000
    } else if amount >= 1000 {
        60 * 60 * 1000
    } else if amount >= 500 {
        30 * 60 * 1000
    } else if amount >= 100 {
        5 * 60 * 1000
    } else if amount >= 50 {
        2 * 60 * 1000
    } else {
        60 * 1000
    }
}

fn now_ms() -> i64 {
    use std::sync::OnceLock;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as i64
}

struct ImageCache {
    tx: SyncSender<String>,
    rx: Receiver<(String, Result<DynamicImage, String>)>,
    requested: HashSet<String>,
    failed: HashSet<String>,
    bitmaps: HashMap<String, Bitmap>,
    active: Arc<std::sync::Mutex<HashSet<String>>>,
}

const IMAGE_QUEUE: usize = 64;

impl ImageCache {
    fn new() -> Self {
        let (tx, req_rx) = mpsc::sync_channel::<String>(IMAGE_QUEUE);
        let (res_tx, rx) = mpsc::channel::<(String, Result<DynamicImage, String>)>();
        let active: Arc<std::sync::Mutex<HashSet<String>>> =
            Arc::new(std::sync::Mutex::new(HashSet::new()));
        let worker_active = Arc::clone(&active);
        thread::spawn(move || {
            let agent = agent(Duration::from_secs(6));
            while let Ok(url) = req_rx.recv() {
                let still_wanted = worker_active
                    .lock()
                    .map(|set| set.contains(&url))
                    .unwrap_or(false);
                if !still_wanted {
                    continue;
                }
                let result = fetch_image(&agent, &url);
                if res_tx.send((url, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            tx,
            rx,
            requested: HashSet::new(),
            failed: HashSet::new(),
            bitmaps: HashMap::new(),
            active,
        }
    }

    fn retain_urls(&mut self, needed: &HashSet<&str>) {
        self.requested.retain(|u| needed.contains(u.as_str()));
        self.failed.retain(|u| needed.contains(u.as_str()));
        self.bitmaps.retain(|u, _| needed.contains(u.as_str()));
        if let Ok(mut active) = self.active.lock() {
            active.retain(|u| needed.contains(u.as_str()));
        }
    }

    fn request(&mut self, url: &str) {
        if url.is_empty() || self.requested.contains(url) || self.failed.contains(url) {
            return;
        }
        self.requested.insert(url.to_owned());
        if let Ok(mut active) = self.active.lock() {
            active.insert(url.to_owned());
        }
        if let Err(TrySendError::Full(_)) = self.tx.try_send(url.to_owned()) {
            // Queue is full of stale requests; drop this one and let a later frame retry
            // once the window moves on.
            self.requested.remove(url);
            if let Ok(mut active) = self.active.lock() {
                active.remove(url);
            }
        }
    }

    fn poll(&mut self) {
        while let Ok((url, res)) = self.rx.try_recv() {
            if !self.requested.contains(&url) {
                continue;
            }
            match res.ok().and_then(dynamic_to_bitmap) {
                Some(bitmap) => {
                    self.bitmaps.insert(url, bitmap);
                }
                None => {
                    self.failed.insert(url);
                }
            }
        }
    }

    fn get(&self, url: &str) -> Option<&Bitmap> {
        self.bitmaps.get(url)
    }
}

fn fetch_image(agent: &ureq::Agent, url: &str) -> Result<DynamicImage, String> {
    let url = https_url(url);
    let mut resp = agent
        .get(&url)
        .header("User-Agent", "pw-live-danmaku/0.2")
        .call()
        .map_err(|e| e.to_string())?;
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?;
    Ok(img.resize(96, 96, image::imageops::FilterType::Triangle))
}

fn dynamic_to_bitmap(img: DynamicImage) -> Option<Bitmap> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Bitmap::from_rgba(w, h, rgba.into_raw())
}

/// FFI context passed through PipeWire's frame callback.
pub struct OverlayContext {
    pub shared: Shared,
    pub renderer: OverlayRenderer,
    cached_revision: u64,
    cached_messages: Arc<Vec<Message>>,
}

impl OverlayContext {
    pub fn new(shared: Shared, renderer: OverlayRenderer) -> Self {
        Self {
            shared,
            renderer,
            cached_revision: 0,
            cached_messages: Arc::new(Vec::new()),
        }
    }
}

pub unsafe extern "C" fn frame_callback(
    dst: *mut u8,
    stride: i32,
    width: i32,
    height: i32,
    user: *mut std::ffi::c_void,
) {
    if user.is_null() {
        return;
    }
    let ctx = unsafe { &mut *(user as *mut OverlayContext) };
    // Clone the message window only when SharedState actually changed; most frames reuse the
    // previous Arc instead of deep-cloning up to 160 Messages on the PipeWire thread.
    let messages = {
        let Ok(state) = ctx.shared.lock() else {
            return;
        };
        if state.revision != ctx.cached_revision {
            let mut snapshot: Vec<Message> = state.messages.iter().rev().take(160).cloned().collect();
            snapshot.reverse();
            ctx.cached_messages = Arc::new(snapshot);
            ctx.cached_revision = state.revision;
        }
        Arc::clone(&ctx.cached_messages)
    };
    ctx.renderer.render_to(dst, stride, width, height, messages);
}

pub extern "C" fn state_callback(streaming: i32, _user: *mut std::ffi::c_void) {
    if streaming != 0 {
        // Consumer attached; nothing to reset for the stateless renderer.
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use crate::demo;
    use crate::model::{Fragment, Message, MsgKind, UserType};

    fn bench_messages() -> Vec<Message> {
        let templates = demo::demo_messages();
        let mut out = Vec::with_capacity(160);
        for i in 0..160 {
            let mut m = templates[i % templates.len()].clone();
            if m.kind == MsgKind::Text {
                m.user = format!("观众{}", i % 37);
                m.user_type = match i % 4 {
                    0 => UserType::Normal,
                    1 => UserType::Member,
                    2 => UserType::Moderator,
                    _ => UserType::Owner,
                };
                m.parts = vec![Fragment::text(format!(
                    "这是第 {} 条基准测试消息，用来模拟较长的弹幕并触发折行、头像和颜色布局",
                    i
                ))];
            }
            out.push(m);
        }
        out
    }

    fn report(name: &str, mut times: Vec<Duration>) {
        times.sort();
        let n = times.len();
        let p50 = times[n / 2];
        let p95 = times[(n * 95 / 100).min(n - 1)];
        let avg = times.iter().sum::<Duration>() / n as u32;
        println!(
            "{name}: n={n} avg={:.3}ms p50={:.3}ms p95={:.3}ms",
            avg.as_secs_f64() * 1000.0,
            p50.as_secs_f64() * 1000.0,
            p95.as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn overflowing_chat_keeps_bottom_padding() {
        const W: i32 = 480;
        const H: i32 = 350;
        let mut renderer = OverlayRenderer::new(W, H, OverlayTokens::default()).expect("renderer");
        let mut buf = vec![0u8; (W as usize) * (H as usize) * 4];
        renderer.render_to(
            buf.as_mut_ptr(),
            W * 4,
            W,
            H,
            Arc::new(crate::demo::demo_messages()),
        );
        let row = |y: usize| &buf[y * (W as usize) * 4..(y + 1) * (W as usize) * 4];
        for y in (H as usize - 2)..(H as usize) {
            assert!(
                row(y).chunks_exact(4).all(|p| p[3] == 0),
                "bottom padding row {y} has content"
            );
        }
        let content_near_bottom = ((H as usize - 12)..(H as usize - 2))
            .filter(|&y| row(y).chunks_exact(4).any(|p| p[3] > 0))
            .count();
        assert!(content_near_bottom > 0, "chat should be anchored at the bottom");
    }

    #[test]
    fn expired_pinned_card_is_not_reingested() {
        const W: i32 = 480;
        const H: i32 = 350;
        let mut renderer = OverlayRenderer::new(W, H, OverlayTokens::default()).expect("renderer");
        let mut buf = vec![0u8; (W as usize) * (H as usize) * 4];
        let mut m = Message::default();
        m.kind = MsgKind::Paid;
        m.seq = 42;
        m.user = "p".into();
        m.amount = "CN¥30".into();
        let msgs = Arc::new(vec![m]);
        renderer.render_to(buf.as_mut_ptr(), W * 4, W, H, Arc::clone(&msgs));
        assert_eq!(renderer.app.pinned.len(), 1);
        renderer.app.pinned[0].shown_ms -= 120_000;
        renderer.render_to(buf.as_mut_ptr(), W * 4, W, H, Arc::clone(&msgs));
        assert!(renderer.app.pinned.is_empty());
        renderer.render_to(buf.as_mut_ptr(), W * 4, W, H, Arc::clone(&msgs));
        assert!(renderer.app.pinned.is_empty());
    }

    #[test]
    fn negotiated_size_relayouts_instead_of_clipping() {
        const W: i32 = 480;
        const CFG_H: i32 = 350;
        const H: i32 = 200;
        let mut renderer =
            OverlayRenderer::new(W, CFG_H, OverlayTokens::default()).expect("renderer");
        let mut buf = vec![0u8; (W as usize) * (H as usize) * 4];
        renderer.render_to(
            buf.as_mut_ptr(),
            W * 4,
            W,
            H,
            Arc::new(crate::demo::demo_messages()),
        );
        assert_eq!((renderer.width, renderer.height), (W, H));
        let row = |y: usize| &buf[y * (W as usize) * 4..(y + 1) * (W as usize) * 4];
        for y in (H as usize - 2)..(H as usize) {
            assert!(
                row(y).chunks_exact(4).all(|p| p[3] == 0),
                "bottom padding row {y} has content"
            );
        }
        let content_near_bottom = ((H as usize - 12)..(H as usize - 2))
            .filter(|&y| row(y).chunks_exact(4).any(|p| p[3] > 0))
            .count();
        assert!(content_near_bottom > 0, "chat should be anchored at the bottom");
    }

    #[test]
    #[ignore]
    fn bench_overlay_render() {
        const WIDTH: i32 = 480;
        const HEIGHT: i32 = 1080;
        const WARMUP: usize = 30;
        const ITERS: usize = 300;

        let mut renderer =
            OverlayRenderer::new(WIDTH, HEIGHT, OverlayTokens::default()).expect("renderer");
        let mut buf = vec![0u8; (WIDTH as usize) * (HEIGHT as usize) * 4];
        let stride = WIDTH * 4;
        let mut messages = bench_messages();

        let mut times = Vec::with_capacity(ITERS);
        for i in 0..WARMUP + ITERS {
            let batch = Arc::new(messages.clone());
            let t = Instant::now();
            renderer.render_to(buf.as_mut_ptr(), stride, WIDTH, HEIGHT, Arc::clone(&batch));
            let elapsed = t.elapsed();
            if i >= WARMUP {
                times.push(elapsed);
            }
        }
        report("static frames", times);

        let mut times = Vec::with_capacity(ITERS);
        for i in 0..WARMUP + ITERS {
            let mut m = Message::default();
            m.kind = MsgKind::Text;
            m.user = format!("新观众{}", i % 97);
            m.parts.push(Fragment::text(format!(
                "每帧一条新消息 #{i}：全部可见行向上移动，用于测量最坏情况下的重排与重绘"
            )));
            messages.remove(0);
            messages.push(m);
            let batch = Arc::new(messages.clone());
            let t = Instant::now();
            renderer.render_to(buf.as_mut_ptr(), stride, WIDTH, HEIGHT, batch);
            let elapsed = t.elapsed();
            if i >= WARMUP {
                times.push(elapsed);
            }
        }
        report("new message every frame", times);
    }
}
