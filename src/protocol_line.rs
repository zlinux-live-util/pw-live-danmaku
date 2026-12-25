//! The wire format of pw-live-danmaku's local `--ws` feed (docs/ws-protocol.md, v1), plus the
//! small subset of Resonite rich-text tags used when the feed runs with `--ws-rtf`.
//!
//! This crate is an IPC consumer only: it never talks to bilibili or implements the live protocol.
//! Every frame is one message already rendered by the overlay, one tab-separated record per frame.

/// One row from the feed, after parsing the fixed fields of its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Chat {
        user: String,
        content: String,
        avatar: String,
    },
    Gift {
        user: String,
        verb: String,
        gift: String,
        count: u64,
        avatar: String,
    },
    SuperChat {
        user: String,
        duration_ms: u64,
        amount_cents: u64,
        content: String,
        avatar: String,
    },
    Membership {
        user: String,
        guard_level: u64,
        amount_cents: u64,
        avatar: String,
    },
    Entry {
        user: String,
        count: u64,
        content: String,
        avatar: String,
    },
    Like {
        user: String,
        content: String,
        avatar: String,
    },
    Follow {
        user: String,
        content: String,
        avatar: String,
    },
    Share {
        user: String,
        content: String,
        avatar: String,
    },
}

impl Line {
    #[allow(dead_code)]
    /// Parses one text frame. Unknown type ids and frames with fewer fields than their type
    /// defines are ignored, matching the protocol's client checklist; extra trailing fields are
    /// ignored so a v1 client survives fields appended in a later version.
    pub fn parse(frame: &str) -> Option<Line> {
        let f: Vec<&str> = frame.split('\t').collect();
        let kind: u32 = f.first()?.parse().ok()?;
        let need = |n: usize| -> Option<()> { (f.len() >= n).then_some(()) };
        Some(match kind {
            1 => {
                need(4)?;
                Line::Chat {
                    user: f[1].to_owned(),
                    content: f[2].to_owned(),
                    avatar: f[3].to_owned(),
                }
            }
            2 => {
                need(6)?;
                Line::Gift {
                    user: f[1].to_owned(),
                    verb: f[2].to_owned(),
                    gift: f[3].to_owned(),
                    count: parse_u64(f[4])?,
                    avatar: f[5].to_owned(),
                }
            }
            3 => {
                need(6)?;
                Line::SuperChat {
                    user: f[1].to_owned(),
                    duration_ms: parse_u64(f[2])?,
                    amount_cents: parse_u64(f[3])?,
                    content: f[4].to_owned(),
                    avatar: f[5].to_owned(),
                }
            }
            4 => {
                need(5)?;
                Line::Membership {
                    user: f[1].to_owned(),
                    guard_level: parse_u64(f[2])?,
                    amount_cents: parse_u64(f[3])?,
                    avatar: f[4].to_owned(),
                }
            }
            5 => {
                need(5)?;
                Line::Entry {
                    user: f[1].to_owned(),
                    count: parse_u64(f[2])?,
                    content: f[3].to_owned(),
                    avatar: f[4].to_owned(),
                }
            }
            6 => {
                need(4)?;
                Line::Like {
                    user: f[1].to_owned(),
                    content: f[2].to_owned(),
                    avatar: f[3].to_owned(),
                }
            }
            7 => {
                need(4)?;
                Line::Follow {
                    user: f[1].to_owned(),
                    content: f[2].to_owned(),
                    avatar: f[3].to_owned(),
                }
            }
            8 => {
                need(4)?;
                Line::Share {
                    user: f[1].to_owned(),
                    content: f[2].to_owned(),
                    avatar: f[3].to_owned(),
                }
            }
            _ => return None,
        })
    }

    /// The avatar URL, which is the last defined field of every type and may be empty.
    pub fn avatar(&self) -> &str {
        match self {
            Line::Chat { avatar, .. }
            | Line::Gift { avatar, .. }
            | Line::SuperChat { avatar, .. }
            | Line::Membership { avatar, .. }
            | Line::Entry { avatar, .. }
            | Line::Like { avatar, .. }
            | Line::Follow { avatar, .. }
            | Line::Share { avatar, .. } => avatar,
        }
    }

