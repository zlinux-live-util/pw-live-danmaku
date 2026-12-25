//! Turns one protocol row into styled, wrapped ratatui lines.
//!
//! The feed carries text, numbers and an avatar URL. Colours in `--ws-rtf` mode arrive as Resonite
//! tags and are interpreted here; in plain mode the same fields get the panel's default palette so
//! the TUI still reads like the overlay rather than one wall of white text.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as TextLine, Span};
use unicode_width::UnicodeWidthChar;

use crate::protocol_line::{parse_styled, Line as WireLine};

const FG_USER: Color = Color::LightCyan;
const FG_CONTENT: Color = Color::Reset;
const FG_GIFT_VERB: Color = Color::Rgb(0xF5, 0xC5, 0x42);
const FG_GIFT_NAME: Color = Color::Rgb(0xFB, 0x72, 0x99);
const FG_GUARD: Color = Color::Rgb(0x0F, 0x9D, 0x58);
const FG_PAID: Color = Color::Rgb(0xFF, 0xD6, 0x00);
const FG_AMBIENT: Color = Color::DarkGray;
const FG_SEPARATOR: Color = Color::DarkGray;

pub fn format_money(cents: u64) -> String {
    format!("CN¥{}.{:02}", cents / 100, cents % 100)
}

pub fn format_duration(ms: u64) -> String {
    if ms == 0 {
        return String::new();
    }
    if ms % 1000 == 0 {
        format!("{}s", ms / 1000)
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

pub fn guard_label(level: u64) -> &'static str {
    match level {
        1 => "总督",
        2 => "提督",
        3 => "舰长",
        _ => "船员",
    }
}

fn push_styled(
    out: &mut Vec<Span<'static>>,
    input: &str,
    parse_tags: bool,
    default_fg: Color,
    bold: bool,
    dim_default: bool,
) {
    for st in parse_styled(input, parse_tags) {
        if st.text.is_empty() {
            continue;
        }
        let fg = st
            .rgb
            .map(|[r, g, b]| Color::Rgb(r, g, b))
            .unwrap_or(default_fg);
        let mut style = Style::default().fg(fg);
        if bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if dim_default || st.dim {
            style = style.add_modifier(Modifier::DIM);
        }
        out.push(Span::styled(st.text, style));
    }
}

fn push_plain(out: &mut Vec<Span<'static>>, text: impl Into<String>, fg: Color, bold: bool, dim: bool) {
    let mut style = Style::default().fg(fg);
    if bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if dim {
        style = style.add_modifier(Modifier::DIM);
    }
    out.push(Span::styled(text.into(), style));
}

/// Builds the whole message as styled spans (without the avatar column). `rtf` enables parsing of
/// the Resonite tags the feed emits under `--ws-rtf`; pass false for `--no-rtf`.
pub fn build_spans(line: &WireLine, rtf: bool) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    match line {
        WireLine::Chat {
            user,
            content,
            ..
        } => {
            push_styled(&mut out, user, rtf, FG_USER, false, false);
            push_plain(&mut out, ": ", FG_SEPARATOR, false, false);
            push_styled(&mut out, content, rtf, FG_CONTENT, false, false);
        }
        WireLine::Gift {
            user,
            verb,
            gift,
            count,
            ..
        } => {
            push_styled(&mut out, user, rtf, FG_USER, false, false);
            let verb = if verb.trim().is_empty() { "送出" } else { verb.as_str() };
            push_plain(&mut out, " ", FG_CONTENT, false, false);
            push_styled(&mut out, verb, rtf, FG_GIFT_VERB, true, false);
            push_plain(&mut out, " ", FG_CONTENT, false, false);
            push_styled(&mut out, gift, rtf, FG_GIFT_NAME, false, false);
            if *count > 1 {
                push_plain(&mut out, format!(" ×{count}"), FG_GIFT_VERB, true, false);
            }
        }
        WireLine::SuperChat {
            user,
            duration_ms,
            amount_cents,
            content,
            ..
        } => {
            let mut badge = String::from("[SC");
            if *amount_cents > 0 {
                badge.push(' ');
                badge.push_str(&format_money(*amount_cents));
            }
            if *duration_ms > 0 {
                badge.push(' ');
                badge.push_str(&format_duration(*duration_ms));
            }
            badge.push_str("] ");
            push_plain(&mut out, badge, FG_PAID, true, false);
            push_styled(&mut out, user, rtf, FG_PAID, true, false);
            push_plain(&mut out, ": ", FG_SEPARATOR, false, false);
            push_styled(&mut out, content, rtf, FG_CONTENT, false, false);
        }
        WireLine::Membership {
            user,
            guard_level,
            amount_cents,
            ..
        } => {
            let label = guard_label(*guard_level);
            push_plain(&mut out, format!("[{label}] "), FG_GUARD, true, false);
            push_styled(&mut out, user, rtf, FG_GUARD, true, false);
            if *amount_cents > 0 {
                push_plain(
                    &mut out,
                    format!(" · {}", format_money(*amount_cents)),
                    FG_PAID,
                    false,
                    false,
                );
            }
        }
        WireLine::Entry { user, content, .. } => {
            push_styled(&mut out, user, rtf, FG_AMBIENT, false, true);
            let text = if content.is_empty() {
                "进入了直播间"
            } else {
                content.as_str()
            };
            push_plain(&mut out, " ", FG_AMBIENT, false, true);
            push_styled(&mut out, text, rtf, FG_AMBIENT, false, true);
        }
        WireLine::Like { user, content, .. } => {
            push_styled(&mut out, user, rtf, FG_AMBIENT, false, true);
            let text = if content.is_empty() {
                "为主播点赞了"
            } else {
                content.as_str()
            };
            push_plain(&mut out, " ", FG_AMBIENT, false, true);
            push_styled(&mut out, text, rtf, FG_AMBIENT, false, true);
        }
        WireLine::Follow { user, content, .. } => {
            push_styled(&mut out, user, rtf, FG_AMBIENT, false, true);
            let text = if content.is_empty() {
                "关注了主播"
            } else {
                content.as_str()
            };
            push_plain(&mut out, " ", FG_AMBIENT, false, true);
            push_styled(&mut out, text, rtf, FG_AMBIENT, false, true);
        }
        WireLine::Share { user, content, .. } => {
            push_styled(&mut out, user, rtf, FG_AMBIENT, false, true);
            let text = if content.is_empty() {
                "分享了直播间"
            } else {
                content.as_str()
            };
            push_plain(&mut out, " ", FG_AMBIENT, false, true);
            push_styled(&mut out, text, rtf, FG_AMBIENT, false, true);
        }
    }
    out
}

