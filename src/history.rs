//! Cross-restart history, using the same JSON format as the previous C++ implementation.

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::model::{Fragment, FragmentKind, Message, MsgKind, UserType};

const MAX_FIELD_BYTES: usize = 4096;
const MAX_FILE_BYTES: u64 = 4 << 20;
const FORMAT: i64 = 1;
const FLUSH_ROWS: usize = 8;
const FLUSH_MS: i64 = 2000;

pub struct HistoryStore {
    path: String,
    room: String,
    items: VecDeque<Message>,
    capacity: usize,
    enabled: bool,
    unsaved: usize,
    last_flush_ms: i64,
}

impl HistoryStore {
    pub fn default_path() -> String {
        let base = if let Ok(state) = env::var("XDG_STATE_HOME") {
            if state.starts_with('/') {
                state
            } else {
                return String::new();
            }
        } else if let Ok(home) = env::var("HOME") {
            if home.is_empty() {
                return String::new();
            }
            format!("{home}/.local/state")
        } else {
            return String::new();
        };
        format!("{base}/pw-live-danmaku/history.json")
    }

    pub fn new(path: impl Into<String>, capacity: usize) -> Self {
        let path = path.into();
        let enabled = capacity > 0 && !path.is_empty();
        Self {
            path,
            room: String::new(),
            items: VecDeque::new(),
            capacity,
            enabled,
            unsaved: 0,
            last_flush_ms: 0,
        }
    }

    pub fn set_room(&mut self, room: &str) {
        self.room = room.to_owned();
    }

    #[allow(dead_code)]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn add(&mut self, m: &Message, now_ms: i64) -> bool {
        if !self.enabled {
            return false;
        }
        self.items.push_back(m.clone());
        while self.items.len() > self.capacity {
            self.items.pop_front();
        }
        self.unsaved += 1;
        if self.unsaved >= FLUSH_ROWS
            || self.last_flush_ms == 0
            || now_ms - self.last_flush_ms >= FLUSH_MS
        {
            self.last_flush_ms = now_ms;
            return true;
        }
        false
    }

    pub fn restore(&mut self) -> Vec<Message> {
        if !self.enabled {
            return Vec::new();
        }
        let Ok(bytes) = fs::metadata(&self.path).map(|m| m.len()) else {
            return Vec::new();
        };
        if bytes > MAX_FILE_BYTES {
            eprintln!("[history] ignoring {}: file too large", self.path);
            return Vec::new();
        }
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(_) => return Vec::new(),
        };
        let root: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[history] ignoring {}: {e}", self.path);
                return Vec::new();
            }
        };
        if root.get("format").and_then(Value::as_i64) != Some(FORMAT) {
            eprintln!(
                "[history] ignoring {}: format {} is not version {}",
                self.path,
                root.get("format").and_then(Value::as_i64).unwrap_or(0),
                FORMAT
            );
            return Vec::new();
        }
        let file_room = root.get("room").and_then(Value::as_str).unwrap_or("");
        if !self.room.is_empty() && !file_room.is_empty() && file_room != self.room {
            eprintln!(
                "[history] ignoring {}: it holds room {}, this run is {}",
                self.path, file_room, self.room
            );
            return Vec::new();
        }
        let mut past = Vec::new();
        if let Some(arr) = root.get("messages").and_then(Value::as_array) {
            for item in arr {
                if let Some(m) = read_message(item) {
                    past.push(m);
                }
            }
        }
        // Seed the window so a short run does not shrink the history on the next restart.
        for m in past.iter().rev() {
            self.items.push_front(m.clone());
        }
        while self.items.len() > self.capacity {
            self.items.pop_back();
        }
        past
    }

    pub fn save(&mut self) {
        if !self.enabled || self.unsaved == 0 {
            return;
        }
        let saved = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let stamp = format_utc(saved);
        let messages: Vec<Value> = self.items.iter().map(write_message).collect();
        let doc = json!({
            "format": FORMAT,
            "saved": stamp,
            "room": self.room,
            "messages": messages,
        });
        let mut text = serde_json::to_string(&doc).unwrap_or_else(|_| "{}".into());
        text.push('\n');
        if let Some(parent) = Path::new(&self.path).parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                eprintln!(
                    "[history] disabling history: cannot create {}: {e}",
                    parent.display()
                );
                self.enabled = false;
                return;
            }
        }
        let tmp = format!("{}.tmp", self.path);
        let write = || -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            fs::rename(&tmp, &self.path)?;
            Ok(())
        };
        match write() {
            Ok(()) => self.unsaved = 0,
            Err(e) => {
                eprintln!("[history] disabling history: cannot write {}: {e}", self.path);
                self.enabled = false;
            }
        }
    }
}

