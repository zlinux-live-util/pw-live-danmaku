//! Optional PipeWire overlay rendered in pure Rust with cairo/pango bindings.
//!
//! The visual language follows the original C++ panel: transparent background, bottom-aligned chat,
//! left role bar, circular avatars, dimmed ambient rows, opaque membership cards, cyan pinned super
//! chats at the top. Viewer statistics are TUI-only.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use cairo::{Context, Format, ImageSurface, Operator};
use image::DynamicImage;
use pangocairo::functions as pc;

use crate::http_util::agent;
use crate::model::{FragmentKind, Message, MsgKind, UserType, https_url};
use crate::state::Shared;
use crate::wire::gift_verb_and_name;

const PAD_X: f64 = 20.0;
const PAD_RIGHT: f64 = 6.0;
const ROW_GAP: f64 = 4.0;
const BAR_WIDTH: f64 = 8.0;
const OUTLINE: f64 = 2.4;
const DIM_ALPHA: f64 = 0.5;
const FADE_MS: i64 = 600;

const NAME_NORMAL: (f64, f64, f64) = (0x9A as f64 / 255.0, 0xA0 as f64 / 255.0, 0xA6 as f64 / 255.0);
const NAME_MEMBER: (f64, f64, f64) = (0x0F as f64 / 255.0, 0x9D as f64 / 255.0, 0x58 as f64 / 255.0);
const NAME_MODERATOR: (f64, f64, f64) = (0x5E as f64 / 255.0, 0x84 as f64 / 255.0, 0xF1 as f64 / 255.0);
const NAME_OWNER: (f64, f64, f64) = (0xFF as f64 / 255.0, 0xD6 as f64 / 255.0, 0x00 as f64);
const GIFT_VERB: (f64, f64, f64) = (0xF5 as f64 / 255.0, 0xC5 as f64 / 255.0, 0x42 as f64 / 255.0);
const GIFT_NAME: (f64, f64, f64) = (0xFB as f64 / 255.0, 0x72 as f64 / 255.0, 0x99 as f64 / 255.0);
const GUARD_GREEN: (f64, f64, f64) = (0x0F as f64 / 255.0, 0x9D as f64 / 255.0, 0x58 as f64 / 255.0);
const PAID_CYAN: (f64, f64, f64) = (0x00 as f64, 0xB8 as f64 / 255.0, 0xD4 as f64 / 255.0);

#[derive(Clone)]
pub struct OverlayTokens {
    pub font: String,
    pub font_body: f64,
    pub font_user: f64,
    pub font_card_name: f64,
    pub font_card_amount: f64,
}

impl Default for OverlayTokens {
    fn default() -> Self {
        Self {
            font: "Noto Sans CJK SC,Sarasa Mono CL,DejaVu Sans,sans-serif".into(),
            font_body: 28.0,
            font_user: 28.0,
            font_card_name: 30.0,
            font_card_amount: 28.0,
        }
    }
}

struct Pinned {
    key: String,
    msg: Message,
    shown_ms: i64,
}

pub struct OverlayRenderer {
    width: i32,
    height: i32,
    tok: OverlayTokens,
    surface: ImageSurface,
    images: ImageCache,
    pinned: Vec<Pinned>,
}

impl OverlayRenderer {
    pub fn new(width: i32, height: i32, tokens: OverlayTokens) -> anyhow::Result<Self> {
        let width = width.max(1);
        let height = height.max(1);
        let data = vec![0u8; (width as usize) * (height as usize) * 4];
        let surface = ImageSurface::create_for_data(
            data,
            Format::ARgb32,
            width,
            height,
            width * 4,
        )?;
        Ok(Self {
            width,
            height,
            tok: tokens,
            surface,
            images: ImageCache::new(),
            pinned: Vec::new(),
        })
    }

