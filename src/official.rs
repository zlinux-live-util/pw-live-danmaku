//! Bilibili live open-platform source (official API): signed HTTP lifecycle + long-link events.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, KeyInit, Mac};
use md5::{Digest, Md5};
use serde_json::Value;
use sha2::Sha256;
use tokio::sync::mpsc::UnboundedSender;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::event::SourceEvent;
use crate::http_util::{DEFAULT_UA, agent};
use crate::model::{Fragment, Message, MsgKind, UserType, https_url, split_fragments};
use crate::web::{decompress, next_packet, put_header};

const API_BASE: &str = "https://live-open.biliapi.com";

type HmacSha256 = Hmac<Sha256>;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn md5_hex(data: &[u8]) -> String {
    let mut h = Md5::new();
    h.update(data);
    let out = h.finalize();
    out.iter().map(|b| format!("{b:02x}")).collect()
}

fn json_escape(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn make_nonce() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{n:x}")
}

pub fn signature(secret: &str, ak: &str, md5: &str, nonce: &str, timestamp: &str) -> String {
    let signing = format!(
        "x-bili-accesskeyid:{ak}\nx-bili-content-md5:{md5}\nx-bili-signature-method:HMAC-SHA256\nx-bili-signature-nonce:{nonce}\nx-bili-signature-version:1.0\nx-bili-timestamp:{timestamp}"
    );
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC key");
    mac.update(signing.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct OfficialConfig {
    pub access_key_id: String,
    pub access_key_secret: String,
    pub project_id: i64,
    pub identity_code: String,
    pub ua: String,
    pub agent: ureq::Agent,
}

impl OfficialConfig {
    pub fn new(
        access_key_id: &str,
        access_key_secret: &str,
        project_id: i64,
        identity_code: &str,
    ) -> Self {
        Self {
            access_key_id: access_key_id.into(),
            access_key_secret: access_key_secret.into(),
            project_id,
            identity_code: identity_code.into(),
            ua: DEFAULT_UA.into(),
            agent: agent(Duration::from_secs(8)),
        }
    }

    fn post(&self, path: &str, body: &str) -> Result<Value> {
        let timestamp = now_secs().to_string();
        let nonce = make_nonce();
        let md5 = md5_hex(body.as_bytes());
        let sig = signature(
            &self.access_key_secret,
            &self.access_key_id,
            &md5,
            &nonce,
            &timestamp,
        );
        let url = format!("{API_BASE}{path}");
        let mut resp = self
            .agent
            .post(&url)
            .header("User-Agent", &self.ua)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("x-bili-accesskeyid", &self.access_key_id)
            .header("x-bili-content-md5", &md5)
            .header("x-bili-signature-method", "HMAC-SHA256")
            .header("x-bili-signature-nonce", &nonce)
            .header("x-bili-signature-version", "1.0")
            .header("x-bili-timestamp", &timestamp)
            .header("Authorization", &sig)
            .send(body)
            .map_err(|e| anyhow!("official API {path}: {e}"))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            bail!("official API {path}: HTTP {status}");
        }
        let text = resp
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| anyhow!("official API {path}: {e}"))?;
        let root: Value = serde_json::from_str(&text)
            .map_err(|_| anyhow!("official API {path}: unexpected reply {text}"))?;
        let code = root.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = root
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or(&text);
            bail!("official API {path} failed (code {code}): {msg}");
        }
        Ok(root)
    }

    pub fn start(&self) -> Result<OfficialSession> {
        let body = format!(
            "{{\"code\":\"{}\",\"app_id\":{}}}",
            json_escape(&self.identity_code),
            self.project_id
        );
        let root = self.post("/v2/app/start", &body)?;
        let game_id = root
            .pointer("/data/game_info/game_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let auth_body = root
            .pointer("/data/websocket_info/auth_body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let links: Vec<String> = root
            .pointer("/data/websocket_info/wss_link")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let room_id = root
            .pointer("/data/anchor_info/room_id")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if game_id.is_empty() || auth_body.is_empty() || links.is_empty() {
            bail!("official start reply missing game_id/auth_body/wss_link");
        }
        Ok(OfficialSession {
            game_id,
            auth_body,
            wss_links: links,
            room_id,
        })
    }

    pub fn heartbeat(&self, game_id: &str) -> Result<()> {
        let body = format!("{{\"game_id\":\"{}\"}}", json_escape(game_id));
        self.post("/v2/app/heartbeat", &body)?;
        Ok(())
    }

    pub fn end(&self, game_id: &str) {
        let body = format!(
            "{{\"app_id\":{},\"game_id\":\"{}\"}}",
            self.project_id,
            json_escape(game_id)
        );
        let _ = self.post("/v2/app/end", &body);
    }
}

pub struct OfficialSession {
    pub game_id: String,
    pub auth_body: String,
    pub wss_links: Vec<String>,
    pub room_id: i64,
}

fn parse_official_message(json: &Value) -> Option<Message> {
    let cmd = json.get("cmd").and_then(Value::as_str).unwrap_or("");
    let d = json.get("data").unwrap_or(&Value::Null);
    let mut out = Message::default();
    let i64v = |v: Option<&Value>| -> i64 {
        v.and_then(|x| x.as_i64().or_else(|| x.as_u64().map(|n| n as i64)))
            .unwrap_or(0)
    };
    let strv = |v: &Value, key: &str| -> String {
        v.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
    };

    if cmd == "LIVE_OPEN_PLATFORM_DM" {
        out.user = strv(d, "uname");
        if out.user.is_empty() {
            return None;
        }
        out.kind = MsgKind::Text;
        out.avatar_url = https_url(&strv(d, "uface"));
        out.ts_ms = i64v(d.get("timestamp")) * 1000;
        if i64v(d.get("is_admin")) == 1 {
            out.user_type = UserType::Moderator;
        } else if i64v(d.get("guard_level")) > 0 {
            out.user_type = UserType::Member;
        }
        let body = strv(d, "msg");
        let emoji = strv(d, "emoji_img_url");
        if i64v(d.get("dm_type")) == 1 && !emoji.is_empty() {
            out.parts.push(Fragment::emote(body, https_url(&emoji), 0));
        } else {
            out.parts = split_fragments(&body, &[]);
        }
        return (!out.parts.is_empty()).then_some(out);
    }

    if cmd == "LIVE_OPEN_PLATFORM_SEND_GIFT" {
        let gift_name = strv(d, "gift_name");
        if gift_name.is_empty() {
            return None;
        }
        out.user = strv(d, "uname");
        if out.user.is_empty() {
            return None;
        }
        out.kind = MsgKind::Gift;
        out.avatar_url = https_url(&strv(d, "uface"));
        out.ts_ms = i64v(d.get("timestamp")) * 1000;
        out.parts.push(Fragment::verb("投喂 "));
        out.parts
            .push(Fragment::emote(gift_name.clone(), https_url(&strv(d, "gift_icon")), 0));
        let n = i64v(d.get("gift_num"));
        out = out.with_count(if n > 0 { n } else { 1 });
        out.merge_key = format!("gift/{}/{}", i64v(d.get("gift_id")), gift_name);
        return Some(out);
    }

    if cmd == "LIVE_OPEN_PLATFORM_SUPER_CHAT" {
        let user = d.get("user_info").unwrap_or(&Value::Null);
        out.user = strv(d, "uname");
        if out.user.is_empty() {
            out.user = strv(user, "uname");
        }
        out.kind = MsgKind::Paid;
        let uface = strv(d, "uface");
        let face_fallback = strv(user, "uface");
        out.avatar_url = https_url(if uface.is_empty() {
            &face_fallback
        } else {
            &uface
        });
        let start = i64v(d.get("start_time"));
        let end = i64v(d.get("end_time"));
        out.ts_ms = (if start > 0 { start } else { i64v(d.get("timestamp")) }) * 1000;
        if end > start && start > 0 {
            out.duration_ms = (end - start) * 1000;
        }
        let rmb = i64v(d.get("rmb"));
        if rmb > 0 {
            out.amount = format!("CN¥{rmb}");
            out.amount_value = rmb;
        }
        out.parts = split_fragments(&strv(d, "message"), &[]);
        if i64v(d.get("guard_level")) > 0 {
            out.user_type = UserType::Member;
        }
        return Some(out);
    }

    if cmd == "LIVE_OPEN_PLATFORM_GUARD" {
        let user = d.get("user_info").unwrap_or(&Value::Null);
        out.kind = MsgKind::Membership;
        out.user = strv(user, "uname");
        if out.user.is_empty() {
            out.user = strv(d, "uname");
        }
        out.avatar_url = https_url(&strv(user, "uface"));
        out.ts_ms = i64v(d.get("timestamp")) * 1000;
        let level = i64v(d.get("guard_level"));
        out.guard_level = level as i32;
        let price = i64v(d.get("price"));
        if price > 0 {
            out.amount_value = price / 1000;
        }
        let label = match level {
            3 => "舰长",
            2 => "提督",
            1 => "总督",
            _ => "",
        };
        if price > 0 {
            let money = format!("CN¥{}", price / 1000);
            out.amount = if label.is_empty() {
                money
            } else {
                format!("{label} · {money}")
            };
        } else {
            out.amount = label.to_owned();
        }
        if level > 0 {
            out.user_type = UserType::Member;
        }
        return Some(out);
    }

    if cmd == "LIVE_OPEN_PLATFORM_LIKE" {
        out.user = strv(d, "uname");
        if out.user.is_empty() {
            return None;
        }
        out.kind = MsgKind::Like;
        out.avatar_url = https_url(&strv(d, "uface"));
        out.ts_ms = i64v(d.get("timestamp")) * 1000;
        let mut text = strv(d, "like_text");
        if text.is_empty() {
            text = "为主播点赞了".into();
        }
        out.parts.push(Fragment::text(text));
        return Some(out);
    }

    if cmd == "LIVE_OPEN_PLATFORM_LIVE_ROOM_ENTER" {
        out.user = strv(d, "uname");
        if out.user.is_empty() {
            return None;
        }
        out.kind = MsgKind::Entry;
        out.ts_ms = i64v(d.get("timestamp")) * 1000;
        out.parts.push(Fragment::text("进入了直播间"));
        return Some(out);
    }
    None
}

fn parse_wss_url(url: &str) -> Result<(String, u16, String)> {
    let parsed = url::Url::parse(url).map_err(|e| anyhow!("bad wss link {url}: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("empty host in {url}"))?
        .to_owned();
    let port = parsed.port().unwrap_or(443);
    let path = if parsed.path().is_empty() {
        "/".to_owned()
    } else {
        parsed.path().to_owned()
    };
    Ok((host, port, path))
}

async fn official_ws_session(
    cfg: &OfficialConfig,
    session: &OfficialSession,
    tx: &UnboundedSender<SourceEvent>,
    stop: &Arc<AtomicBool>,
    room_id: &Arc<AtomicI64>,
) -> Result<()> {
    if session.room_id > 0 {
        room_id.store(session.room_id, Ordering::Relaxed);
    }
    let mut last_err = "no wss_link entries".to_string();
    let mut chosen = None;
    for link in &session.wss_links {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let (host, port, path) = match parse_wss_url(link) {
            Ok(v) => v,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let url = format!("wss://{host}:{port}{path}");
        let mut req = match url.into_client_request() {
            Ok(r) => r,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let _ = req
            .headers_mut()
            .insert("User-Agent", HeaderValue::from_str(&cfg.ua)?);
        let _ = tx.send(SourceEvent::Status("connecting".into()));
        match tokio_tungstenite::connect_async(req).await {
            Ok((mut ws, _)) => {
                let auth = put_header(0, 7, session.auth_body.as_bytes(), 1);
                ws.send(WsMessage::Binary(auth.into())).await?;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                let mut authed = false;
                while !authed {
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if rem.is_zero() {
                        last_err = "auth timed out".into();
                        break;
                    }
                    match tokio::time::timeout(rem, ws.next()).await {
                        Ok(Some(Ok(WsMessage::Binary(bytes)))) => {
                            let mut reply = String::new();
                            let mut rest = bytes.as_ref();
                            while let Some((h, body)) = next_packet(rest) {
                                let total = h.total_size;
                                rest = &rest[total..];
                                if let Ok(s) = std::str::from_utf8(body) {
                                    reply = s.to_owned();
                                    break;
                                }
                            }
                            if !reply.is_empty() {
                                let v: Value =
                                    serde_json::from_str(&reply).unwrap_or(Value::Null);
                                if v.get("code").and_then(Value::as_i64) == Some(0) {
                                    authed = true;
                                } else {
                                    last_err = format!("auth rejected: {reply}");
                                    break;
                                }
                            }
                        }
                        Ok(Some(Ok(WsMessage::Ping(p)))) => {
                            let _ = ws.send(WsMessage::Pong(p)).await;
                        }
                        Ok(Some(Ok(WsMessage::Close(_)))) => {
                            last_err = "closed during auth".into();
                            break;
                        }
                        Ok(Some(Err(e))) => {
                            last_err = e.to_string();
                            break;
                        }
                        Ok(None) => {
                            last_err = "closed during auth".into();
                            break;
                        }
                        Err(_) => {
                            last_err = "auth timed out".into();
                            break;
                        }
                        _ => {}
                    }
                }
                if authed {
                    chosen = Some(ws);
                    break;
                }
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let Some(mut ws) = chosen else {
        return Err(anyhow!("official connect failed: {last_err}"));
    };
    let _ = tx.send(SourceEvent::Connected(format!(
        "official room {} game {}",
        session.room_id, session.game_id
    )));
    let _ = tx.send(SourceEvent::Status("streaming".into()));

    let mut ws_hb = tokio::time::interval(Duration::from_secs(20));
    let mut app_hb = tokio::time::interval(Duration::from_secs(20));
    ws_hb.tick().await;
    app_hb.tick().await;
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = ws.close(None).await;
            return Ok(());
        }
        tokio::select! {
            _ = ws_hb.tick() => {
                let pkt = put_header(0, 2, b"", 1);
                ws.send(WsMessage::Binary(pkt.into())).await?;
            }
            _ = app_hb.tick() => {
                let gid = session.game_id.clone();
                let secret = cfg.access_key_secret.clone();
                let ak = cfg.access_key_id.clone();
                let pid = cfg.project_id;
                let ua = cfg.ua.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let c = OfficialConfig::new(&ak, &secret, pid, "");
                    let mut c = c;
                    c.ua = ua;
                    c.heartbeat(&gid)
                }).await;
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Err(anyhow!("official heartbeat failed: {e}")),
                    Err(e) => return Err(anyhow!("official heartbeat task: {e}")),
                }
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
                        let mut rest = bytes.as_ref();
                        while let Some((h, body)) = next_packet(rest) {
                            let total = h.total_size;
                            rest = &rest[total..];
                            if h.kind != 5 && h.kind != 8 { continue; }
                            let expanded = if matches!(body.first(), Some(b'{') | Some(b'[')) {
                                Some(body.to_vec())
                            } else {
                                decompress(h.proto, body)
                            };
                            let Some(expanded) = expanded else { continue };
                            let mut inner = expanded.as_slice();
                            // A batch may itself be framed packets.
                            if matches!(inner.first(), Some(b'{') | Some(b'[')) {
                                if let Ok(s) = std::str::from_utf8(inner) {
                                    handle_official_doc(s, tx, stop);
                                }
                            } else {
                                while let Some((ih, ib)) = next_packet(inner) {
                                    let it = ih.total_size;
                                    inner = &inner[it..];
                                    if let Ok(s) = std::str::from_utf8(ib) {
                                        handle_official_doc(s, tx, stop);
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(WsMessage::Text(t))) => handle_official_doc(t.as_str(), tx, stop),
                    Some(Ok(WsMessage::Ping(p))) => { ws.send(WsMessage::Pong(p)).await?; }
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

fn handle_official_doc(doc: &str, tx: &UnboundedSender<SourceEvent>, stop: &Arc<AtomicBool>) {
    let Ok(json) = serde_json::from_str::<Value>(doc) else {
        return;
    };
    let cmd = json.get("cmd").and_then(Value::as_str).unwrap_or("");
    if cmd == "LIVE_OPEN_PLATFORM_INTERACTION_END" {
        let _ = tx.send(SourceEvent::Status("official session ended".into()));
        stop.store(true, Ordering::Relaxed);
        return;
    }
    if let Some(msg) = parse_official_message(&json) {
        let _ = tx.send(SourceEvent::Message(msg));
    }
}

pub async fn run_official(
    access_key_id: String,
    access_key_secret: String,
    project_id: i64,
    identity_code: String,
    tx: UnboundedSender<SourceEvent>,
    stop: Arc<AtomicBool>,
    room_id: Arc<AtomicI64>,
) {
    let cfg = OfficialConfig::new(
        &access_key_id,
        &access_key_secret,
        project_id,
        &identity_code,
    );
    let mut backoff = 1u64;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let _ = tx.send(SourceEvent::Status("starting official session".into()));
        let started = cfg.start();
        match started {
            Ok(session) => {
                let gid = session.game_id.clone();
                let result = official_ws_session(&cfg, &session, &tx, &stop, &room_id).await;
                // Always close the game session on the platform.
                let gid2 = gid.clone();
                let ak = cfg.access_key_id.clone();
                let sk = cfg.access_key_secret.clone();
                let pid = cfg.project_id;
                let ua = cfg.ua.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let mut c = OfficialConfig::new(&ak, &sk, pid, "");
                    c.ua = ua;
                    c.end(&gid2);
                })
                .await;
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Err(e) = result {
                    let _ = tx.send(SourceEvent::Disconnected(e.to_string()));
                    let _ = tx.send(SourceEvent::Status(format!(
                        "reconnecting in {backoff}s: {e}"
                    )));
                } else {
                    backoff = 1;
                }
            }
            Err(e) => {
                let _ = tx.send(SourceEvent::Disconnected(e.to_string()));
                let _ = tx.send(SourceEvent::Status(format!(
                    "reconnecting in {backoff}s: {e}"
                )));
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
