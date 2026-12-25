//! Platform-independent chat message model, plus the entry/gift mergers that were measured to be
//! necessary for bilibili's stream (see docs/internals.md).

use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserType {
    Normal,
    Member,
    Moderator,
    Owner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsgKind {
    Text,
    Paid,
    Membership,
    Gift,
    Entry,
    Like,
    Follow,
    Share,
}

impl MsgKind {
    pub fn is_card(self) -> bool {
        matches!(self, MsgKind::Paid | MsgKind::Membership)
    }
    pub fn is_ambient(self) -> bool {
        matches!(
            self,
            MsgKind::Entry | MsgKind::Like | MsgKind::Follow | MsgKind::Share
        )
    }
    pub fn name(self) -> &'static str {
        match self {
            MsgKind::Text => "text",
            MsgKind::Paid => "paid",
            MsgKind::Membership => "membership",
            MsgKind::Gift => "gift",
            MsgKind::Entry => "entry",
            MsgKind::Like => "like",
            MsgKind::Follow => "follow",
            MsgKind::Share => "share",
        }
    }
    pub fn from_name(s: &str) -> MsgKind {
        match s {
            "paid" => MsgKind::Paid,
            "membership" => MsgKind::Membership,
            "gift" => MsgKind::Gift,
            "entry" => MsgKind::Entry,
            "like" => MsgKind::Like,
            "follow" => MsgKind::Follow,
            "share" => MsgKind::Share,
            _ => MsgKind::Text,
        }
    }
}

impl UserType {
    pub fn name(self) -> &'static str {
        match self {
            UserType::Normal => "normal",
            UserType::Member => "member",
            UserType::Moderator => "moderator",
            UserType::Owner => "owner",
        }
    }
    pub fn from_name(s: &str) -> UserType {
        match s {
            "member" => UserType::Member,
            "moderator" => UserType::Moderator,
            "owner" => UserType::Owner,
            _ => UserType::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentKind {
    Text,
    Emote,
}

#[derive(Clone, Debug)]
pub struct Fragment {
    pub kind: FragmentKind,
    pub text: String,
    pub url: String,
    pub px: i32,
    pub verb: bool,
}

impl Fragment {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: FragmentKind::Text,
            text: text.into(),
            url: String::new(),
            px: 0,
            verb: false,
        }
    }
    pub fn verb(text: impl Into<String>) -> Self {
        Self {
            kind: FragmentKind::Text,
            text: text.into(),
            url: String::new(),
            px: 0,
            verb: true,
        }
    }
    pub fn emote(text: impl Into<String>, url: impl Into<String>, px: i32) -> Self {
        Self {
            kind: FragmentKind::Emote,
            text: text.into(),
            url: url.into(),
            px,
            verb: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Message {
    pub kind: MsgKind,
    pub user_type: UserType,
    pub user: String,
    pub user_color: u32,
    pub avatar_url: String,
    pub parts: Vec<Fragment>,
    pub amount: String,
    pub amount_value: i64,
    pub duration_ms: i64,
    pub guard_level: i32,
    pub count: i64,
    pub merge_key: String,
    pub ts_ms: i64,
    /// Process-local unique sequence number assigned when the row enters `SharedState`.
    /// Not persisted in history; used to deduplicate pinned overlay cards.
    pub seq: u64,
}

impl Default for Message {
    fn default() -> Self {
        Self {
            kind: MsgKind::Text,
            user_type: UserType::Normal,
            user: String::new(),
            user_color: 0,
            avatar_url: String::new(),
            parts: Vec::new(),
            amount: String::new(),
            amount_value: 0,
            duration_ms: 0,
            guard_level: 0,
            count: 0,
            merge_key: String::new(),
            ts_ms: 0,
            seq: 0,
        }
    }
}

const COUNT_TEXT: &str = " ×";

fn is_count(f: &Fragment) -> bool {
    f.kind == FragmentKind::Text && f.text.starts_with(COUNT_TEXT)
}

impl Message {
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for f in &self.parts {
            if f.kind == FragmentKind::Text || !f.text.is_empty() {
                out.push_str(&f.text);
            }
        }
        out
    }

    pub fn with_count(&self, total: i64) -> Message {
        let mut out = self.clone();
        out.count = total;
        while out.parts.last().is_some_and(is_count) {
            out.parts.pop();
        }
        if total > 1 {
            out.parts
                .push(Fragment::text(format!("{COUNT_TEXT}{total}")));
        }
        out
    }
}

pub fn entry_body(count: i64) -> String {
    if count <= 1 {
        "进入了直播间".to_owned()
    } else {
        format!("等 {count} 人进入了直播间")
    }
}

pub fn https_url(url: &str) -> String {
    match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    }
}

/// Splits a chat body at emote tokens the platform advertised, the same rule the overlay used.
pub fn split_fragments(text: &str, emotes: &[(String, Fragment)]) -> Vec<Fragment> {
    if emotes.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![Fragment::text(text)]
        };
    }
    let mut out = Vec::new();
    let mut run = String::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let mut hit: Option<&Fragment> = None;
        let mut hit_len = 0usize;
        if bytes[i] == b'[' {
            for (token, frag) in emotes {
                if token.len() > 2 && text[i..].starts_with(token.as_str()) {
                    hit = Some(frag);
                    hit_len = token.len();
                    break;
                }
            }
        }
        if let Some(frag) = hit {
            if !run.is_empty() {
                out.push(Fragment::text(std::mem::take(&mut run)));
            }
            out.push(frag.clone());
            i += hit_len;
        } else {
            let ch = text[i..].chars().next().unwrap();
            run.push(ch);
            i += ch.len_utf8();
        }
    }
    if !run.is_empty() {
        out.push(Fragment::text(run));
    }
    out
}

