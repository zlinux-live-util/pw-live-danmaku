//! The in-process terminal view: the primary interface of the unified program.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as TextLine, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui_image::Image;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;
use unicode_width::UnicodeWidthStr;

use crate::images_tui::ImageWorker;
use crate::model::Message;
use crate::protocol_line::Line;
use crate::render_tui as render;
use crate::state::{RoomStats, Shared};

const AVATAR_COLS: u16 = 2;
const AVATAR_GAP: u16 = 1;
const HEADER_BG: Color = Color::Rgb(0x1E, 0x22, 0x2A);
const STATUS_BG: Color = Color::Rgb(0x16, 0x19, 0x1F);

pub struct TuiOptions {
    pub images: bool,
    pub max_messages: usize,
    pub title: String,
}

enum AvatarState {
    Loading,
    Ready(Protocol),
    Failed,
}

struct App {
    shared: Shared,
    rx: Receiver<Message>,
    stop: Arc<AtomicBool>,
    title: String,
    connected: bool,
    status: String,
    stats: RoomStats,
    messages: VecDeque<Line>,
    message_ids: VecDeque<u64>,
    next_message_id: u64,
    wrapped: VecDeque<(u64, Vec<TextLine<'static>>)>,
    wrapped_width: usize,
    max_messages: usize,
    images_enabled: bool,
    protocol_label: String,
    worker: Option<ImageWorker>,
    avatars: HashMap<String, AvatarState>,
    follow_bottom: bool,
    view_top: usize,
    last_total_lines: usize,
    last_viewport: usize,
    should_quit: bool,
}

impl App {
    fn new(opts: &TuiOptions, shared: Shared, rx: Receiver<Message>, stop: Arc<AtomicBool>) -> Self {
        Self {
            shared,
            rx,
            stop,
            title: opts.title.clone(),
            connected: false,
            status: "starting…".into(),
            stats: RoomStats::default(),
            messages: VecDeque::new(),
            message_ids: VecDeque::new(),
            next_message_id: 0,
            wrapped: VecDeque::new(),
            wrapped_width: 0,
            max_messages: opts.max_messages.max(1),
            images_enabled: false,
            protocol_label: "off".into(),
            worker: None,
            avatars: HashMap::new(),
            follow_bottom: true,
            view_top: 0,
            last_total_lines: 0,
            last_viewport: 0,
            should_quit: false,
        }
    }

    fn attach_images(&mut self, picker: Picker) {
        self.protocol_label = format!("{:?}", picker.protocol_type()).to_lowercase();
        self.worker = Some(ImageWorker::spawn(picker));
        self.images_enabled = true;
        self.request_missing_avatars();
    }

    fn poll_events(&mut self) {
        let mut evicted_avatars = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            let line = crate::wire::to_line(&msg);
            let avatar = line.avatar().to_owned();
            let id = self.next_message_id;
            self.next_message_id = self.next_message_id.wrapping_add(1);
            self.messages.push_back(line);
            self.message_ids.push_back(id);
            while self.messages.len() > self.max_messages {
                if let Some(old) = self.messages.pop_front() {
                    evicted_avatars.push(old.avatar().to_owned());
                }
                self.message_ids.pop_front();
            }
            self.request_avatar(&avatar);
        }
        // Evict avatar state for rows that scrolled out of the window, unless another visible
        // row still references the same URL.
        for old in evicted_avatars.drain(..) {
            if !old.is_empty() && !self.messages.iter().any(|line| line.avatar() == old.as_str()) {
                self.avatars.remove(&old);
                if let Some(worker) = self.worker.as_mut() {
                    worker.forget(&old);
                }
            }
        }
        if let Ok(state) = self.shared.lock() {
            self.connected = state.connected;
            self.status = state.status.clone();
            self.stats = state.stats.clone();
        }
        if self.stop.load(Ordering::Relaxed) {
            self.should_quit = true;
        }
    }

    fn request_avatar(&mut self, url: &str) {
        if url.is_empty() || !self.images_enabled || self.avatars.contains_key(url) {
            return;
        }
        let accepted = self
            .worker
            .as_mut()
            .is_some_and(|worker| worker.request(url));
        if accepted {
            self.avatars.insert(url.to_owned(), AvatarState::Loading);
        }
    }

    fn request_missing_avatars(&mut self) {
        if !self.images_enabled {
            return;
        }
        let urls: Vec<String> = self
            .messages
            .iter()
            .map(|line| line.avatar().to_owned())
            .filter(|u| !u.is_empty() && !self.avatars.contains_key(u))
            .collect();
        for url in urls {
            self.request_avatar(&url);
        }
    }

