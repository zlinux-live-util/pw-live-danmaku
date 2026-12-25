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
use crate::web::{for_each_json, next_packet, put_header};

const API_BASE: &str = "https://live-open.biliapi.com";

type HmacSha256 = Hmac<Sha256>;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn secs_to_ms(v: i64) -> i64 {
    v.max(0).saturating_mul(1000)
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
        v.and_then(|x| {
            x.as_i64()
                .or_else(|| x.as_u64().map(|n| i64::try_from(n).unwrap_or(i64::MAX)))
        })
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
        out.ts_ms = secs_to_ms(i64v(d.get("timestamp")));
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
        out.ts_ms = secs_to_ms(i64v(d.get("timestamp")));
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
        out.ts_ms = secs_to_ms(if start > 0 {
            start
        } else {
            i64v(d.get("timestamp"))
        });
        if end > start && start > 0 {
            out.duration_ms = end.saturating_sub(start).saturating_mul(1000);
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
        out.ts_ms = secs_to_ms(i64v(d.get("timestamp")));
        let level = i64v(d.get("guard_level"));
        out.guard_level = i32::try_from(level).unwrap_or(0);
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
        out.ts_ms = secs_to_ms(i64v(d.get("timestamp")));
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
        out.ts_ms = secs_to_ms(i64v(d.get("timestamp")));
        out.parts.push(Fragment::text("进入了直播间"));
        return Some(out);
    }
    None
}

fn parse_wss_url(url: &str) -> Result<(String, u16, String)> {
    let parsed = url::Url::parse(url).map_err(|e| anyhow!("bad wss link {url}: {e}"))?;
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("empty host in {url}"))?;
    let host = if raw_host.contains(':') && !raw_host.starts_with('[') {
        format!("[{raw_host}]")
    } else {
        raw_host.to_owned()
    };
    let port = parsed.port().unwrap_or(443);
    let mut path = if parsed.path().is_empty() {
        "/".to_owned()
    } else {
        parsed.path().to_owned()
    };
    if let Some(query) = parsed.query() {
        path.push('?');
        path.push_str(query);
    }
    Ok((host, port, path))
}

type WsConn = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

async fn ws_send(ws: &mut WsConn, msg: WsMessage) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(10), ws.send(msg))
        .await
        .map_err(|_| anyhow!("websocket send timed out"))??;
    Ok(())
}

async fn ws_close(ws: &mut WsConn) {
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
}

