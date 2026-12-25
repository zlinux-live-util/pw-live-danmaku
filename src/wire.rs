//! The v1 tab-separated row format shared by the `--ws` outbound feed and the in-process TUI.
//! The RTF field rules mirror docs/ws-protocol.md and the former C++ broadcastLine().

use crate::model::{Message, MsgKind, UserType};
use crate::protocol_line::Line;

const NAME_NORMAL: u32 = 0x9AA0A6;
const NAME_MEMBER: u32 = 0x0F9D58;
const NAME_MODERATOR: u32 = 0x5E84F1;
const NAME_OWNER: u32 = 0xFFD600;
const VERB_GIFT: u32 = 0xF5C542;
const NAME_GIFT: u32 = 0xFB7299;
const RTF_DIM: &str = "<alpha=#80>";

fn wire_field(s: &str) -> String {
    let mut bytes = Vec::with_capacity(s.len());
    for &b in s.as_bytes() {
        bytes.push(if b < 0x20 || b == 0x7F { b' ' } else { b });
    }
    String::from_utf8(bytes).unwrap_or_default()
}

fn append_literal(out: &mut String, s: &str) {
    for ch in s.chars() {
        if ch == '<' {
            out.push_str("<noparse=1>");
        }
        out.push(ch);
    }
}

fn styled_field(s: &str, rgb: u32) -> String {
    let clean = wire_field(s);
    if clean.is_empty() {
        return String::new();
    }
    let mut out = format!("<color=#{:06X}>", rgb & 0xFFFFFF);
    append_literal(&mut out, &clean);
    out.push_str("</color>");
    out
}

fn literal_field(s: &str) -> String {
    let mut out = String::new();
    append_literal(&mut out, &wire_field(s));
    out
}

fn dim_field(text: String) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("{RTF_DIM}{text}</alpha>")
    }
}

fn name_color(m: &Message) -> u32 {
    if m.user_color != 0 {
        return m.user_color;
    }
    match m.user_type {
        UserType::Owner => NAME_OWNER,
        UserType::Moderator => NAME_MODERATOR,
        UserType::Member => NAME_MEMBER,
        UserType::Normal => NAME_NORMAL,
    }
}

fn user_field(m: &Message, rtf: bool, dim: bool) -> String {
    if !rtf {
        return wire_field(&m.user);
    }
    let out = styled_field(&m.user, name_color(m));
    if dim {
        dim_field(out)
    } else {
        out
    }
}

fn content_field(s: &str, rtf: bool, dim: bool) -> String {
    if !rtf {
        return wire_field(s);
    }
    let out = literal_field(s);
    if dim {
        dim_field(out)
    } else {
        out
    }
}

fn trim_ws(mut s: String) -> String {
    let start = s.find(|c: char| !c.is_whitespace()).unwrap_or(s.len());
    let end = s
        .rfind(|c: char| !c.is_whitespace())
        .map(|i| i + s[i..].chars().next().unwrap().len_utf8())
        .unwrap_or(start);
    s.drain(end..);
    s.drain(..start);
    s
}

fn gift_text(m: &Message) -> (String, String) {
    let base = m.with_count(0);
    let mut verb = String::new();
    let mut name = String::new();
    for f in &base.parts {
        if f.verb {
            verb.push_str(&f.text);
        } else {
            name.push_str(&f.text);
        }
    }
    (trim_ws(verb), trim_ws(name))
}

fn amount_cents(m: &Message) -> i64 {
    if m.amount_value > 0 {
        m.amount_value.saturating_mul(100)
    } else {
        0
    }
}

fn wire_type(kind: MsgKind) -> u32 {
    match kind {
        MsgKind::Text => 1,
        MsgKind::Gift => 2,
        MsgKind::Paid => 3,
        MsgKind::Membership => 4,
        MsgKind::Entry => 5,
        MsgKind::Like => 6,
        MsgKind::Follow => 7,
        MsgKind::Share => 8,
    }
}

/// Builds the tab-separated wire row. `rtf` wraps the text fields in Resonite tags exactly as
/// `--ws-rtf` did; the numeric fields and avatar stay raw.
pub fn wire_string(m: &Message, rtf: bool) -> String {
    let mut fields: Vec<String> = vec![wire_type(m.kind).to_string()];
    match m.kind {
        MsgKind::Gift => {
            let (verb, name) = gift_text(m);
            fields.push(user_field(m, rtf, false));
            fields.push(if rtf {
                styled_field(&verb, VERB_GIFT)
            } else {
                wire_field(&verb)
            });
            fields.push(if rtf {
                styled_field(&name, NAME_GIFT)
            } else {
                wire_field(&name)
            });
            fields.push(if m.count > 0 { m.count } else { 1 }.to_string());
        }
        MsgKind::Paid => {
            fields.push(user_field(m, rtf, false));
            fields.push(if m.duration_ms > 0 { m.duration_ms } else { 0 }.to_string());
            fields.push(amount_cents(m).to_string());
            fields.push(content_field(&m.plain_text(), rtf, false));
        }
        MsgKind::Membership => {
            fields.push(user_field(m, rtf, false));
            fields.push(if m.guard_level > 0 { m.guard_level } else { 0 }.to_string());
            fields.push(amount_cents(m).to_string());
        }
        MsgKind::Entry => {
            fields.push(user_field(m, rtf, true));
            fields.push(if m.count > 0 { m.count } else { 1 }.to_string());
            fields.push(content_field(&m.plain_text(), rtf, true));
        }
        MsgKind::Like | MsgKind::Follow | MsgKind::Share => {
            fields.push(user_field(m, rtf, true));
            fields.push(content_field(&m.plain_text(), rtf, true));
        }
        MsgKind::Text => {
            fields.push(user_field(m, rtf, false));
            fields.push(content_field(&m.plain_text(), rtf, false));
        }
    }
    fields.push(wire_field(&m.avatar_url));
    fields.join("\t")
}