fn format_utc(secs: u64) -> String {
    // A minimal UTC formatter (civil date from days since epoch), avoiding a chrono dependency.
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mo <= 2 { y + 1 } else { y };
    format!("{year:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_FIELD_BYTES {
        return s.to_owned();
    }
    let mut end = MAX_FIELD_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn write_message(m: &Message) -> Value {
    let parts: Vec<Value> = m
        .parts
        .iter()
        .map(|f| {
            json!({
                "emote": if f.kind == FragmentKind::Emote { 1 } else { 0 },
                "text": clip(&f.text),
                "url": f.url,
                "px": f.px,
                "verb": f.verb,
            })
        })
        .collect();
    json!({
        "kind": m.kind.name(),
        "type": m.user_type.name(),
        "user": clip(&m.user),
        "color": m.user_color,
        "avatar": m.avatar_url,
        "ts": m.ts_ms,
        "amount": m.amount,
        "amountValue": m.amount_value,
        "durationMs": m.duration_ms,
        "guardLevel": m.guard_level,
        "count": m.count,
        "mergeKey": m.merge_key,
        "parts": parts,
    })
}

fn read_message(v: &Value) -> Option<Message> {
    let mut m = Message::default();
    m.kind = MsgKind::from_name(v.get("kind").and_then(Value::as_str).unwrap_or("text"));
    m.user_type = UserType::from_name(v.get("type").and_then(Value::as_str).unwrap_or("normal"));
    m.user = v.get("user").and_then(Value::as_str).unwrap_or("").to_owned();
    m.user_color = v.get("color").and_then(Value::as_u64).unwrap_or(0) as u32;
    m.avatar_url = v.get("avatar").and_then(Value::as_str).unwrap_or("").to_owned();
    m.ts_ms = v.get("ts").and_then(Value::as_i64).unwrap_or(0);
    m.amount = v.get("amount").and_then(Value::as_str).unwrap_or("").to_owned();
    m.amount_value = v.get("amountValue").and_then(Value::as_i64).unwrap_or(0);
    m.duration_ms = v.get("durationMs").and_then(Value::as_i64).unwrap_or(0);
    m.guard_level = v.get("guardLevel").and_then(Value::as_i64).unwrap_or(0) as i32;
    m.count = v.get("count").and_then(Value::as_i64).unwrap_or(0);
    m.merge_key = v.get("mergeKey").and_then(Value::as_str).unwrap_or("").to_owned();
    if let Some(parts) = v.get("parts").and_then(Value::as_array) {
        for p in parts {
            m.parts.push(Fragment {
                kind: if p.get("emote").and_then(Value::as_i64).unwrap_or(0) != 0 {
                    FragmentKind::Emote
                } else {
                    FragmentKind::Text
                },
                text: p.get("text").and_then(Value::as_str).unwrap_or("").to_owned(),
                url: p.get("url").and_then(Value::as_str).unwrap_or("").to_owned(),
                px: p.get("px").and_then(Value::as_i64).unwrap_or(0) as i32,
                verb: p.get("verb").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(946684800), "2000-01-01T00:00:00Z");
    }

    #[test]
    fn message_roundtrip() {
        let mut m = Message::default();
        m.kind = MsgKind::Gift;
        m.user = "甲".into();
        m.avatar_url = "https://x/y.jpg".into();
        m.parts.push(Fragment::verb("投喂 "));
        m.parts.push(Fragment::emote("辣条", "https://x/g.png", 0));
        m.count = 5;
        let v = write_message(&m);
        let back = read_message(&v).unwrap();
        assert_eq!(back.kind, MsgKind::Gift);
        assert_eq!(back.user, "甲");
        assert_eq!(back.avatar_url, "https://x/y.jpg");
        assert_eq!(back.count, 5);
        assert_eq!(back.parts.len(), 2);
        assert!(back.parts[0].verb);
        assert_eq!(back.parts[1].kind, FragmentKind::Emote);
    }
}
