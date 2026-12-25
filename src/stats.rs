//! Room viewer/audience/rank statistics.
//!
//! Web source events (WATCHED_CHANGE, ONLINE_RANK_COUNT, ONLINE_RANK_V3) update these live; a
//! periodic HTTP poll of the public room page fills them in for both sources (the official open
//! platform API does not expose audience/rank data).

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::pb::Pb;
use crate::state::{RankEntry, RoomStats, Shared};

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0";

/// Parses the embedded `window.__NEPTUNE_IS_MY_WAIFU__` JSON from a live room page.
pub fn parse_live_page(html: &str) -> Option<RoomStats> {
    let marker = "window.__NEPTUNE_IS_MY_WAIFU__=";
    let start = html.find(marker)? + marker.len();
    let rest = &html[start..];
    let bytes = rest.as_bytes();
    let begin = bytes.iter().position(|&b| b == b'{')?;
    let mut depth = 0i32;
    let mut instr = false;
    let mut escape = false;
    let mut end = None;
    for (idx, &b) in bytes.iter().enumerate().skip(begin) {
        if instr {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                instr = false;
            }
        } else if b == b'"' {
            instr = true;
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                end = Some(idx + 1);
                break;
            }
        }
    }
    let end = end?;
    let root: Value = serde_json::from_str(&rest[begin..end]).ok()?;
    let data = root.get("roomInfoRes")?.get("data")?;
    let mut stats = RoomStats::default();
    if let Some(n) = data
        .get("room_info")
        .and_then(|v| v.get("online"))
        .and_then(Value::as_u64)
    {
        stats.online = Some(n);
    }
    if let Some(n) = data
        .get("watched_show")
        .and_then(|v| v.get("num"))
        .and_then(Value::as_u64)
    {
        stats.watched = Some(n);
    }
    if let Some(entry) = data
        .get("room_rank_info")
        .and_then(|v| v.get("user_rank_entry"))
        .and_then(|v| v.get("user_contribution_rank_entry"))
    {
        if let Some(n) = entry.get("count").and_then(Value::as_u64) {
            stats.audience = Some(n);
        }
        if let Some(items) = entry.get("item").and_then(Value::as_array) {
            let mut best: Option<RankEntry> = None;
            for item in items {
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let rank = item.get("rank").and_then(Value::as_u64).unwrap_or(0);
                if rank != 1 {
                    continue;
                }
                best = Some(RankEntry {
                    uid: item.get("uid").and_then(Value::as_i64).unwrap_or(0),
                    name: name.to_owned(),
                    score: item
                        .get("score")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                        .unwrap_or(0),
                    rank,
                });
            }
            if let Some(best) = best {
                stats.rank1 = Some(best);
            }
        }
    }
    Some(stats)
}

pub fn fetch_live_stats(room: i64) -> Option<RoomStats> {
    if room <= 0 {
        return None;
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .build()
        .into();
    let url = format!("https://live.bilibili.com/{room}");
    let html = agent
        .get(&url)
        .header("User-Agent", UA)
        .header("Referer", "https://live.bilibili.com/")
        .call()
        .ok()
        .and_then(|mut resp| {
            resp.body_mut()
                .with_config()
                .limit(4 * 1024 * 1024)
                .read_to_string()
                .ok()
        });
    let mut stats = html.as_deref().and_then(parse_live_page).unwrap_or_default();
    if stats.online.is_none() {
        // Some rooms (for example activity / campaign pages) serve a fallback HTML shell
        // without the embedded Neptune state. The lightweight room API still reports the
        // current online count for those rooms.
        let info_url =
            format!("https://api.live.bilibili.com/room/v1/Room/get_info?room_id={room}");
        if let Ok(mut resp) = agent
            .get(&info_url)
            .header("User-Agent", UA)
            .header("Referer", "https://live.bilibili.com/")
            .call()
        {
            if let Ok(text) = resp
                .body_mut()
                .with_config()
                .limit(512 * 1024)
                .read_to_string()
            {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if let Some(n) = v
                        .get("data")
                        .and_then(|d| d.get("online"))
                        .and_then(Value::as_u64)
                    {
                        stats.online = Some(n);
                    }
                }
            }
        }
    }
    if stats.online.is_none()
        && stats.watched.is_none()
        && stats.audience.is_none()
        && stats.rank1.is_none()
    {
        None
    } else {
        Some(stats)
    }
}

/// Spawns a polling thread; room id can be filled in later by the source once known.
pub fn spawn_poller(shared: Shared, room_id: Arc<AtomicI64>, stop: Arc<std::sync::atomic::AtomicBool>) {
    thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let room = room_id.load(Ordering::Relaxed);
            if room <= 0 {
                // Wait until the source resolves the real room id, polling briefly so stats
                // appear soon after connecting instead of waiting a full 20s period.
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) || room_id.load(Ordering::Relaxed) > 0 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
            if let Some(stats) = fetch_live_stats(room) {
                let mut s = shared.lock().unwrap();
                let cur = &mut s.stats;
                if stats.online.is_some() {
                    cur.online = stats.online;
                }
                if stats.watched.is_some() {
                    cur.watched = stats.watched;
                }
                if stats.audience.is_some() {
                    cur.audience = stats.audience;
                }
                if stats.rank1.is_some() {
                    cur.rank1 = stats.rank1;
                }
            }
            for _ in 0..200 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let now_room = room_id.load(Ordering::Relaxed);
                if now_room > 0 && now_room != room {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    });
}