/// Plain-fields view for the in-process TUI renderer.
pub fn to_line(m: &Message) -> Line {
    let user = m.user.clone();
    let avatar = m.avatar_url.clone();
    let content = m.plain_text();
    match m.kind {
        MsgKind::Text => Line::Chat {
            user,
            content,
            avatar,
        },
        MsgKind::Gift => {
            let (verb, gift) = gift_text(m);
            Line::Gift {
                user,
                verb,
                gift,
                count: if m.count > 0 { m.count as u64 } else { 1 },
                avatar,
            }
        }
        MsgKind::Paid => Line::SuperChat {
            user,
            duration_ms: m.duration_ms.max(0) as u64,
            amount_cents: amount_cents(m).max(0) as u64,
            content,
            avatar,
        },
        MsgKind::Membership => Line::Membership {
            user,
            guard_level: m.guard_level.max(0) as u64,
            amount_cents: amount_cents(m).max(0) as u64,
            avatar,
        },
        MsgKind::Entry => Line::Entry {
            user,
            count: if m.count > 0 { m.count as u64 } else { 1 },
            content,
            avatar,
        },
        MsgKind::Like => Line::Like {
            user,
            content,
            avatar,
        },
        MsgKind::Follow => Line::Follow {
            user,
            content,
            avatar,
        },
        MsgKind::Share => Line::Share {
            user,
            content,
            avatar,
        },
    }
}

/// Whether a message has the service fields a card needs, used by the overlay.
pub fn gift_verb_and_name(m: &Message) -> (String, String) {
    let (verb, name) = gift_text(m);
    (verb, name)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Fragment;

    fn text_msg(user: &str, content: &str) -> Message {
        let mut m = Message::default();
        m.user = user.into();
        m.parts.push(Fragment::text(content));
        m
    }

    #[test]
    fn plain_chat_replaces_controls_and_keeps_empty_avatar_field() {
        let m = text_msg("a\tb\nc", "hi\x01<p>");
        assert_eq!(wire_string(&m, false), "1\ta b c\thi <p>\t");
    }

    #[test]
    fn rtf_chat_escapes_less_than_in_user_and_content() {
        let m = text_msg("甲<乙", "x<y");
        assert_eq!(
            wire_string(&m, true),
            "1\t<color=#9AA0A6>甲<noparse=1><乙</color>\tx<noparse=1><y\t"
        );
    }

    #[test]
    fn gift_row_splits_verb_name_and_count() {
        let mut m = Message::default();
        m.kind = MsgKind::Gift;
        m.user = "氧".into();
        m.avatar_url = "https://x/a.jpg".into();
        m.parts.push(Fragment::verb("投喂 "));
        m.parts.push(Fragment::emote("人气票", "https://x/g.png", 0));
        let m = m.with_count(3);
        assert_eq!(
            wire_string(&m, false),
            "2\t氧\t投喂\t人气票\t3\thttps://x/a.jpg"
        );
        assert_eq!(
            wire_string(&m, true),
            "2\t<color=#9AA0A6>氧</color>\t<color=#F5C542>投喂</color>\t<color=#FB7299>人气票</color>\t3\thttps://x/a.jpg"
        );
    }

    #[test]
    fn paid_row_uses_cents_and_duration() {
        let mut m = Message::default();
        m.kind = MsgKind::Paid;
        m.user = "五条悟".into();
        m.amount_value = 30;
        m.duration_ms = 60_000;
        m.parts.push(Fragment::text("hi"));
        assert_eq!(wire_string(&m, false), "3\t五条悟\t60000\t3000\thi\t");
        m.amount_value = i64::MAX;
        assert_eq!(amount_cents(&m), i64::MAX);
    }

    #[test]
    fn ambient_rtf_row_is_dimmed() {
        let mut m = Message::default();
        m.kind = MsgKind::Entry;
        m.user = "l***".into();
        m.parts.push(Fragment::text("进入了直播间"));
        assert_eq!(
            wire_string(&m, true),
            "5\t<alpha=#80><color=#9AA0A6>l***</color></alpha>\t1\t<alpha=#80>进入了直播间</alpha>\t"
        );
    }

    #[test]
    fn to_line_projects_gift_and_paid_fields() {
        let mut gift = Message::default();
        gift.kind = MsgKind::Gift;
        gift.user = "u".into();
        gift.parts.push(Fragment::verb("投喂 "));
        gift.parts.push(Fragment::text("人气票"));
        gift = gift.with_count(4);
        match to_line(&gift) {
            Line::Gift {
                user,
                verb,
                gift,
                count,
                ..
            } => {
                assert_eq!(user, "u");
                assert_eq!(verb, "投喂");
                assert_eq!(gift, "人气票");
                assert_eq!(count, 4);
            }
            _ => panic!("expected gift line"),
        }

        let mut paid = Message::default();
        paid.kind = MsgKind::Paid;
        paid.user = "p".into();
        paid.amount_value = 5;
        paid.duration_ms = 1500;
        match to_line(&paid) {
            Line::SuperChat {
                amount_cents,
                duration_ms,
                ..
            } => {
                assert_eq!(amount_cents, 500);
                assert_eq!(duration_ms, 1500);
            }
            _ => panic!("expected super chat line"),
        }
    }
}
