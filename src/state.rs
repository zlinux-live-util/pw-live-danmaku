//! State shared between the network task, the TUI, the overlay and the --ws feed.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::model::Message;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RankEntry {
    pub uid: i64,
    pub name: String,
    pub score: u64,
    pub rank: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomStats {
    /// Bilibili popularity/heat value (`room_info.online` / `popularity.popularity`), NOT a
    /// concurrent viewer count. The public page exposes it as "N人气".
    pub online: Option<u64>,
    /// Cumulative "people who watched" counter (WATCHED_CHANGE / watched_show).
    pub watched: Option<u64>,
    /// Number of room audience / online-rank entries (user_contribution_rank_entry.count or
    /// ONLINE_RANK_COUNT.online_count).
    pub audience: Option<u64>,
    pub rank1: Option<RankEntry>,
}

#[derive(Clone, Debug)]
pub struct SharedState {
    pub messages: VecDeque<Message>,
    pub stats: RoomStats,
    pub connected: bool,
    pub status: String,
    pub total: u64,
    pub cap: usize,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            messages: VecDeque::new(),
            stats: RoomStats::default(),
            connected: false,
            status: "starting".into(),
            total: 0,
            cap: 2000,
        }
    }
}

impl SharedState {
    pub fn push(&mut self, m: Message) {
        self.total += 1;
        self.messages.push_back(m);
        while self.messages.len() > self.cap {
            self.messages.pop_front();
        }
    }

}

pub type Shared = Arc<Mutex<SharedState>>;