    pub fn render_to(
        &mut self,
        dst: *mut u8,
        dst_stride: i32,
        w: i32,
        h: i32,
        messages: &[Message],
    ) {
        if dst.is_null() || w <= 0 || h <= 0 {
            return;
        }
        self.images.poll();
        self.request_images(messages);
        let now = now_ms();
        self.ingest_pinned(messages, now);
        self.pinned.retain(|p| {
            let dwell = if p.msg.duration_ms > 0 {
                p.msg.duration_ms
            } else {
                dwell_for(p.msg.amount_value)
            };
            now - p.shown_ms < dwell + FADE_MS
        });

        let cr = match Context::new(&self.surface) {
            Ok(c) => c,
            Err(_) => return,
        };
        let _ = cr.set_operator(Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        let _ = cr.paint();
        let _ = cr.set_operator(Operator::Over);

        self.draw_chat(&cr, messages);
        self.draw_pinned(&cr, now);
        drop(cr);

        let copy_w = w.min(self.width);
        let copy_h = h.min(self.height);
        let src_stride = self.surface.stride();
        let dst_stride = dst_stride.max(copy_w * 4);
        let _ = self.surface.with_data(|data| {
            for y in 0..copy_h {
                let src_off = (y as usize) * (src_stride as usize);
                let dst_off = (y as usize) * (dst_stride as usize);
                if src_off + (copy_w as usize) * 4 <= data.len()
                    && dst_off + (copy_w as usize) * 4 <= (dst_stride as usize) * (copy_h as usize)
                {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr().add(src_off),
                            dst.add(dst_off),
                            (copy_w as usize) * 4,
                        );
                    }
                }
            }
        });
    }

    fn request_images(&mut self, messages: &[Message]) {
        for m in messages.iter().rev().take(120) {
            if !m.avatar_url.is_empty() {
                self.images.request(&m.avatar_url);
            }
            for f in &m.parts {
                if f.kind == FragmentKind::Emote && !f.url.is_empty() {
                    self.images.request(&f.url);
                }
            }
        }
    }

    fn ingest_pinned(&mut self, messages: &[Message], now: i64) {
        for m in messages {
            if m.kind != MsgKind::Paid {
                continue;
            }
            let key = format!("{}|{}|{}", m.ts_ms, m.user, m.plain_text());
            if self.pinned.iter().any(|p| p.key == key) {
                continue;
            }
            self.pinned.insert(
                0,
                Pinned {
                    key,
                    msg: m.clone(),
                    shown_ms: now,
                },
            );
            if self.pinned.len() > 8 {
                self.pinned.truncate(8);
            }
        }
    }

    fn draw_chat(&self, cr: &Context, messages: &[Message]) {
        let w = self.width as f64;
        let h = self.height as f64;
        let text_width_base = (w - PAD_X - PAD_RIGHT).max(20.0);
        let avatar_box = (self.tok.font_body * 0.95).max(18.0);
        let line_gap = ROW_GAP;

        let mut bottom = h;
        let mut placements: Vec<(&Message, f64, f64, bool)> = Vec::new();
        for m in messages.iter().rev() {
            if m.kind == MsgKind::Paid {
                continue;
            }
            let card = m.kind.is_card();
            let (row_h, text) = if card {
                let (height, lines) = self.layout_card(cr, m, w);
                (height, lines)
            } else {
                let has_avatar = has_avatar_box(m.kind) && !m.avatar_url.is_empty();
                let tx = if has_avatar {
                    PAD_X + avatar_box + 10.0
                } else {
                    PAD_X
                };
                let avail = (w - tx - PAD_RIGHT).max(20.0);
                let markup = self.row_markup(m);
                let layout = self.make_layout(cr, &markup, self.tok.font_body, Some(avail));
                let (_tw, th) = layout.pixel_size();
                let text_h = f64::from(th).max(self.tok.font_body);
                let row_h = text_h.max(if has_avatar { avatar_box } else { 0.0 }) + line_gap;
                (row_h, Vec::new())
            };
            if row_h > bottom {
                break;
            }
            let y = bottom - row_h;
            bottom = y;
            placements.push((m, y, row_h, card));
            if text.is_empty() && row_h == 0.0 {
                break;
            }
        }
        // Draw oldest first so later rows paint over if they ever overlap.
        for (m, y, row_h, card) in placements.iter().rev() {
            if *card {
                self.draw_card(cr, m, *y, w);
            } else {
                self.draw_plain_row(cr, m, *y, *row_h, w, avatar_box, text_width_base);
            }
        }
    }

    fn draw_plain_row(
        &self,
        cr: &Context,
        m: &Message,
        y: f64,
        row_h: f64,
        w: f64,
        avatar_box: f64,
        _text_width_base: f64,
    ) {
        let ambient = m.kind.is_ambient();
        let alpha = if ambient { DIM_ALPHA } else { 1.0 };
        let has_avatar = has_avatar_box(m.kind) && !m.avatar_url.is_empty();
        let tx = if has_avatar {
            PAD_X + avatar_box + 10.0
        } else {
            PAD_X
        };
        let avail = (w - tx - PAD_RIGHT).max(20.0);
        let content_h = (row_h - ROW_GAP).max(1.0);
        if ambient {
            cr.push_group();
        }
        if has_bar(m.kind) {
            let (r, g, b) = if m.kind == MsgKind::Gift {
                GIFT_VERB
            } else {
                match m.user_type {
                    UserType::Owner => NAME_OWNER,
                    UserType::Moderator => NAME_MODERATOR,
                    UserType::Member => NAME_MEMBER,
                    UserType::Normal => (1.0, 1.0, 1.0),
                }
            };
            let bar_alpha = if m.kind == MsgKind::Gift || m.user_type != UserType::Normal {
                1.0
            } else {
                0.5
            };
            cr.set_source_rgba(r, g, b, bar_alpha);
            cr.rectangle(0.0, y, BAR_WIDTH, content_h);
            let _ = cr.fill();
        }
        if has_avatar {
            self.draw_image_clipped(cr, &m.avatar_url, PAD_X, y, avatar_box, true);
        }
        let markup = self.row_markup(m);
        let layout = self.make_layout(cr, &markup, self.tok.font_body, Some(avail));
        self.draw_outlined(cr, &layout, tx, y, alpha);
        if ambient {
            let _ = cr.pop_group_to_source();
            let _ = cr.paint_with_alpha(alpha);
        }
    }

    fn row_markup(&self, m: &Message) -> String {
        let mut out = String::new();
        let (nr, ng, nb) = if m.user_color != 0 {
            (
                ((m.user_color >> 16) & 0xFF) as f64 / 255.0,
                ((m.user_color >> 8) & 0xFF) as f64 / 255.0,
                (m.user_color & 0xFF) as f64 / 255.0,
            )
        } else {
            match m.user_type {
                UserType::Owner => NAME_OWNER,
                UserType::Moderator => NAME_MODERATOR,
                UserType::Member => NAME_MEMBER,
                UserType::Normal => NAME_NORMAL,
            }
        };
        match m.kind {
            MsgKind::Gift => {
                let (verb, name) = gift_verb_and_name(m);
                let verb = if verb.is_empty() { "送出".into() } else { verb };
                out.push_str(&format!(
                    "<span foreground=\"#{:02X}{:02X}{:02X}\">{}</span> ",
                    (nr * 255.0) as u8,
                    (ng * 255.0) as u8,
                    (nb * 255.0) as u8,
                    escape(&m.user)
                ));
                out.push_str(&format!(
                    "<span foreground=\"#{:02X}{:02X}{:02X}\" weight=\"bold\">{}</span> ",
                    (GIFT_VERB.0 * 255.0) as u8,
                    (GIFT_VERB.1 * 255.0) as u8,
                    (GIFT_VERB.2 * 255.0) as u8,
                    escape(&verb)
                ));
                out.push_str(&format!(
                    "<span foreground=\"#{:02X}{:02X}{:02X}\">{}</span>",
                    (GIFT_NAME.0 * 255.0) as u8,
                    (GIFT_NAME.1 * 255.0) as u8,
                    (GIFT_NAME.2 * 255.0) as u8,
                    escape(&name)
                ));
                if m.count > 1 {
                    out.push_str(&format!(
                        " <span foreground=\"#{:02X}{:02X}{:02X}\">×{}</span>",
                        (GIFT_VERB.0 * 255.0) as u8,
                        (GIFT_VERB.1 * 255.0) as u8,
                        (GIFT_VERB.2 * 255.0) as u8,
                        m.count
                    ));
                }
            }
            MsgKind::Like | MsgKind::Follow | MsgKind::Share | MsgKind::Entry => {
                out.push_str(&format!(
                    "<span foreground=\"#{:02X}{:02X}{:02X}\">{} {}</span>",
                    (nr * 255.0) as u8,
                    (ng * 255.0) as u8,
                    (nb * 255.0) as u8,
                    escape(&m.user),
                    escape(&m.plain_text())
                ));
            }
            MsgKind::Paid => {
                out.push_str(&format!("<b>{}</b>: {}", escape(&m.user), escape(&m.plain_text())));
            }
            _ => {
                out.push_str(&format!(
                    "<span foreground=\"#{:02X}{:02X}{:02X}\">{}:</span> ",
                    (nr * 255.0) as u8,
                    (ng * 255.0) as u8,
                    (nb * 255.0) as u8,
                    escape(&m.user)
                ));
                for f in &m.parts {
                    let color = if f.verb {
                        GIFT_VERB
                    } else if m.kind == MsgKind::Gift && f.kind == FragmentKind::Emote {
                        GIFT_NAME
                    } else {
                        (1.0, 1.0, 1.0)
                    };
                    out.push_str(&format!(
                        "<span foreground=\"#{:02X}{:02X}{:02X}\">{}</span>",
                        (color.0 * 255.0) as u8,
                        (color.1 * 255.0) as u8,
                        (color.2 * 255.0) as u8,
                        escape(&f.text)
                    ));
                }
            }
        }
        out
    }

    fn layout_card(&self, cr: &Context, m: &Message, w: f64) -> (f64, Vec<()>) {
        let mut height = 0.0;
        let avail = (w - 2.0 * PAD_X).max(20.0);
        for (text, size) in [
            (m.user.clone(), self.tok.font_card_name),
            (m.amount.clone(), self.tok.font_card_amount),
            (m.plain_text(), self.tok.font_body),
        ] {
            if text.is_empty() {
                continue;
            }
            let layout = self.make_layout(cr, &escape(&text), size, Some(avail));
            let (_tw, th) = layout.pixel_size();
            height += f64::from(th).max(size);
        }
        (height + ROW_GAP * 3.0, Vec::new())
    }

    fn draw_card(&self, cr: &Context, m: &Message, y: f64, w: f64) {
        let avail = (w - 2.0 * PAD_X).max(20.0);
        let bg = if m.kind == MsgKind::Membership {
            GUARD_GREEN
        } else {
            PAID_CYAN
        };
        let mut lines: Vec<(String, f64)> = Vec::new();
        if !m.user.is_empty() {
            lines.push((m.user.clone(), self.tok.font_card_name));
        }
        if !m.amount.is_empty() {
            lines.push((m.amount.clone(), self.tok.font_card_amount));
        }
        let body = m.plain_text();
        if !body.is_empty() {
            lines.push((body, self.tok.font_body));
        }
        let mut height = ROW_GAP * 2.0;
        let mut measured = Vec::new();
        for (text, size) in &lines {
            let layout = self.make_layout(cr, &escape(text), *size, Some(avail));
            let (_tw, th) = layout.pixel_size();
            let lh = f64::from(th).max(*size);
            height += lh;
            measured.push((layout, lh));
        }
        rounded_rect(cr, 0.0, y, w, height, 6.0);
        cr.set_source_rgba(bg.0, bg.1, bg.2, 1.0);
        let _ = cr.fill();
        let mut ly = y + ROW_GAP;
        for (layout, lh) in measured {
            let tx = if m.kind == MsgKind::Paid { PAD_X } else { PAD_X };
            self.draw_outlined(cr, &layout, tx, ly, 1.0);
            ly += lh;
        }
    }

    fn draw_pinned(&self, cr: &Context, now: i64) {
        let w = self.width as f64;
        let mut y = 0.0;
        for p in &self.pinned {
            let dwell = if p.msg.duration_ms > 0 {
                p.msg.duration_ms
            } else {
                dwell_for(p.msg.amount_value)
            };
            let held = now - p.shown_ms;
            let alpha = if held <= dwell {
                1.0
            } else {
                (1.0 - (held - dwell) as f64 / FADE_MS as f64).clamp(0.0, 1.0)
            };
            if alpha <= 0.0 {
                continue;
            }
            let avail = (w - 2.0 * PAD_X).max(20.0);
            let mut lines: Vec<(String, f64)> = Vec::new();
            if !p.msg.user.is_empty() {
                lines.push((p.msg.user.clone(), self.tok.font_card_name));
            }
            if !p.msg.amount.is_empty() {
                lines.push((p.msg.amount.clone(), self.tok.font_card_amount));
            }
            if !p.msg.plain_text().is_empty() {
                lines.push((p.msg.plain_text(), self.tok.font_body));
            }
            let mut height = ROW_GAP * 2.0;
            let mut measured = Vec::new();
            for (text, size) in lines {
                let layout = self.make_layout(cr, &escape(&text), size, Some(avail));
                let (_tw, th) = layout.pixel_size();
                let lh = f64::from(th).max(size);
                height += lh;
                measured.push((layout, lh));
            }
            if y + height > self.height as f64 {
                break;
            }
            cr.push_group();
            rounded_rect(cr, 0.0, y, w, height, 6.0);
            cr.set_source_rgba(PAID_CYAN.0, PAID_CYAN.1, PAID_CYAN.2, 1.0);
            let _ = cr.fill();
            let mut ly = y + ROW_GAP;
            for (layout, lh) in measured {
                self.draw_outlined(cr, &layout, PAD_X, ly, 1.0);
                ly += lh;
            }
            let _ = cr.pop_group_to_source();
            let _ = cr.paint_with_alpha(alpha);
            y += height + ROW_GAP;
        }
    }


    fn make_layout(
        &self,
        cr: &Context,
        markup: &str,
        size_px: f64,
        width_px: Option<f64>,
    ) -> pango::Layout {
        let layout = pc::create_layout(cr);
        let mut desc = pango::FontDescription::new();
        desc.set_family(&self.tok.font);
        desc.set_absolute_size(size_px * f64::from(pango::SCALE));
        desc.set_weight(pango::Weight::Bold);
        layout.set_font_description(Some(&desc));
        if let Some(w) = width_px {
            layout.set_width((w * f64::from(pango::SCALE)) as i32);
            layout.set_wrap(pango::WrapMode::WordChar);
        }
        layout.set_markup(markup);
        layout
    }


    fn draw_outlined(&self, cr: &Context, layout: &pango::Layout, x: f64, y: f64, alpha: f64) {
        let _ = cr.save();
        cr.move_to(x, y);
        pc::layout_path(cr, layout);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.85 * alpha);
        cr.set_line_width(OUTLINE);
        let _ = cr.stroke();
        cr.move_to(x, y);
        // Markup spans with a foreground colour override this; otherwise plain text (cards,
        // stats, super chats) is drawn in near-white. Leaving the black outline source active
        // here would make ordinary text black-on-black.
        cr.set_source_rgba(0.94, 0.95, 0.96, alpha);
        pc::show_layout(cr, layout);
        let _ = cr.restore();
    }

    fn draw_image_clipped(
        &self,
        cr: &Context,
        url: &str,
        x: f64,
        y: f64,
        size: f64,
        circle: bool,
    ) {
        let _ = cr.save();
        if circle {
            cr.arc(x + size / 2.0, y + size / 2.0, size / 2.0, 0.0, std::f64::consts::TAU);
            cr.clip();
        } else {
            rounded_rect(cr, x, y, size, size, 4.0);
            cr.clip();
        }
        if let Some(surface) = self.images.get(url) {
            let sw = surface.width().max(1) as f64;
            let sh = surface.height().max(1) as f64;
            cr.translate(x, y);
            cr.scale(size / sw, size / sh);
            let _ = cr.set_source_surface(surface, 0.0, 0.0);
            let _ = cr.paint();
        } else {
            cr.set_source_rgba(0.55, 0.58, 0.62, 1.0);
            let _ = cr.paint();
        }
        let _ = cr.restore();
    }
}


fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 3.0 * std::f64::consts::FRAC_PI_2);
    cr.close_path();
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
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
    tx: Sender<String>,
    rx: Receiver<(String, Result<DynamicImage, String>)>,
    requested: HashSet<String>,
    failed: HashSet<String>,
    surfaces: HashMap<String, ImageSurface>,
}

impl ImageCache {
    fn new() -> Self {
        let (tx, req_rx) = mpsc::channel::<String>();
        let (res_tx, rx) = mpsc::channel::<(String, Result<DynamicImage, String>)>();
        thread::spawn(move || {
            let agent = agent(Duration::from_secs(6));
            while let Ok(url) = req_rx.recv() {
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
            surfaces: HashMap::new(),
        }
    }

    fn request(&mut self, url: &str) {
        if url.is_empty()
            || self.requested.contains(url)
            || self.failed.contains(url)
        {
            return;
        }
        self.requested.insert(url.to_owned());
        let _ = self.tx.send(url.to_owned());
    }

    fn poll(&mut self) {
        while let Ok((url, res)) = self.rx.try_recv() {
            match res.ok().and_then(dynamic_to_surface) {
                Some(surface) => {
                    self.surfaces.insert(url, surface);
                }
                None => {
                    self.failed.insert(url);
                }
            }
        }
    }

    fn get(&self, url: &str) -> Option<&ImageSurface> {
        self.surfaces.get(url)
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

fn dynamic_to_surface(img: DynamicImage) -> Option<ImageSurface> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
    for (i, p) in rgba.pixels().enumerate() {
        let [r, g, b, a] = p.0;
        let a32 = u32::from(a);
        let off = i * 4;
        data[off] = ((u32::from(b) * a32 + 127) / 255) as u8;
        data[off + 1] = ((u32::from(g) * a32 + 127) / 255) as u8;
        data[off + 2] = ((u32::from(r) * a32 + 127) / 255) as u8;
        data[off + 3] = a;
    }
    ImageSurface::create_for_data(data, Format::ARgb32, w as i32, h as i32, (w * 4) as i32).ok()
}

/// FFI context passed through PipeWire's frame callback.
pub struct OverlayContext {
    pub shared: Shared,
    pub renderer: OverlayRenderer,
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
    let mut messages: Vec<Message> = {
        let Ok(state) = ctx.shared.lock() else {
            return;
        };
        state.messages.iter().rev().take(160).cloned().collect()
    };
    messages.reverse();
    ctx.renderer.render_to(dst, stride, width, height, &messages);
}

pub unsafe extern "C" fn state_callback(streaming: i32, _user: *mut std::ffi::c_void) {
    if streaming != 0 {
        // Consumer attached; nothing to reset for the stateless renderer.
    }
}