/// Extracts a `code` from a framed auth reply, supporting compressed and nested packets.
fn auth_reply_code(bytes: &[u8]) -> Option<i64> {
    let mut code = None;
    for_each_json(bytes, |doc| {
        if let Ok(v) = serde_json::from_str::<Value>(doc) {
            if let Some(c) = v.get("code").and_then(Value::as_i64) {
                code = Some(c);
            }
        }
        true
    });
    if code.is_some() {
        return code;
    }
    // Some auth replies may use an opcode outside the event range; fall back to a raw packet.
    let (_, body) = next_packet(bytes)?;
    let v: Value = serde_json::from_str(std::str::from_utf8(body).ok()?).ok()?;
    v.get("code").and_then(Value::as_i64)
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
        let connect_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut connect = Box::pin(tokio_tungstenite::connect_async(req));
        let connected = loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let rem = connect_deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                last_err = "connect timed out".into();
                break None;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                res = tokio::time::timeout(rem, &mut connect) => {
                    break match res {
                        Ok(inner) => Some(inner),
                        Err(_) => {
                            last_err = "connect timed out".into();
                            None
                        }
                    };
                }
            }
        };
        match connected {
            Some(Ok((mut ws, _))) => {
                let auth = put_header(0, 7, session.auth_body.as_bytes(), 1);
                if let Err(e) = ws_send(&mut ws, WsMessage::Binary(auth.into())).await {
                    last_err = e.to_string();
                    continue;
                }
                let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                let mut authed = false;
                while !authed {
                    if stop.load(Ordering::Relaxed) {
                        ws_close(&mut ws).await;
                        return Ok(());
                    }
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if rem.is_zero() {
                        last_err = "auth timed out".into();
                        break;
                    }
                    let next = tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(200)) => continue,
                        r = tokio::time::timeout(rem, ws.next()) => r,
                    };
                    match next {
                        Ok(Some(Ok(WsMessage::Binary(bytes)))) => {
                            if let Some(code) = auth_reply_code(&bytes) {
                                if code == 0 {
                                    authed = true;
                                } else {
                                    last_err = format!("auth rejected (code {code})");
                                    break;
                                }
                            }
                        }
                        Ok(Some(Ok(WsMessage::Ping(p)))) => {
                            let _ = ws_send(&mut ws, WsMessage::Pong(p)).await;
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
            Some(Err(e)) => last_err = e.to_string(),
            None => {}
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
    let mut last_rx = tokio::time::Instant::now();
    const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
    loop {
        if stop.load(Ordering::Relaxed) {
            ws_close(&mut ws).await;
            return Ok(());
        }
        let idle = tokio::time::Instant::now().saturating_duration_since(last_rx);
        if idle >= IDLE_TIMEOUT {
            ws_close(&mut ws).await;
            bail!("official websocket idle timeout (no data for 90s)");
        }
        let idle_left = IDLE_TIMEOUT.saturating_sub(idle);
        tokio::select! {
            _ = ws_hb.tick() => {
                let pkt = put_header(0, 2, b"", 1);
                ws_send(&mut ws, WsMessage::Binary(pkt.into())).await?;
            }
            _ = app_hb.tick() => {
                let gid = session.game_id.clone();
                let ak = cfg.access_key_id.clone();
                let sk = cfg.access_key_secret.clone();
                let pid = cfg.project_id;
                let ua = cfg.ua.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let mut c = OfficialConfig::new(&ak, &sk, pid, "");
                    c.ua = ua;
                    c.heartbeat(&gid)
                })
                .await;
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Err(anyhow!("official heartbeat failed: {e}")),
                    Err(e) => return Err(anyhow!("official heartbeat task: {e}")),
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                if stop.load(Ordering::Relaxed) {
                    ws_close(&mut ws).await;
                    return Ok(());
                }
            }
            incoming = tokio::time::timeout(idle_left, ws.next()) => {
                let incoming = match incoming {
                    Err(_) => {
                        ws_close(&mut ws).await;
                        bail!("official websocket idle timeout (no data for 90s)");
                    }
                    Ok(v) => v,
                };
                last_rx = tokio::time::Instant::now();
                match incoming {
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        for_each_json(&bytes, |doc| {
                            handle_official_doc(doc, tx, stop);
                            true
                        });
                    }
                    Some(Ok(WsMessage::Text(t))) => handle_official_doc(t.as_str(), tx, stop),
                    Some(Ok(WsMessage::Ping(p))) => {
                        ws_send(&mut ws, WsMessage::Pong(p)).await?;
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
    expected_room: Option<i64>,
    verbose: bool,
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
        let ak = access_key_id.clone();
        let sk = access_key_secret.clone();
        let pid = project_id;
        let code = identity_code.clone();
        let started = match tokio::task::spawn_blocking(move || {
            let c = OfficialConfig::new(&ak, &sk, pid, &code);
            c.start()
        })
        .await
        {
            Ok(res) => res,
            Err(e) => Err(anyhow!("official start task: {e}")),
        };
        match started {
            Ok(session) => {
                if verbose {
                    if let Some(expected) = expected_room {
                        if session.room_id > 0 && expected != session.room_id {
                            eprintln!(
                                "[source] warning: configured room {expected} differs from start room {}",
                                session.room_id
                            );
                        }
                    }
                }
                let gid = session.game_id.clone();
                let result = official_ws_session(&cfg, &session, &tx, &stop, &room_id).await;
                // Always close the game session on the platform.
                let ak = cfg.access_key_id.clone();
                let sk = cfg.access_key_secret.clone();
                let pid = cfg.project_id;
                let ua = cfg.ua.clone();
                let gid_end = gid.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let mut c = OfficialConfig::new(&ak, &sk, pid, "");
                    c.ua = ua;
                    c.end(&gid_end);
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn signature_matches_known_vector() {
        assert_eq!(
            signature(
                "test-secret",
                "test-ak",
                "d41d8cd98f00b204e9800998ecf8427e",
                "nonce-1",
                "1700000000"
            ),
            "1f76b2a26f306bf85c3df66bc35b8f93a5a1f5fe55af220b5ad1360e752e507f"
        );
    }

    #[test]
    fn wss_url_brackets_ipv6_hosts() {
        let (host, port, path) = parse_wss_url("wss://[::1]:443/sub?x=1").unwrap();
        assert_eq!(host, "[::1]");
        assert_eq!(port, 443);
        assert_eq!(path, "/sub?x=1");
        assert!(format!("wss://{host}:{port}{path}").into_client_request().is_ok());
    }

    #[test]
    fn auth_reply_code_reads_plain_and_compressed_packets() {
        let plain = put_header(0, 8, br#"{"code":0}"#, 1);
        assert_eq!(auth_reply_code(&plain), Some(0));

        use flate2::Compression;
        use flate2::write::ZlibEncoder;
        use std::io::Write;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(br#"{"code":4001}"#).unwrap();
        let compressed = enc.finish().unwrap();
        let framed = put_header(2, 8, &compressed, 1);
        assert_eq!(auth_reply_code(&framed), Some(4001));
    }

    #[test]
    fn official_guard_level_and_timestamp_edges() {
        let dm = json!({
            "cmd": "LIVE_OPEN_PLATFORM_DM",
            "data": {
                "uname": "提督",
                "msg": "hi",
                "guard_level": 1,
                "timestamp": u64::MAX
            }
        });
        let msg = parse_official_message(&dm).unwrap();
        assert_eq!(msg.user_type, UserType::Member);
        assert_eq!(msg.ts_ms, i64::MAX);

        let sc = json!({
            "cmd": "LIVE_OPEN_PLATFORM_SUPER_CHAT",
            "data": {
                "uname": "u",
                "message": "m",
                "start_time": 1,
                "end_time": i64::MAX,
                "rmb": 30
            }
        });
        let sc = parse_official_message(&sc).unwrap();
        assert!(sc.duration_ms > 0);
        assert_eq!(sc.ts_ms, 1000);
    }
}