/// Folds entry notices into one row per window (5000 ms default).
pub struct EntryMerger {
    window_ms: i64,
    next_row_at_ms: i64,
    pending: i64,
    head: Message,
}

impl EntryMerger {
    pub const DEFAULT_WINDOW_MS: i64 = 5000;

    pub fn new(window_ms: i64) -> Self {
        Self {
            window_ms,
            next_row_at_ms: 0,
            pending: 0,
            head: Message::default(),
        }
    }

    pub fn push(&mut self, entry: Message, now_ms: i64) -> Option<Message> {
        if self.pending == 0 {
            self.head = entry;
        }
        self.pending = self.pending.saturating_add(1);
        self.flush(now_ms)
    }

    pub fn flush(&mut self, now_ms: i64) -> Option<Message> {
        if self.window_ms > 0 && now_ms < self.next_row_at_ms {
            return None;
        }
        let out = self.flush_all()?;
        if self.window_ms > 0 {
            self.next_row_at_ms = now_ms.saturating_add(self.window_ms);
        }
        Some(out)
    }

    pub fn flush_all(&mut self) -> Option<Message> {
        if self.pending == 0 {
            return None;
        }
        let mut out = self.head.clone();
        out.parts.clear();
        out.parts.push(Fragment::text(entry_body(self.pending)));
        out.count = self.pending;
        if self.window_ms > 0 {
            self.pending = 0;
        } else {
            self.pending -= 1;
            if self.pending == 0 {
                self.head = Message::default();
            }
        }
        Some(out)
    }
}

struct GiftRun {
    row: Message,
    total: i64,
    due_at_ms: i64,
}

/// Folds repeated gifts from one viewer for one gift into one counted row per window (3000 ms).
pub struct GiftMerger {
    window_ms: i64,
    runs: BTreeMap<String, GiftRun>,
}

impl GiftMerger {
    pub const DEFAULT_WINDOW_MS: i64 = 3000;

    pub fn new(window_ms: i64) -> Self {
        Self {
            window_ms,
            runs: BTreeMap::new(),
        }
    }

    fn key_of(gift: &Message) -> String {
        format!("{}\0{}\0{}", gift.user, gift.avatar_url, gift.merge_key)
    }

    pub fn push(&mut self, gift: Message, now_ms: i64, out: &mut Vec<Message>) {
        if self.window_ms <= 0 || gift.merge_key.is_empty() {
            out.push(gift);
            return;
        }
        // Emit runs whose window already elapsed before deciding whether this gift joins one.
        // Otherwise a gift arriving just after expiry but before the 250 ms flush tick would
        // extend the old window instead of starting a new row.
        self.flush(now_ms, out, false);
        let count = if gift.count > 0 { gift.count } else { 1 };
        let key = Self::key_of(&gift);
        let run = self.runs.entry(key).or_insert_with(|| GiftRun {
            row: gift.clone(),
            total: 0,
            due_at_ms: now_ms.saturating_add(self.window_ms),
        });
        if run.total == 0 {
            run.row = gift;
            run.due_at_ms = now_ms.saturating_add(self.window_ms);
        }
        run.total = run.total.saturating_add(count);
    }

    pub fn flush(&mut self, now_ms: i64, out: &mut Vec<Message>, ignore_window: bool) {
        if self.runs.is_empty() {
            return;
        }
        let mut due: Vec<(i64, String)> = self
            .runs
            .iter()
            .filter(|(_, run)| ignore_window || now_ms >= run.due_at_ms)
            .map(|(k, run)| (run.due_at_ms, k.clone()))
            .collect();
        due.sort_by_key(|(due_at, _)| *due_at);
        for (_, key) in due {
            if let Some(run) = self.runs.remove(&key) {
                out.push(run.row.with_count(run.total));
            }
        }
    }

    pub fn flush_all(&mut self, out: &mut Vec<Message>) {
        self.flush(0, out, true);
    }
}