    fn drain_images(&mut self) {
        let mut ready = Vec::new();
        if let Some(worker) = self.worker.as_ref() {
            while let Some(result) = worker.try_recv() {
                ready.push(result);
            }
        }
        let got_any = !ready.is_empty();
        for (url, result) in ready {
            if !self.avatars.contains_key(&url) {
                // The row scrolled away or was cleared while the fetch was in flight.
                continue;
            }
            let state = match result {
                Ok(protocol) => AvatarState::Ready(protocol),
                Err(_) => AvatarState::Failed,
            };
            self.avatars.insert(url, state);
        }
        if got_any {
            // A queue slot just freed up; retry rows that were skipped while the queue was full.
            self.request_missing_avatars();
        }
    }

    fn max_top(&self) -> usize {
        self.last_total_lines.saturating_sub(self.last_viewport)
    }

    fn page(&self) -> usize {
        self.last_viewport.saturating_sub(1).max(1)
    }

    fn scroll_up(&mut self, lines: usize) {
        if self.max_top() == 0 {
            return;
        }
        if self.follow_bottom {
            self.follow_bottom = false;
            self.view_top = self.max_top();
        }
        self.view_top = self.view_top.saturating_sub(lines);
    }

    fn scroll_down(&mut self, lines: usize) {
        if self.follow_bottom {
            return;
        }
        self.view_top = self.view_top.saturating_add(lines);
        if self.view_top >= self.max_top() {
            self.follow_bottom = true;
            self.view_top = self.max_top();
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c'))
        {
            self.should_quit = true;
            return;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.scroll_up(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(self.page()),
            KeyCode::PageDown => self.scroll_down(self.page()),
            KeyCode::Home | KeyCode::Char('g') => {
                self.follow_bottom = false;
                self.view_top = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.follow_bottom = true;
            }
            KeyCode::Char('c') => {
                self.messages.clear();
                self.message_ids.clear();
                self.wrapped.clear();
                self.avatars.clear();
                if let Some(worker) = self.worker.as_mut() {
                    worker.forget_all();
                }
                self.follow_bottom = true;
                self.view_top = 0;
            }
            KeyCode::Char('i') => {
                if self.worker.is_some() {
                    self.images_enabled = !self.images_enabled;
                    if self.images_enabled {
                        self.request_missing_avatars();
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn run(
    opts: TuiOptions,
    shared: Shared,
    rx: Receiver<Message>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    ratatui::run(|terminal| -> anyhow::Result<()> {
        let mut app = App::new(&opts, shared, rx, stop);
        if opts.images {
            // Must run before the first crossterm event read: it writes capability queries and
            // reads the terminal's replies from stdin. Fall back to halfblocks if the terminal
            // does not answer or the query fails.
            let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
            app.attach_images(picker);
        }
        loop {
            app.poll_events();
            app.drain_images();
            if app.should_quit {
                break;
            }
            terminal.draw(|frame| draw(frame, &mut app))?;
            if event::poll(Duration::from_millis(50))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => app.on_key(key),
                    _ => {}
                }
            }
        }
        Ok(())
    })
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let header = Rect::new(area.x, area.y, area.width, 1);
    let footer = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
    let main_h = area.height.saturating_sub(2);
    let main = Rect::new(area.x, area.y + 1, area.width, main_h);

    draw_header(frame, app, header);
    draw_footer(frame, app, footer);
    if main.height == 0 {
        return;
    }
    if app.messages.is_empty() {
        draw_empty(frame, app, main);
    } else {
        draw_messages(frame, app, main);
    }
}

fn format_stats(stats: &RoomStats) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(n) = stats.online {
        parts.push(format!("人气 {n}"));
    }
    if let Some(n) = stats.audience {
        parts.push(format!("房间观众 {n}"));
    }
    if let Some(n) = stats.watched {
        parts.push(format!("看过 {n}"));
    }
    if let Some(r) = &stats.rank1 {
        if r.score > 0 {
            parts.push(format!("榜一 {} ({})", r.name, r.score));
        } else {
            parts.push(format!("榜一 {}", r.name));
        }
    }
    parts.join(" · ")
}

fn draw_header(frame: &mut ratatui::Frame, app: &App, area: Rect) {
    frame.render_widget(
        Paragraph::new("").style(Style::default().bg(HEADER_BG).fg(Color::White)),
        area,
    );
    let dot = if app.connected { "●" } else { "○" };
    let dot_fg = if app.connected {
        Color::LightGreen
    } else {
        Color::LightRed
    };
    let mut left_spans = vec![
        Span::styled(
            " pw-live-danmaku ",
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{dot} "),
            Style::default().fg(dot_fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if app.connected { "connected" } else { "disconnected" },
            Style::default().fg(dot_fg),
        ),
        Span::styled(
            format!("  {}", app.title),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(
            format!("  ·  {} msgs", app.messages.len()),
            Style::default().fg(Color::Gray),
        ),
        Span::styled(
            format!("  ·  images: {}", app.protocol_label),
            Style::default().fg(Color::DarkGray),
        ),
    ];
    if !app.connected && !app.status.is_empty() {
        left_spans.push(Span::styled(
            format!("  ·  {}", app.status),
            Style::default().fg(Color::LightRed),
        ));
    }
    if !app.follow_bottom {
        left_spans.push(Span::styled(
            "  ·  PAUSED",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let right_text = format_stats(&app.stats);
    let right_w = UnicodeWidthStr::width(right_text.as_str()).min(area.width as usize) as u16;
    let gap = if right_w > 0 && right_w < area.width { 1 } else { 0 };
    let left_w = area.width.saturating_sub(right_w + gap);
    if left_w > 0 {
        frame.render_widget(
            Paragraph::new(TextLine::from(left_spans))
                .style(Style::default().bg(HEADER_BG).fg(Color::White)),
            Rect::new(area.x, area.y, left_w, 1),
        );
    }
    if right_w > 0 {
        frame.render_widget(
            Paragraph::new(TextLine::from(Span::styled(
                right_text,
                Style::default()
                    .fg(Color::LightYellow)
                    .add_modifier(Modifier::BOLD),
            )))
            .style(Style::default().bg(HEADER_BG))
            .alignment(Alignment::Right),
            Rect::new(area.x + left_w + gap, area.y, right_w, 1),
        );
    }
}

fn draw_footer(frame: &mut ratatui::Frame, app: &App, area: Rect) {
    let mut spans = vec![Span::styled(
        " q/Esc quit  ↑↓/jk scroll  PgUp/PgDn page  Home/End  c clear  i images ",
        Style::default().fg(Color::DarkGray),
    )];
    let scroll = if app.follow_bottom {
        " follow ".to_owned()
    } else {
        format!(
            " line {}/{} ",
            app.view_top + app.last_viewport.min(app.last_total_lines),
            app.last_total_lines
        )
    };
    spans.push(Span::styled(
        scroll,
        Style::default()
            .fg(if app.follow_bottom {
                Color::DarkGray
            } else {
                Color::Yellow
            })
            .add_modifier(Modifier::BOLD),
    ));
    frame.render_widget(
        Paragraph::new(TextLine::from(spans)).style(Style::default().bg(STATUS_BG)),
        area,
    );
}

fn draw_empty(frame: &mut ratatui::Frame, app: &App, area: Rect) {
    let text = format!(
        "Waiting for danmaku…\n\nSource: {}\nStatus: {}",
        app.title, app.status
    );
    frame.render_widget(
        Paragraph::new(text)
            .style(Style::default().fg(Color::DarkGray))
            .wrap(Wrap { trim: true })
            .alignment(Alignment::Center),
        area,
    );
}

fn draw_messages(frame: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let avatar_cols = if area.width >= 24 { AVATAR_COLS } else { 0 };
    let gap = if avatar_cols > 0 { AVATAR_GAP } else { 0 };
    let text_width = area.width.saturating_sub(avatar_cols + gap).max(1) as usize;

    // Wrapped rows are cached across frames; only messages that entered/left the window or a
    // terminal resize cause a re-wrap.
    if app.wrapped_width != text_width {
        app.wrapped.clear();
        app.wrapped_width = text_width;
    }
    loop {
        match (
            app.wrapped.front().map(|(id, _)| *id),
            app.message_ids.front().copied(),
        ) {
            (Some(cached), Some(current)) if cached == current => break,
            (Some(_), _) => {
                app.wrapped.pop_front();
            }
            (None, _) => break,
        }
    }
    while app.wrapped.len() > app.messages.len() {
        app.wrapped.pop_back();
    }
    let missing_start = app.wrapped.len();
    for i in missing_start..app.messages.len() {
        let id = app.message_ids[i];
        let spans = render::build_spans(&app.messages[i], false);
        let lines = render::wrap_spans(&spans, text_width);
        app.wrapped.push_back((id, lines));
    }

    let total: usize = app.wrapped.iter().map(|(_, lines)| lines.len()).sum();
    let viewport = area.height as usize;
    let max_top = total.saturating_sub(viewport);
    if app.follow_bottom {
        app.view_top = max_top;
    } else if app.view_top > max_top {
        app.view_top = max_top;
    }
    app.last_total_lines = total;
    app.last_viewport = viewport;

    let start = app.view_top;
    let end = (start + viewport).min(total);
    if start >= end {
        return;
    }
    // When the log is shorter than the viewport, keep it against the bottom edge like a chat does.
    let visible = end - start;
    let y0 = area.y + (viewport - visible) as u16;
    let text_x = area.x + avatar_cols + gap;

    let mut cursor = 0usize;
    for (idx, (_, lines)) in app.wrapped.iter().enumerate() {
        let height = lines.len();
        let block_start = cursor;
        let block_end = cursor + height;
        cursor = block_end;
        if block_end <= start {
            continue;
        }
        if block_start >= end {
            break;
        }
        let first = block_start.max(start);
        let last = block_end.min(end);
        let line = &app.messages[idx];
        for abs in first..last {
            let line_idx = abs - block_start;
            let y = y0 + (abs - start) as u16;
            if line_idx == 0 && avatar_cols > 0 {
                let rect = Rect::new(area.x, y, avatar_cols, 1);
                draw_avatar(frame, app, line, rect);
            }
            frame.render_widget(
                Paragraph::new(lines[line_idx].clone()),
                Rect::new(text_x, y, text_width as u16, 1),
            );
        }
    }
}

fn draw_avatar(frame: &mut ratatui::Frame, app: &App, line: &Line, area: Rect) {
    let url = line.avatar();
    if url.is_empty() {
        return;
    }
    if app.images_enabled {
        if let Some(AvatarState::Ready(protocol)) = app.avatars.get(url) {
            frame.render_widget(Image::new(protocol).allow_clipping(true), area);
            return;
        }
    }

    // Fallback while loading, on a decode/network failure, or with --no-images / images toggled
    // off: a coloured cell carrying the first character of the name.
    let initial = line
        .user()
        .chars()
        .find(|c| !c.is_whitespace())
        .map(|c| c.to_string())
        .unwrap_or_else(|| "?".into());
    let (bg, fg) = avatar_colors(line.user());
    let style = Style::default()
        .bg(bg)
        .fg(fg)
        .add_modifier(Modifier::BOLD);
    let initial_width = UnicodeWidthStr::width(initial.as_str());
    let pad_left = usize::from(area.width).saturating_sub(initial_width) / 2;
    let mut text = " ".repeat(pad_left);
    text.push_str(&initial);
    let used = pad_left + initial_width;
    let pad_right = usize::from(area.width).saturating_sub(used);
    let mut spans = vec![Span::styled(text, style)];
    if pad_right > 0 {
        spans.push(Span::styled(
            " ".repeat(pad_right),
            Style::default().bg(bg),
        ));
    }
    frame.render_widget(Paragraph::new(TextLine::from(spans)), area);
}

fn avatar_colors(name: &str) -> (Color, Color) {
    const PALETTE: [(Color, Color); 6] = [
        (Color::Rgb(0x3B, 0x5B, 0x8C), Color::White),
        (Color::Rgb(0x5B, 0x3F, 0x8C), Color::White),
        (Color::Rgb(0x2F, 0x6B, 0x5A), Color::White),
        (Color::Rgb(0x7A, 0x4B, 0x2E), Color::White),
        (Color::Rgb(0x7A, 0x3B, 0x55), Color::White),
        (Color::Rgb(0x4A, 0x5A, 0x2E), Color::White),
    ];
    let mut hash: u64 = 1469598103934665603;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(1099511628211);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn avatar_colours_are_stable() {
        assert_eq!(avatar_colors("alice"), avatar_colors("alice"));
        assert_eq!(avatar_colors(""), avatar_colors(""));
    }

    #[test]
    fn backstage_scroll_bounds() {
        let (_tx, rx) = mpsc::channel();
        let opts = TuiOptions {
            images: false,
            max_messages: 10,
            title: "test".into(),
        };
        let shared = Arc::new(std::sync::Mutex::new(crate::state::SharedState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut app = App::new(&opts, shared, rx, stop);
        app.last_total_lines = 100;
        app.last_viewport = 20;
        app.scroll_up(5);
        assert!(!app.follow_bottom);
        assert_eq!(app.view_top, 75);
        app.scroll_down(5);
        assert_eq!(app.view_top, 80);
        assert!(app.follow_bottom);
    }
}