/// Applies one web-room statistics command to `stats`. Returns true if it was a stats command.
pub fn apply_web_stat_cmd(cmd: &str, data: &Value, stats: &mut RoomStats) -> bool {
    match cmd {
        "WATCHED_CHANGE" => {
            if let Some(n) = data.get("num").and_then(Value::as_u64) {
                stats.watched = Some(n);
            }
            true
        }
        "ONLINE_RANK_COUNT" => {
            if let Some(n) = data
                .get("online_count")
                .and_then(Value::as_u64)
                .or_else(|| data.get("count").and_then(Value::as_u64))
            {
                stats.audience = Some(n);
            }
            true
        }
        "ONLINE_RANK_V3" => {
            if let Some(pb64) = data.get("pb").and_then(Value::as_str) {
                let bytes = base64_decode(pb64);
                // Repeated field 3: each rank entry with field 1 uid, 3 score-string, 4 name,
                // 5 rank (measured from a live capture).
                let mut best: Option<RankEntry> = None;
                for entry in scan_submessages(&bytes, 3) {
                    let p = Pb::new(entry);
                    let rank = p.num(5);
                    if rank != 1 {
                        continue;
                    }
                    let name = p.str(4).to_owned();
                    if name.is_empty() {
                        continue;
                    }
                    best = Some(RankEntry {
                        uid: p.num(1) as i64,
                        name,
                        score: p.str(3).parse::<u64>().unwrap_or(0),
                        rank,
                    });
                }
                if best.is_some() {
                    stats.rank1 = best;
                }
            }
            true
        }
        "ROOM_REAL_TIME_MESSAGE_UPDATE" => {
            if let Some(n) = data.get("online").and_then(Value::as_u64) {
                if n > 0 {
                    stats.online = Some(n);
                }
            }
            true
        }
        _ => false,
    }
}

fn scan_submessages<'a>(bytes: &'a [u8], target: i32) -> Vec<&'a [u8]> {
    // Reuse Pb to find the first occurrence only; ONLINE_RANK_V3 carries repeated field 3, so a
    // small standalone wire scan is needed to collect every occurrence.
    let mut out = Vec::new();
    let mut i = 0usize;
    let read_varint = |i: &mut usize| -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let c = *bytes.get(*i)?;
            *i += 1;
            v |= u64::from(c & 0x7F) << shift;
            if c & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    };
    while i < bytes.len() {
        let Some(key) = read_varint(&mut i) else {
            break;
        };
        let field = (key >> 3) as i32;
        match key & 7 {
            0 => {
                let Some(_) = read_varint(&mut i) else { break };
            }
            1 => {
                if i + 8 > bytes.len() {
                    break;
                }
                i += 8;
            }
            2 => {
                let Some(n) = read_varint(&mut i) else { break };
                let Ok(n) = usize::try_from(n) else { break };
                let Some(end) = i.checked_add(n) else { break };
                if end > bytes.len() {
                    break;
                }
                if field == target {
                    out.push(&bytes[i..end]);
                }
                i = end;
            }
            5 => {
                if i + 4 > bytes.len() {
                    break;
                }
                i += 4;
            }
            _ => break,
        }
    }
    out
}

fn base64_decode(s: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .or_else(|_| {
            let fixed: String = s
                .chars()
                .map(|c| match c {
                    '-' => '+',
                    '_' => '/',
                    other => other,
                })
                .collect();
            base64::engine::general_purpose::STANDARD.decode(fixed)
        })
        .unwrap_or_default()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_submessages_rejects_huge_length() {
        let mut bytes = vec![0x1a];
        bytes.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
        assert!(scan_submessages(&bytes, 3).is_empty());
    }

    #[test]
    fn parse_live_page_extracts_neptune_stats() {
        let html = r#"<html><script>window.__NEPTUNE_IS_MY_WAIFU__={"roomInfoRes":{"data":{"room_info":{"online":12},"watched_show":{"num":34},"room_rank_info":{"user_rank_entry":{"user_contribution_rank_entry":{"count":56,"item":[{"name":"a","rank":2,"score":1},{"name":"b","rank":1,"score":"789","uid":9}]}}}}}}</script></html>"#;
        let stats = parse_live_page(html).unwrap();
        assert_eq!(stats.online, Some(12));
        assert_eq!(stats.watched, Some(34));
        assert_eq!(stats.audience, Some(56));
        let rank = stats.rank1.unwrap();
        assert_eq!(rank.name, "b");
        assert_eq!(rank.score, 789);
    }
}
