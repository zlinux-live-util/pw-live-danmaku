//! Cross-restart history, using the same JSON format as the previous C++ implementation.

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::model::{Fragment, FragmentKind, Message, MsgKind, UserType};

const MAX_FIELD_BYTES: usize = 4096;
const MAX_FILE_BYTES: u64 = 4 << 20;
const MAX_PARTS: usize = 64;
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
        if let Ok(state) = env::var("XDG_STATE_HOME") {
            let base = state.trim_end_matches('/');
            if state.starts_with('/') && !base.is_empty() {
                return format!("{base}/pw-live-danmaku/history.json");
            }
        }
        if let Ok(home) = env::var("HOME") {
            if !home.is_empty() {
                let base = home.trim_end_matches('/');
                return format!("{base}/.local/state/pw-live-danmaku/history.json");
            }
        }
        String::new()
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
        // Clip here so the saved file and the restore comparison always use the same value.
        self.room = clip(room.trim());
    }

    pub fn add(&mut self, m: &Message, now_ms: i64) -> bool {
        if !self.enabled || self.room.is_empty() {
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
        if !self.enabled || self.room.is_empty() {
            // Unknown room: do not read or merge another room's file (docs/history.md).
            return Vec::new();
        }
        let Ok(file) = fs::File::open(&self.path) else {
            return Vec::new();
        };
        // Bounded read: never trust that the file is still the size metadata reported.
        let mut text = String::new();
        if file
            .take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .is_err()
        {
            eprintln!("[history] ignoring {}: unreadable", self.path);
            return Vec::new();
        }
        if text.len() as u64 > MAX_FILE_BYTES {
            eprintln!("[history] ignoring {}: file too large", self.path);
            return Vec::new();
        }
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
        if file_room != self.room {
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
        // Keep only the newest `capacity` rows, matching what `add` retains in memory.
        if past.len() > self.capacity {
            past.drain(..past.len() - self.capacity);
        }
        // Seed the window so a short run does not shrink the history on the next restart.
        for m in past.iter().rev() {
            self.items.push_front(m.clone());
        }
        while self.items.len() > self.capacity {
            self.items.pop_front();
        }
        if !past.is_empty() {
            eprintln!("[history] restored {} row(s) from {}", past.len(), self.path);
        }
        past
    }

    pub fn save(&mut self) {
        if !self.enabled || self.unsaved == 0 || self.room.is_empty() {
            return;
        }
        let saved = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let stamp = format_utc(saved);
        // restore() rejects files above MAX_FILE_BYTES, so never write one. Serialize each row
        // once, then keep the longest newest suffix that fits the exact byte budget; drop the
        // discarded oldest rows from the in-memory window too.
        let room_json =
            serde_json::to_string(&self.room).unwrap_or_else(|_| "\"\"".into());
        let prefix = format!(
            "{{\"format\":{FORMAT},\"saved\":\"{stamp}\",\"room\":{room_json},\"messages\":["
        );
        let suffix = "]}\n";
        let budget = (MAX_FILE_BYTES as usize).saturating_sub(prefix.len() + suffix.len());
        let rendered: Vec<String> = self
            .items
            .iter()
            .map(|m| {
                serde_json::to_string(&write_message(m)).unwrap_or_else(|_| "null".into())
            })
            .collect();
        let mut used = 0usize;
        let mut keep_from = rendered.len();
        for i in (0..rendered.len()).rev() {
            let comma = usize::from(keep_from < rendered.len());
            let add = rendered[i].len() + comma;
            if add > budget.saturating_sub(used) {
                break;
            }
            used += add;
            keep_from = i;
        }
        if keep_from > 0 {
            for _ in 0..keep_from {
                self.items.pop_front();
            }
        }
        let mut text = String::with_capacity(prefix.len() + used + suffix.len());
        text.push_str(&prefix);
        for (i, message) in rendered[keep_from..].iter().enumerate() {
            if i > 0 {
                text.push(',');
            }
            text.push_str(message);
        }
        text.push_str(suffix);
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
                let _ = fs::remove_file(&tmp);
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
        .take(MAX_PARTS)
        .map(|f| {
            json!({
                "emote": if f.kind == FragmentKind::Emote { 1 } else { 0 },
                "text": clip(&f.text),
                "url": clip(&f.url),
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
        "avatar": clip(&m.avatar_url),
        "ts": m.ts_ms,
        "amount": clip(&m.amount),
        "amountValue": m.amount_value,
        "durationMs": m.duration_ms,
        "guardLevel": m.guard_level,
        "count": m.count,
        "mergeKey": clip(&m.merge_key),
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

    #[test]
    fn restore_keeps_newest_rows_and_respects_capacity() {
        let mut doc_messages = Vec::new();
        for name in ["u1", "u2", "u3", "u4", "u5"] {
            let mut m = Message::default();
            m.user = name.into();
            doc_messages.push(write_message(&m));
        }
        let doc = json!({
            "format": 1,
            "saved": "2026-01-01T00:00:00Z",
            "room": "1",
            "messages": doc_messages,
        });
        let path = std::env::temp_dir().join(format!(
            "pw-live-danmaku-history-test-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, doc.to_string()).unwrap();
        let mut h = HistoryStore::new(path.to_string_lossy().into_owned(), 2);
        h.set_room("1");
        let past = h.restore();
        assert_eq!(past.len(), 2);
        assert_eq!(past[0].user, "u4");
        assert_eq!(past[1].user, "u5");

        let mut fresh = Message::default();
        fresh.user = "new".into();
        assert!(h.add(&fresh, 1));
        h.save();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let users: Vec<&str> = saved["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["user"].as_str().unwrap())
            .collect();
        assert_eq!(users, vec!["u5", "new"]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn restore_requires_matching_known_room() {
        let mut m = Message::default();
        m.user = "u".into();
        let doc = json!({"format": 1, "saved": "x", "room": "111", "messages": [write_message(&m)]});
        let path = std::env::temp_dir().join(format!(
            "pw-live-danmaku-history-room-test-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, doc.to_string()).unwrap();
        let path_s = path.to_string_lossy().into_owned();

        let mut unknown = HistoryStore::new(path_s.clone(), 5);
        assert!(unknown.restore().is_empty());
        let fresh_msg = Message::default();
        assert!(!unknown.add(&fresh_msg, 1));
        unknown.save();
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("\"room\":\"111\""));
        unknown.set_room("222");
        assert!(unknown.restore().is_empty());
        unknown.set_room("111");
        assert_eq!(unknown.restore().len(), 1);

        // A very long room string is clipped consistently on set_room and in the saved file.
        let long_room = format!("{}x", "r".repeat(MAX_FIELD_BYTES + 100));
        let mut long = HistoryStore::new(path_s.clone(), 5);
        long.set_room(&long_room);
        let fresh = Message::default();
        assert!(long.add(&fresh, 1));
        long.save();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let saved_room = saved["room"].as_str().unwrap();
        assert_eq!(saved_room.len(), MAX_FIELD_BYTES);
        let mut again = HistoryStore::new(path_s, 5);
        again.set_room(&long_room);
        assert_eq!(again.restore().len(), 1);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn save_trims_oldest_rows_to_file_limit() {
        let path = std::env::temp_dir().join(format!(
            "pw-live-danmaku-history-cap-test-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut h = HistoryStore::new(path.to_string_lossy().into_owned(), 20);
        h.set_room("1");
        let mut big_parts = Vec::new();
        for _ in 0..MAX_PARTS {
            big_parts.push(Fragment {
                kind: FragmentKind::Text,
                text: "x".repeat(MAX_FIELD_BYTES),
                url: "y".repeat(MAX_FIELD_BYTES),
                px: 0,
                verb: false,
            });
        }
        for i in 0..10 {
            let mut m = Message::default();
            m.user = format!("u{i}");
            m.parts = big_parts.clone();
            h.add(&m, i);
        }
        h.save();
        let bytes = fs::read(&path).unwrap();
        assert!(bytes.len() <= MAX_FILE_BYTES as usize);
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        let arr = doc["messages"].as_array().unwrap();
        assert!(!arr.is_empty(), "newest rows should still fit");
        assert!(arr.len() < 10, "oldest rows should have been dropped");
        assert_eq!(arr.last().unwrap()["user"], "u9");
        assert!(arr.iter().all(|v| v["user"] != "u0"));
        let _ = fs::remove_file(&path);
    }
}