/// Wraps styled text to `width` terminal columns. Wide CJK characters count as two columns; the
/// wrap happens before a character that would overflow, and styles are preserved across lines.
pub fn wrap_spans(spans: &[Span<'static>], width: usize) -> Vec<TextLine<'static>> {
    let width = width.max(1);
    let mut lines: Vec<TextLine<'static>> = Vec::new();
    let mut line_spans: Vec<Span<'static>> = Vec::new();
    let mut text = String::new();
    let mut style: Option<Style> = None;
    let mut used = 0usize;

    let flush_span = |line_spans: &mut Vec<Span<'static>>, text: &mut String, style: Option<Style>| {
        if !text.is_empty() {
            line_spans.push(Span::styled(std::mem::take(text), style.unwrap_or_default()));
        }
    };
    let finish_line = |lines: &mut Vec<TextLine<'static>>,
                       line_spans: &mut Vec<Span<'static>>,
                       text: &mut String,
                       style: Option<Style>,
                       used: &mut usize| {
        flush_span(line_spans, text, style);
        lines.push(TextLine::from(std::mem::take(line_spans)));
        *used = 0;
    };

    for span in spans {
        let span_style = span.style;
        for ch in span.content.chars() {
            if ch == '\n' {
                finish_line(&mut lines, &mut line_spans, &mut text, style, &mut used);
                continue;
            }
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used > 0 && used + w > width {
                finish_line(&mut lines, &mut line_spans, &mut text, style, &mut used);
            }
            if let Some(current) = style {
                if current != span_style {
                    flush_span(&mut line_spans, &mut text, style);
                }
            }
            style = Some(span_style);
            text.push(ch);
            used += w;
        }
    }
    flush_span(&mut line_spans, &mut text, style);
    if !line_spans.is_empty() || lines.is_empty() {
        lines.push(TextLine::from(line_spans));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_and_duration_formats() {
        assert_eq!(format_money(3000), "CN¥30.00");
        assert_eq!(format_money(19800), "CN¥198.00");
        assert_eq!(format_money(5), "CN¥0.05");
        assert_eq!(format_duration(60000), "60s");
        assert_eq!(format_duration(1500), "1.5s");
        assert_eq!(format_duration(0), "");
    }

    #[test]
    fn guard_names() {
        assert_eq!(guard_label(1), "总督");
        assert_eq!(guard_label(2), "提督");
        assert_eq!(guard_label(3), "舰长");
        assert_eq!(guard_label(0), "船员");
    }

    #[test]
    fn wraps_cjk_by_display_width() {
        let spans = vec![Span::raw("你好世界")];
        let lines = wrap_spans(&spans, 4);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].to_string(), "你好");
        assert_eq!(lines[1].to_string(), "世界");
    }

    #[test]
    fn wraps_before_overflow_and_keeps_styles() {
        let spans = vec![
            Span::styled("abc", Style::default().fg(Color::Red)),
            Span::styled("def", Style::default().fg(Color::Blue)),
        ];
        let lines = wrap_spans(&spans, 4);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].to_string(), "abcd");
        assert_eq!(lines[1].to_string(), "ef");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Red));
        assert_eq!(lines[1].spans[0].style.fg, Some(Color::Blue));
    }

    #[test]
    fn gift_row_has_verb_name_and_count() {
        let line = WireLine::Gift {
            user: "氧***".into(),
            verb: "投喂".into(),
            gift: "人气票".into(),
            count: 10,
            avatar: String::new(),
        };
        let spans = build_spans(&line, false);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "氧*** 投喂 人气票 ×10");
        assert!(spans.iter().any(|s| s.style.fg == Some(FG_GIFT_VERB)));
        assert!(spans.iter().any(|s| s.style.fg == Some(FG_GIFT_NAME)));
    }

    #[test]
    fn super_chat_badge_carries_amount_and_duration() {
        let line = WireLine::SuperChat {
            user: "五条悟".into(),
            duration_ms: 60000,
            amount_cents: 3000,
            content: "加油".into(),
            avatar: String::new(),
        };
        let spans = build_spans(&line, false);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "[SC CN¥30.00 60s] 五条悟: 加油");
    }

    #[test]
    fn rtf_colour_overrides_default() {
        let line = WireLine::Chat {
            user: "<color=#112233>甲</color>".into(),
            content: "乙".into(),
            avatar: String::new(),
        };
        let spans = build_spans(&line, true);
        assert_eq!(spans[0].content, "甲");
        assert_eq!(spans[0].style.fg, Some(Color::Rgb(0x11, 0x22, 0x33)));
    }
}