    /// The sender / subject, which is always the second field.
    pub fn user(&self) -> &str {
        match self {
            Line::Chat { user, .. }
            | Line::Gift { user, .. }
            | Line::SuperChat { user, .. }
            | Line::Membership { user, .. }
            | Line::Entry { user, .. }
            | Line::Like { user, .. }
            | Line::Follow { user, .. }
            | Line::Share { user, .. } => user,
        }
    }
}

#[allow(dead_code)]
fn parse_u64(s: &str) -> Option<u64> {
    s.parse().ok()
}

/// One run of text produced by parsing a feed field. `rgb` is the colour from a Resonite
/// `<color=#RRGGBB>` tag when present; `dim` comes from `<alpha=#80>`-style tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledText {
    pub text: String,
    pub rgb: Option<[u8; 3]>,
    pub dim: bool,
}

/// Parses a feed text field. With `parse_tags` false the field is returned verbatim, which is
/// what a feed started without `--ws-rtf` wants if a viewer literally typed tag-like text.
///
/// Supported tags are exactly the ones `broadcast.cpp` emits:
/// `<color=#RRGGBB>…</color>`, `<alpha=#XX>…</alpha>` and `<noparse=N>` for the N characters that
/// follow. Unknown `<...>` sequences are kept literally, so plain text such as `<script>` still
/// renders as glyphs.
pub fn parse_styled(input: &str, parse_tags: bool) -> Vec<StyledText> {
    if !parse_tags {
        return if input.is_empty() {
            Vec::new()
        } else {
            vec![StyledText {
                text: input.to_owned(),
                rgb: None,
                dim: false,
            }]
        };
    }

    let mut out: Vec<StyledText> = Vec::new();
    let mut colors: Vec<Option<[u8; 3]>> = vec![None];
    let mut alphas: Vec<u8> = vec![255];
    let mut i = 0usize;

    while i < input.len() {
        if input.as_bytes()[i] == b'<' {
            if let Some(rel) = input[i + 1..].find('>') {
                let end = i + 1 + rel;
                let tag = &input[i + 1..end];
                if let Some(n_str) = tag.strip_prefix("noparse=") {
                    if let Ok(n) = n_str.parse::<usize>() {
                        let mut j = end + 1;
                        let rgb = colors.last().copied().flatten();
                        let alpha = alphas.last().copied().unwrap_or(255);
                        for _ in 0..n {
                            if j >= input.len() {
                                break;
                            }
                            let ch = input[j..].chars().next().unwrap();
                            push_char(&mut out, ch, rgb, alpha);
                            j += ch.len_utf8();
                        }
                        i = j;
                        continue;
                    }
                } else if let Some(hex) = tag.strip_prefix("color=#") {
                    if hex.len() == 6 {
                        if let Some(rgb) = parse_hex_rgb(hex) {
                            colors.push(Some(rgb));
                            i = end + 1;
                            continue;
                        }
                    }
                } else if tag == "/color" {
                    if colors.len() > 1 {
                        colors.pop();
                    }
                    i = end + 1;
                    continue;
                } else if let Some(hex) = tag.strip_prefix("alpha=#") {
                    if hex.len() == 2 {
                        if let Ok(alpha) = u8::from_str_radix(hex, 16) {
                            alphas.push(alpha);
                            i = end + 1;
                            continue;
                        }
                    }
                } else if tag == "/alpha" {
                    if alphas.len() > 1 {
                        alphas.pop();
                    }
                    i = end + 1;
                    continue;
                }
            }
        }

        let ch = input[i..].chars().next().unwrap();
        let rgb = colors.last().copied().flatten();
        let alpha = alphas.last().copied().unwrap_or(255);
        push_char(&mut out, ch, rgb, alpha);
        i += ch.len_utf8();
    }
    out
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

fn push_char(out: &mut Vec<StyledText>, ch: char, rgb: Option<[u8; 3]>, alpha: u8) {
    // The panel's ambient rows use alpha #80; treat anything at or below that as dimmed, and
    // leave opaque text alone. Any value below #80 (if a future feed uses it) is dimmed too.
    let dim = alpha <= 0x80;
    if let Some(last) = out.last_mut() {
        if last.rgb == rgb && last.dim == dim {
            last.text.push(ch);
            return;
        }
    }
    let mut text = String::new();
    text.push(ch);
    out.push(StyledText { text, rgb, dim });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_wire_type() {
        assert_eq!(
            Line::parse("1\tLoyers\t直接下班吧\thttps://a/x.jpg\tignored-tail"),
            Some(Line::Chat {
                user: "Loyers".into(),
                content: "直接下班吧".into(),
                avatar: "https://a/x.jpg".into(),
            })
        );
        assert_eq!(
            Line::parse("2\t氧***\t投喂\t人气票\t10\thttps://a/x.jpg"),
            Some(Line::Gift {
                user: "氧***".into(),
                verb: "投喂".into(),
                gift: "人气票".into(),
                count: 10,
                avatar: "https://a/x.jpg".into(),
            })
        );
        assert_eq!(
            Line::parse("3\t五条悟\t60000\t3000\t已经没有什么可怕的了\t"),
            Some(Line::SuperChat {
                user: "五条悟".into(),
                duration_ms: 60000,
                amount_cents: 3000,
                content: "已经没有什么可怕的了".into(),
                avatar: String::new(),
            })
        );
        assert_eq!(
            Line::parse("4\txfgryujk\t3\t19800\t"),
            Some(Line::Membership {
                user: "xfgryujk".into(),
                guard_level: 3,
                amount_cents: 19800,
                avatar: String::new(),
            })
        );
        assert_eq!(
            Line::parse("5\tbili_30704624353\t9\t等 9 人进入了直播间\t"),
            Some(Line::Entry {
                user: "bili_30704624353".into(),
                count: 9,
                content: "等 9 人进入了直播间".into(),
                avatar: String::new(),
            })
        );
        assert_eq!(
            Line::parse("6\tstrangeLex\t为主播点赞了\thttps://a/x.jpg"),
            Some(Line::Like {
                user: "strangeLex".into(),
                content: "为主播点赞了".into(),
                avatar: "https://a/x.jpg".into(),
            })
        );
        assert_eq!(
            Line::parse("7\tl***\t关注了主播\t"),
            Some(Line::Follow {
                user: "l***".into(),
                content: "关注了主播".into(),
                avatar: String::new(),
            })
        );
        assert_eq!(
            Line::parse("8\tl***\t分享了直播间\t"),
            Some(Line::Share {
                user: "l***".into(),
                content: "分享了直播间".into(),
                avatar: String::new(),
            })
        );
    }

    #[test]
    fn ignores_unknown_types_and_short_frames() {
        assert_eq!(Line::parse("0\treserved\tx\ty"), None);
        assert_eq!(Line::parse("9\tfuture\tx\ty"), None);
        assert_eq!(Line::parse("1\tuser\tonly-three"), None);
        assert_eq!(Line::parse("2\tuser\tverb\tgift\tnot-a-number\tavatar"), None);
        assert_eq!(Line::parse(""), None);
        assert_eq!(Line::parse("not-a-type"), None);
    }

    #[test]
    fn rtf_tags_become_spans_and_noparse_is_literal() {
        let parts = parse_styled(
            "<color=#9AA0A6>Loyers</color>: <noparse=1><script>",
            true,
        );
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].text, "Loyers");
        assert_eq!(parts[0].rgb, Some([0x9A, 0xA0, 0xA6]));
        assert_eq!(parts[1].text, ": <script>");
        assert_eq!(parts[1].rgb, None);
    }

    #[test]
    fn rtf_alpha_dims_the_wrapped_run() {
        let parts = parse_styled("<alpha=#80><color=#0F9D58>五条悟</color></alpha>", true);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, "五条悟");
        assert_eq!(parts[0].rgb, Some([0x0F, 0x9D, 0x58]));
        assert!(parts[0].dim);
    }

    #[test]
    fn plain_mode_keeps_literal_tags() {
        let parts = parse_styled("<color=#FF0000>x</color>", false);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, "<color=#FF0000>x</color>");
        assert_eq!(parts[0].rgb, None);
    }

    #[test]
    fn noparse_protects_a_character_that_looks_like_a_tag() {
        let parts = parse_styled("<noparse=1><color=#FF0000>", true);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text, "<color=#FF0000>");
        assert_eq!(parts[0].rgb, None);
    }
}
