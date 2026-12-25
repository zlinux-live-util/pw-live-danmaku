//! Bilibili web-room source: HTTP bootstrap, WBI signing, TLS WebSocket, event parsing, reconnect.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use flate2::read::{GzDecoder, ZlibDecoder};
use md5::{Digest, Md5};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use futures_util::{SinkExt, StreamExt};

use crate::event::SourceEvent;
use crate::http_util::{DEFAULT_UA, agent};
use crate::model::{
    Fragment, Message, MsgKind, UserType, entry_body, https_url, split_fragments,
};
use crate::pb::Pb;
use crate::state::RoomStats;
use crate::stats::apply_web_stat_cmd;

const API_BASE: &str = "https://api.live.bilibili.com";
const MAIN_API_BASE: &str = "https://api.bilibili.com";
const MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22,
    25, 54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn md5_hex(data: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(data);
    let out = hasher.finalize();
    let mut s = String::with_capacity(32);
    for b in out {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn mixin_key(img_key: &str, sub_key: &str) -> String {
    let raw = format!("{img_key}{sub_key}");
    if raw.len() < 64 {
        return String::new();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(32);
    for &idx in &MIXIN_KEY_ENC_TAB {
        if idx >= bytes.len() {
            return String::new();
        }
        out.push(bytes[idx] as char);
    }
    out.truncate(32);
    out
}

fn first_digits(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut v: i64 = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            v = v * 10 + i64::from(bytes[i] - b'0');
            if v > 2_000_000_000 {
                return None;
            }
            i += 1;
        }
        return Some(v);
    }
    None
}

pub struct WebClient {
    cookie: String,
    ua: String,
    agent: ureq::Agent,
    buvid: Option<String>,
    mixin: Option<String>,
    cookie_header: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DanmuEndpoint {
    pub host: String,
    pub port: u16,
    pub token: String,
}

impl WebClient {
    pub fn new(cookie: &str) -> Self {
        Self {
            cookie: cookie.to_owned(),
            ua: DEFAULT_UA.to_owned(),
            agent: agent(Duration::from_secs(12)),
            buvid: None,
            mixin: None,
            cookie_header: None,
        }
    }

    fn get(&mut self, url: &str) -> Result<String> {
        let cookie = self.cookie_header();
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", &self.ua)
            .header("Referer", "https://live.bilibili.com/")
            .header("Origin", "https://live.bilibili.com")
            .header("Accept", "application/json, text/plain, */*")
            .header("Accept-Language", "zh-CN,zh;q=0.9")
            .header("Cookie", &cookie)
            .call()
            .map_err(|e| anyhow!("GET {url}: {e}"))?;
        let text = resp
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| anyhow!("GET {url}: {e}"))?;
        Ok(text)
    }

    fn fetch_buvid(&mut self) -> Result<String> {
        if let Some(v) = &self.buvid {
            return Ok(v.clone());
        }
        let url = format!("{MAIN_API_BASE}/x/frontend/finger/spi");
        let body = self.get(&url)?;
        let root: Value = serde_json::from_str(&body)
            .map_err(|_| anyhow!("fetching buvid3: unexpected reply {body}"))?;
        let value = root
            .get("data")
            .and_then(|d| d.get("b_3"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if value.is_empty() {
            bail!("fetching buvid3: unexpected reply {body}");
        }
        self.buvid = Some(value.clone());
        Ok(value)
    }

    pub fn cookie_header(&mut self) -> String {
        if let Some(h) = &self.cookie_header {
            return h.clone();
        }
        let mut c = String::new();
        if !self.cookie.contains("buvid3=") {
            if let Ok(buvid) = self.fetch_buvid() {
                c.push_str(&format!("buvid3={buvid}; b_nut={}; ", now_secs()));
            }
        }
        c.push_str(&self.cookie);
        self.cookie_header = Some(c.clone());
        c
    }

    pub fn account_mid(&self) -> i64 {
        let key = "DedeUserID=";
        if let Some(at) = self.cookie.find(key) {
            let mut v = 0i64;
            for ch in self.cookie[at + key.len()..].chars() {
                if let Some(d) = ch.to_digit(10) {
                    v = v * 10 + i64::from(d);
                } else {
                    break;
                }
            }
            v
        } else {
            0
        }
    }

    fn wbi_mixin(&mut self) -> Result<String> {
        if let Some(m) = &self.mixin {
            return Ok(m.clone());
        }
        let url = format!("{MAIN_API_BASE}/x/web-interface/nav");
        let body = self.get(&url)?;
        let root: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let img = root
            .pointer("/data/wbi_img/img_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let sub = root
            .pointer("/data/wbi_img/sub_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        if img.is_empty() || sub.is_empty() {
            bail!("fetching wbi keys: unexpected reply {body}");
        }
        let key_of = |url: &str| -> String {
            let last = url.rsplit('/').next().unwrap_or("");
            last.split('.').next().unwrap_or("").to_owned()
        };
        let mixin = mixin_key(&key_of(img), &key_of(sub));
        if mixin.is_empty() {
            bail!("wbi keys: could not derive the mixin key");
        }
        self.mixin = Some(mixin.clone());
        Ok(mixin)
    }

    pub fn resolve_room(&mut self, input: &str) -> Result<i64> {
        let candidate = match first_digits(input) {
            Some(v) => v,
            None => {
                let body = self.get(input)?;
                let patterns = ["live.bilibili.com/", "\"roomid\":", "\"room_id\":"];
                let mut found = None;
                'outer: for pat in patterns {
                    let mut at = 0usize;
                    while let Some(pos) = body[at..].find(pat) {
                        let start = at + pos + pat.len();
                        let end = (start + 24).min(body.len());
                        if let Some(v) = first_digits(&body[start..end]) {
                            found = Some(v);
                            break 'outer;
                        }
                        at = start;
                    }
                }
                found.ok_or_else(|| anyhow!("no room number found in \"{input}\""))?
            }
        };
        let body = self.get(&format!(
            "{API_BASE}/room/v1/Room/room_init?id={candidate}"
        ))?;
        let root: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if root.get("code").and_then(Value::as_i64) != Some(0) {
            bail!("room_init failed for {candidate}: {body}");
        }
        let real = root
            .pointer("/data/room_id")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if real <= 0 {
            bail!("room_init returned no room_id: {body}");
        }
        Ok(real)
    }

    pub fn danmu_endpoint(&mut self, real_room_id: i64) -> Result<DanmuEndpoint> {
        let wts = now_secs();
        let mut params: Vec<(&str, String)> = vec![
            ("id", real_room_id.to_string()),
            ("type", "0".into()),
            ("context_type", "0".into()),
            ("wts", wts.to_string()),
        ];
        params.sort_by(|a, b| a.0.cmp(b.0));
        let mut query = String::new();
        for (i, (k, v)) in params.iter().enumerate() {
            if i > 0 {
                query.push('&');
            }
            let stripped: String = v.chars().filter(|c| !"!'()*".contains(*c)).collect();
            query.push_str(&percent_encode(k));
            query.push('=');
            query.push_str(&percent_encode(&stripped));
        }
        let mixin = self.wbi_mixin()?;
        let w_rid = md5_hex(format!("{query}{mixin}").as_bytes());
        let url = format!(
            "{API_BASE}/xlive/web-room/v1/index/getDanmuInfo?{query}&w_rid={w_rid}"
        );
        let body = self.get(&url)?;
        let root: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let code = root.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code != 0 {
            bail!("getDanmuInfo failed (code {code}): {body}");
        }
        let token = root
            .pointer("/data/token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let host_entry = root
            .pointer("/data/host_list/0")
            .cloned()
            .unwrap_or(Value::Null);
        let host = host_entry
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let port = host_entry
            .get("wss_port")
            .and_then(Value::as_i64)
            .unwrap_or(2245) as u16;
        if host.is_empty() || token.is_empty() {
            bail!("getDanmuInfo: {body}");
        }
        Ok(DanmuEndpoint { host, port, token })
    }
}

pub(crate) fn put_header(proto: u16, kind: u32, body: &[u8], seq: u32) -> Vec<u8> {
    let total = 16u32 + body.len() as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes());
    out.extend_from_slice(&proto.to_be_bytes());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn auth_packet(room_id: i64, token: &str, uid: i64) -> Vec<u8> {
    let body = format!(
        "{{\"uid\":{uid},\"roomid\":{room_id},\"protover\":3,\"platform\":\"web\",\"type\":2,\"key\":\"{token}\"}}"
    );
    put_header(3, 7, body.as_bytes(), 1)
}

fn heartbeat_packet() -> Vec<u8> {
    put_header(3, 2, b"[object]", 1)
}

pub(crate) struct PacketHeader {
    pub(crate) total_size: usize,
    pub(crate) proto: u16,
    pub(crate) kind: u32,
}

pub(crate) fn next_packet<'a>(input: &'a [u8]) -> Option<(PacketHeader, &'a [u8])> {
    if input.len() < 16 {
        return None;
    }
    let total = u32::from_be_bytes(input[0..4].try_into().ok()?) as usize;
    let hsize = u16::from_be_bytes(input[4..6].try_into().ok()?) as usize;
    let proto = u16::from_be_bytes(input[6..8].try_into().ok()?);
    let kind = u32::from_be_bytes(input[8..12].try_into().ok()?);
    if hsize < 16 || total < hsize || total > input.len() {
        return None;
    }
    Some((
        PacketHeader {
            total_size: total,
            proto,
            kind,
        },
        &input[hsize..total],
    ))
}

pub(crate) fn decompress(proto: u16, body: &[u8]) -> Option<Vec<u8>> {
    const MAX: usize = 64 * 1024 * 1024;
    match proto {
        0 => Some(body.to_vec()),
        2 => {
            let mut out = Vec::new();
            if ZlibDecoder::new(body)
                .take(MAX as u64 + 1)
                .read_to_end(&mut out)
                .is_ok()
                && out.len() <= MAX
            {
                return Some(out);
            }
            out.clear();
            if GzDecoder::new(body)
                .take(MAX as u64 + 1)
                .read_to_end(&mut out)
                .is_ok()
                && out.len() <= MAX
            {
                return Some(out);
            }
            None
        }
        3 => {
            let mut out = Vec::new();
            let mut decoder = brotli::Decompressor::new(body, 64 * 1024);
            if decoder
                .by_ref()
                .take(MAX as u64 + 1)
                .read_to_end(&mut out)
                .is_ok()
                && out.len() <= MAX
            {
                Some(out)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn for_each_json(message: &[u8], mut f: impl FnMut(&str) -> bool) -> bool {
    let Some((header, body)) = next_packet(message) else {
        return false;
    };
    if header.kind != 5 && header.kind != 8 {
        return false;
    }
    let is_document = matches!(body.first(), Some(b'{') | Some(b'['));
    if is_document {
        if let Ok(s) = std::str::from_utf8(body) {
            return f(s);
        }
        return false;
    }
    let Some(expanded) = decompress(header.proto, body) else {
        return false;
    };
    let mut rest = expanded.as_slice();
    while let Some((h, inner)) = next_packet(rest) {
        let total = h.total_size;
        rest = &rest[total..];
        if inner.is_empty() {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(inner) {
            if !f(s) {
                return true;
            }
        }
    }
    true
}

fn i64v(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_u64().map(|n| n as i64))
        .or_else(|| v.as_f64().map(|f| f as i64))
        .unwrap_or(0)
}

fn strv<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn object_or_json(v: &Value) -> Value {
    match v {
        Value::Object(_) => v.clone(),
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn base64_decode(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .or_else(|_| {
            let fixed: String = s
                .chars()
                .map(|c| match c {
                    '-' => '+',
                    '_' => '/',
                    c => c,
                })
                .collect();
            base64::engine::general_purpose::STANDARD.decode(fixed)
        })
        .unwrap_or_default()
}

/// Port of the old Bili::parseMessage for the web-room commands.
pub fn parse_web_message(json: &Value) -> Option<Message> {
    let cmd = json.get("cmd").and_then(Value::as_str).unwrap_or("");
    let mut out = Message::default();

    if cmd == "DANMU_MSG" || cmd.starts_with("DANMU_MSG:") {
        let info = json.get("info")?;
        let head = info.get(0)?;
        let tail = head.get(15)?;
        out.ts_ms = i64v(head.get(4).unwrap_or(&Value::Null));
        out.user = info
            .get(2)
            .and_then(|a| a.get(1))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let text = info.get(1).and_then(Value::as_str).unwrap_or("");
        let dm_type = i64v(head.get(12).unwrap_or(&Value::Null));
        if dm_type == 1 {
            let opts = object_or_json(head.get(13).unwrap_or(&Value::Null));
            out.parts.push(Fragment::emote(
                text,
                https_url(strv(&opts, "url")),
                i64v(opts.get("height").unwrap_or(&Value::Null)) as i32,
            ));
        } else {
            let extra = object_or_json(tail.get("extra").unwrap_or(&Value::Null));
            let mut emotes: Vec<(String, Fragment)> = Vec::new();
            if let Some(map) = extra.get("emots").and_then(Value::as_object) {
                for (token, e) in map {
                    let frag = Fragment::emote(
                        token.clone(),
                        https_url(strv(e, "url")),
                        i64v(e.get("height").unwrap_or(&Value::Null)) as i32,
                    );
                    emotes.push((token.clone(), frag));
                }
            }
            out.parts = split_fragments(text, &emotes);
        }
        if let Some(user) = tail.get("user").filter(|u| u.is_object()) {
            let base = user.get("base").unwrap_or(&Value::Null);
            let name = strv(base, "name");
            if !name.is_empty() {
                out.user = name.to_owned();
            }
            out.avatar_url = https_url(strv(base, "face"));
            let nc = i64v(base.get("name_color").unwrap_or(&Value::Null));
            if nc > 0 {
                out.user_color = (nc as u32) & 0xFFFFFF;
            }
            let guard = user
                .pointer("/guard/guard_level")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let medal_guard = user
                .pointer("/medal/guard_level")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if guard >= 3 || medal_guard >= 3 {
                out.user_type = UserType::Member;
            }
        }
        return Some(out);
    }

    if cmd == "INTERACT_WORD_V2" {
        let pb64 = json.pointer("/data/pb").and_then(Value::as_str).unwrap_or("");
        let bytes = base64_decode(pb64);
        let root = Pb::new(&bytes);
        out.user = root.str(2).to_owned();
        if out.user.is_empty() {
            return None;
        }
        match root.num(5) {
            1 => {
                out.kind = MsgKind::Entry;
                out.parts.push(Fragment::text(entry_body(1)));
            }
            2 => {
                out.kind = MsgKind::Follow;
                out.parts.push(Fragment::text("关注了主播"));
            }
            3 => {
                out.kind = MsgKind::Share;
                out.parts.push(Fragment::text("分享了直播间"));
            }
            _ => return None,
        }
        out.ts_ms = root.num(8) as i64;
        return Some(out);
    }

    if cmd == "SEND_GIFT_V2" {
        let pb64 = json.pointer("/data/pb").and_then(Value::as_str).unwrap_or("");
        let bytes = base64_decode(pb64);
        let root = Pb::new(&bytes);
        let gift = root.sub(10);
        let gift_name = gift.str(2).to_owned();
        if gift_name.is_empty() {
            return None;
        }
        out.user = root.str(2).to_owned();
        if out.user.is_empty() {
            return None;
        }
        out.kind = MsgKind::Gift;
        out.avatar_url = https_url(root.str(3));
        out.ts_ms = gift.num(10) as i64 * 1000;
        let mut verb = gift.str(18).to_owned();
        if verb.is_empty() {
            verb = "送出".into();
        }
        out.parts.push(Fragment::verb(format!("{verb} ")));
        let icon_pb = gift.sub(35);
        out.parts
            .push(Fragment::emote(gift_name.clone(), https_url(icon_pb.str(1)), 0));
        let count = gift.num(3) as i64;
        out = out.with_count(if count > 0 { count } else { 1 });
        out.merge_key = format!("gift/{}/{}", gift.num(1), gift_name);
        return Some(out);
    }

    if cmd == "LIKE_INFO_V3_CLICK" {
        let d = json.get("data").unwrap_or(&Value::Null);
        out.user = strv(d, "uname").to_owned();
        if out.user.is_empty() {
            out.user = d
                .pointer("/uinfo/base/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
        }
        if out.user.is_empty() {
            return None;
        }
        out.kind = MsgKind::Like;
        out.avatar_url = https_url(
            d.pointer("/uinfo/base/face")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let mut text = strv(d, "like_text").to_owned();
        if text.is_empty() {
            text = "为主播点赞了".into();
        }
        out.parts.push(Fragment::text(text));
        return Some(out);
    }

    if cmd == "SUPER_CHAT_MESSAGE" {
        let d = json.get("data").unwrap_or(&Value::Null);
        out.kind = MsgKind::Paid;
        let user = d.get("user_info").unwrap_or(&Value::Null);
        out.user = strv(user, "uname").to_owned();
        out.avatar_url = https_url(strv(user, "face"));
        out.ts_ms = i64v(d.get("start_time").unwrap_or(&Value::Null)) * 1000;
        let seconds = i64v(d.get("time").unwrap_or(&Value::Null));
        if seconds > 0 {
            out.duration_ms = seconds * 1000;
        }
        let price = i64v(d.get("price").unwrap_or(&Value::Null));
        if price > 0 {
            out.amount = format!("CN¥{price}");
            out.amount_value = price;
        }
        out.parts = split_fragments(strv(d, "message"), &[]);
        let guard = i64v(user.get("guard_level").unwrap_or(&Value::Null));
        let medal_guard = d
            .pointer("/medal_info/guard_level")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if guard >= 3 || medal_guard >= 3 {
            out.user_type = UserType::Member;
        }
        return Some(out);
    }

    if cmd == "GUARD_BUY" {
        let d = json.get("data").unwrap_or(&Value::Null);
        out.kind = MsgKind::Membership;
        out.user = strv(d, "username").to_owned();
        out.ts_ms = i64v(d.get("start_time").unwrap_or(&Value::Null)) * 1000;
        let gold = i64v(d.get("price").unwrap_or(&Value::Null));
        let level = i64v(d.get("guard_level").unwrap_or(&Value::Null));
        out.guard_level = level as i32;
        if gold > 0 {
            out.amount_value = gold / 1000;
        }
        let label = match level {
            3 => "舰长",
            2 => "提督",
            1 => "总督",
            _ => "",
        };
        if gold > 0 {
            let money = format!("CN¥{}", gold / 1000);
            out.amount = if label.is_empty() {
                money
            } else {
                format!("{label} · {money}")
            };
        } else {
            out.amount = label.to_owned();
        }
        if level >= 3 {
            out.user_type = UserType::Member;
        }
        return Some(out);
    }

    None
}

fn parse_doc(doc: &str, tx: &UnboundedSender<SourceEvent>, stats: &mut RoomStats, stats_dirty: &mut bool) {
    let Ok(json) = serde_json::from_str::<Value>(doc) else {
        return;
    };
    let cmd = json.get("cmd").and_then(Value::as_str).unwrap_or("");
    if cmd.is_empty() {
        return;
    }
    if let Some(data) = json.get("data") {
        if apply_web_stat_cmd(cmd, data, stats) {
            *stats_dirty = true;
            return;
        }
    }
    if let Some(msg) = parse_web_message(&json) {
        let _ = tx.send(SourceEvent::Message(msg));
    }
}

async fn web_session(
    client: &mut WebClient,
    room_input: &str,
    tx: &UnboundedSender<SourceEvent>,
    stop: &Arc<AtomicBool>,
    room_id: &Arc<AtomicI64>,
) -> Result<()> {
    let _ = tx.send(SourceEvent::Status("resolving room".into()));
    let real_room = client.resolve_room(room_input)?;
    room_id.store(real_room, Ordering::Relaxed);
    let _ = tx.send(SourceEvent::Status("fetching endpoint".into()));
    let ep = client.danmu_endpoint(real_room)?;

    let mut req = format!("wss://{}:{}/sub", ep.host, ep.port).into_client_request()?;
    req.headers_mut()
        .insert("User-Agent", HeaderValue::from_str(&client.ua)?);
    req.headers_mut()
        .insert("Origin", HeaderValue::from_static("https://live.bilibili.com"));
    let cookie = client.cookie_header();
    if !cookie.is_empty() {
        req.headers_mut()
            .insert("Cookie", HeaderValue::from_str(&cookie)?);
    }
    let _ = tx.send(SourceEvent::Status("connecting".into()));
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;
    let _ = tx.send(SourceEvent::Status("authenticating".into()));
    let uid = client.account_mid();
    ws.send(WsMessage::Binary(auth_packet(real_room, &ep.token, uid).into()))
        .await?;

    let auth_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut authed = false;
    while !authed {
        let remaining = auth_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("no auth reply within 30s");
        }
        let msg = match tokio::time::timeout(remaining, ws.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => bail!("connection lost during auth: {e}"),
            Ok(None) => bail!("connection closed during auth"),
            Err(_) => bail!("no auth reply within 30s"),
        };
        match msg {
            WsMessage::Binary(bytes) => {
                let mut reply = String::new();
                for_each_json(&bytes, |doc| {
                    reply = doc.to_owned();
                    true
                });
                if !reply.is_empty() {
                    let v: Value = serde_json::from_str(&reply).unwrap_or(Value::Null);
                    if v.get("code").and_then(Value::as_i64) == Some(0) {
                        break;
                    }
                    bail!("auth rejected: {reply}");
                }
            }
            WsMessage::Text(t) => {
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                if v.get("code").and_then(Value::as_i64) == Some(0) {
                    authed = true;
                } else {
                    bail!("auth rejected: {}", t.as_str());
                }
            }
            WsMessage::Ping(p) => ws.send(WsMessage::Pong(p)).await?,
            WsMessage::Close(_) => bail!("closed during auth"),
            _ => {}
        }
    }
    let _ = tx.send(SourceEvent::Connected(format!(
        "web room {real_room}{}",
        if uid > 0 { "" } else { " (guest)" }
    )));

    let mut stats = RoomStats::default();
    let mut hb = tokio::time::interval(Duration::from_secs(30));
    hb.tick().await;
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = ws.close(None).await;
            return Ok(());
        }
        let mut stats_dirty = false;
        tokio::select! {
            _ = hb.tick() => {
                ws.send(WsMessage::Binary(heartbeat_packet().into())).await?;
            }
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                if stop.load(Ordering::Relaxed) {
                    let _ = ws.close(None).await;
                    return Ok(());
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        for_each_json(&bytes, |doc| {
                            parse_doc(doc, tx, &mut stats, &mut stats_dirty);
                            true
                        });
                        if stats_dirty {
                            let _ = tx.send(SourceEvent::Stats(stats.clone()));
                        }
                    }
                    Some(Ok(WsMessage::Text(t))) => {
                        parse_doc(t.as_str(), tx, &mut stats, &mut stats_dirty);
                        if stats_dirty {
                            let _ = tx.send(SourceEvent::Stats(stats.clone()));
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        ws.send(WsMessage::Pong(p)).await?;
                    }
                    Some(Ok(WsMessage::Pong(_))) => {}
                    Some(Ok(WsMessage::Close(_))) => bail!("closed by peer"),
                    Some(Err(e)) => bail!("websocket error: {e}"),
                    None => bail!("websocket stream ended"),
                    _ => {}
                }
            }
        }
    }
}

pub async fn run_web(
    cookie: String,
    room_input: String,
    tx: UnboundedSender<SourceEvent>,
    stop: Arc<AtomicBool>,
    room_id: Arc<AtomicI64>,
) {
    let mut client = WebClient::new(&cookie);
    let mut backoff = 1u64;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let result = web_session(&mut client, &room_input, &tx, &stop, &room_id).await;
        if stop.load(Ordering::Relaxed) {
            return;
        }
        match result {
            Ok(()) => {
                backoff = 1;
            }
            Err(e) => {
                let _ = tx.send(SourceEvent::Disconnected(e.to_string()));
                let _ = tx.send(SourceEvent::Status(format!("reconnecting in {backoff}s: {e}")));
            }
        }
        for _ in 0..backoff * 10 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        backoff = (backoff * 2).min(30);
    }
}
