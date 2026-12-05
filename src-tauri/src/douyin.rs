//! 抖音直播弹幕：房间解析、X-Bogus 签名、网关轮换、心跳/ack、断线重连。

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use flate2::read::GzDecoder;
use futures_util::{SinkExt, StreamExt};
use prost::Message as ProstMessage;
use rand::Rng;
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::handlers;
use crate::proto::{ChatMessage, GiftMessage, LikeMessage, PushFrame, Response as DyResponse, User};
use crate::sign::{md5_hex, sign_quick};
use crate::state::{AppState, FmsEvent};

pub const FALLBACK_HOSTS: [&str; 4] = [
    "webcast100-ws-web-hl.douyin.com",
    "webcast5-ws-web-lf.douyin.com",
    "webcast100-ws-web-lf.douyin.com",
    "webcast5-ws-web-hl.douyin.com",
];

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

pub struct Running {
    pub room_id: String,
    pub host: String,
    pub task: JoinHandle<()>,
}

pub fn status(state: &AppState) -> Value {
    match state.douyin.lock().unwrap().as_ref() {
        Some(r) => json!({ "running": true, "roomId": r.room_id, "host": r.host, "connected": true }),
        None => json!({ "running": false, "roomId": Value::Null, "host": Value::Null, "connected": false }),
    }
}

pub fn stop(state: &AppState) -> Value {
    if let Some(r) = state.douyin.lock().unwrap().take() {
        r.task.abort();
    }
    json!({ "ok": true })
}

pub async fn start(state: Arc<AppState>, room_input: String, host_option: Option<String>, cookie_option: Option<String>) -> Value {
    if state.douyin.lock().unwrap().is_some() {
        return json!({ "ok": false, "error": "抖音连接已在运行" });
    }

    let mut cookie = cookie_option.unwrap_or_default().trim().to_string();
    if cookie.is_empty() {
        cookie = fetch_ttwid().await.unwrap_or_default();
    }

    let room = normalize_room_input(&room_input);
    if room.is_empty() {
        return json!({ "ok": false, "error": "请填写抖音直播间号或直播间链接" });
    }

    let mut target_id = room.clone();
    let mut title = String::new();
    let mut resolved = false;
    if room.chars().count() < 15 {
        match resolve_room_id(&room, &cookie).await {
            Ok(info) => {
                if let Some(status) = info.status {
                    if status != 2 {
                        return json!({ "ok": false, "error": format!("直播间 {room} 当前未开播（状态 {status}），开播后再连接。") });
                    }
                }
                target_id = info.id_str;
                title = info.title;
                resolved = true;
            }
            Err(err) => {
                return json!({ "ok": false, "error": format!("无法解析直播间 {room}：{err}\n请确认直播间已开播，或直接填写直播间页面地址。") });
            }
        }
    }

    let mut hosts: Vec<String> = Vec::new();
    for host in host_option.into_iter().chain(FALLBACK_HOSTS.iter().map(|h| h.to_string())) {
        let host = host.trim().to_string();
        if !host.is_empty() && !hosts.contains(&host) {
            hosts.push(host);
        }
    }

    let mut failures: Vec<String> = Vec::new();
    for host in hosts {
        match connect_ws(&host, &target_id, &cookie).await {
            Ok(ws) => {
                let task = tokio::spawn(listen_loop(state.clone(), ws, host.clone(), target_id.clone(), cookie.clone()));
                *state.douyin.lock().unwrap() = Some(Running { room_id: target_id.clone(), host: host.clone(), task });
                return json!({ "ok": true, "roomId": target_id, "host": host, "resolved": resolved, "title": title });
            }
            Err(err) => failures.push(format!("{host}：{err}")),
        }
    }

    let all_502 = failures.iter().all(|f| f.contains("502"));
    let mut lines = vec![
        if resolved { format!("房间 id_str：{target_id}") } else { format!("房间号：{room}") },
        "所有弹幕网关都连接失败：".to_string(),
    ];
    lines.extend(failures);
    lines.push(String::new());
    lines.push(if all_502 {
        "所有网关都返回 502，通常是被代理/VPN 拦截了 wss，或本机网络无法访问抖音弹幕服务。请关闭代理后重试。".to_string()
    } else {
        "请确认直播间正在开播，并检查网络是否可正常打开 live.douyin.com。".to_string()
    });
    json!({ "ok": false, "error": lines.join("\n") })
}

/// 接受「直播间链接 / 短号 / id_str」，统一成纯数字
pub fn normalize_room_input(input: &str) -> String {
    let raw = input.trim();
    if raw.is_empty() {
        return String::new();
    }
    if let Some(rest) = strip_live_url(raw) {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return digits;
        }
    }
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { raw.to_string() } else { digits }
}

fn strip_live_url(raw: &str) -> Option<&str> {
    const NEEDLE: &str = "live.douyin.com/";
    let mut i = 0;
    while i + NEEDLE.len() <= raw.len() {
        if raw.is_char_boundary(i) && raw[i..].len() >= NEEDLE.len() && raw[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            return Some(&raw[i + NEEDLE.len()..]);
        }
        i += 1;
    }
    None
}

struct RoomInfo {
    id_str: String,
    status: Option<u64>,
    title: String,
}

async fn fetch_ttwid() -> Result<String> {
    let response = reqwest::Client::builder()
        .user_agent(UA)
        .timeout(Duration::from_secs(10))
        .build()?
        .get("https://live.douyin.com/")
        .header("Referer", "https://live.douyin.com/")
        .send()
        .await?;
    for value in response.headers().get_all("set-cookie") {
        let text = value.to_str().unwrap_or("");
        for piece in text.split(',') {
            let cookie = piece.split(';').next().unwrap_or("").trim();
            if cookie.starts_with("ttwid=") {
                return Ok(cookie.to_string());
            }
        }
    }
    Ok(String::new())
}

async fn resolve_room_id(web_rid: &str, cookie: &str) -> Result<RoomInfo> {
    let params = [
        ("aid", "6383"),
        ("app_name", "douyin_web"),
        ("live_id", "1"),
        ("device_platform", "web"),
        ("language", "zh-CN"),
        ("enter_from", "web_live"),
        ("cookie_enabled", "true"),
        ("browser_language", "zh-CN"),
        ("browser_platform", "Win32"),
        ("browser_name", "Chrome"),
        ("browser_version", "134.0.0.0"),
        ("web_rid", web_rid),
    ];
    let response = reqwest::Client::builder()
        .user_agent(UA)
        .timeout(Duration::from_secs(10))
        .build()?
        .get("https://live.douyin.com/webcast/room/web/enter/")
        .query(&params)
        .header("Referer", format!("https://live.douyin.com/{web_rid}"))
        .header("Cookie", cookie)
        .send()
        .await?;
    let code = response.status();
    let text = response.text().await?;
    let json: Value = serde_json::from_str(&text).map_err(|_| anyhow!("房间信息接口返回非 JSON（HTTP {code}）"))?;
    let room = &json["data"]["data"][0];
    let id_str = room["id_str"].as_str().unwrap_or("").to_string();
    if id_str.is_empty() {
        bail!("未解析到 id_str（HTTP {code}）");
    }
    Ok(RoomInfo { id_str, status: room["status"].as_u64(), title: room["title"].as_str().unwrap_or("").to_string() })
}

async fn connect_ws(host: &str, room_id: &str, cookie: &str) -> std::result::Result<Ws, String> {
    let user_unique_id: u64 = rand::thread_rng().gen_range(7_300_000_000_000_000_000u64..7_999_999_999_999_999_999u64);
    let stub_input = format!(
        "live_id=1,aid=6383,version_code=180800,webcast_sdk_version=1.0.15,room_id={room_id},sub_room_id=,sub_channel_id=,did_rule=3,user_unique_id={user_unique_id},device_platform=web,device_type=,ac=,identity=audience"
    );
    let signature = sign_quick(&md5_hex(&stub_input));

    let query = [
        ("app_name", "douyin_web".to_string()),
        ("room_id", room_id.to_string()),
        ("compress", "gzip".to_string()),
        ("version_code", "180800".to_string()),
        ("webcast_sdk_version", "1.0.15".to_string()),
        ("update_version_code", "1.0.15".to_string()),
        ("live_id", "1".to_string()),
        ("did_rule", "3".to_string()),
        ("user_unique_id", user_unique_id.to_string()),
        ("identity", "audience".to_string()),
        ("signature", signature),
        ("device_platform", "web".to_string()),
        ("cookie_enabled", "true".to_string()),
        ("screen_width", "1920".to_string()),
        ("screen_height", "1080".to_string()),
        ("browser_language", "zh-CN".to_string()),
        ("browser_platform", "Win32".to_string()),
        ("browser_name", "Mozilla".to_string()),
        ("browser_version", UA.to_string()),
        ("browser_online", "true".to_string()),
        ("tz_name", "Etc/GMT-8".to_string()),
        ("host", "https://live.douyin.com".to_string()),
        ("aid", "6383".to_string()),
        ("endpoint", "live_pc".to_string()),
        ("support_wrds", "1".to_string()),
        ("im_path", "/webcast/im/fetch/".to_string()),
        ("need_persist_msg_count", "15".to_string()),
        ("heartbeatDuration", "0".to_string()),
    ];
    let query_string = query.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect::<Vec<_>>().join("&");
    let url = format!("wss://{host}/webcast/im/push/v2/?{query_string}");

    let mut request = url.into_client_request().map_err(|e| format!("构建请求失败：{e}"))?;
    {
        let headers = request.headers_mut();
        headers.insert("Cookie", HeaderValue::from_str(cookie).map_err(|e| format!("Cookie 无效：{e}"))?);
        headers.insert("User-Agent", HeaderValue::from_static(UA));
        headers.insert("Origin", HeaderValue::from_static("https://live.douyin.com"));
        headers.insert("Referer", HeaderValue::from_static("https://live.douyin.com/"));
    }

    match tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(request)).await {
        Ok(Ok((ws, response))) => {
            let status = response.status();
            if status != 101 {
                return Err(format!("HTTP {status}"));
            }
            Ok(ws)
        }
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err("连接超时（15 秒无响应）".to_string()),
    }
}

async fn listen_loop(state: Arc<AppState>, mut ws: Ws, host: String, room_id: String, cookie: String) {
    loop {
        let reason = match run_session(&state, &mut ws).await {
            Ok(()) => "连接已关闭".to_string(),
            Err(err) => err,
        };
        let mut last_error = reason;
        let mut reconnected = false;
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_secs(10)).await;
            match connect_ws(&host, &room_id, &cookie).await {
                Ok(next) => {
                    ws = next;
                    reconnected = true;
                    break;
                }
                Err(err) => last_error = err,
            }
        }
        if !reconnected {
            state.push_event(FmsEvent::new("system", format!("抖音连接错误：{last_error}")));
            *state.douyin.lock().unwrap() = None;
            return;
        }
    }
}

async fn run_session(state: &Arc<AppState>, ws: &mut Ws) -> std::result::Result<(), String> {
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_message = Instant::now();
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if last_message.elapsed() > Duration::from_secs(100) {
                    return Err("100 秒未收到消息".to_string());
                }
                ws.send(WsMessage::Text(":\u{2}hb".into())).await.map_err(|e| format!("心跳发送失败：{e}"))?;
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Binary(data))) => {
                        last_message = Instant::now();
                        handle_frame(state, ws, &data).await?;
                    }
                    Some(Ok(WsMessage::Ping(payload))) => { let _ = ws.send(WsMessage::Pong(payload)).await; }
                    Some(Ok(WsMessage::Close(_))) => return Err("连接被服务器关闭".to_string()),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(format!("WebSocket 错误：{e}")),
                    None => return Err("连接已关闭".to_string()),
                }
            }
        }
    }
}

async fn handle_frame(state: &Arc<AppState>, ws: &mut Ws, data: &[u8]) -> std::result::Result<(), String> {
    let frame = PushFrame::decode(data).map_err(|e| format!("PushFrame 解码失败：{e}"))?;
    if frame.payload.is_empty() {
        return Ok(());
    }
    let mut decoder = GzDecoder::new(&frame.payload[..]);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).map_err(|e| format!("gzip 解压失败：{e}"))?;
    let response = DyResponse::decode(&raw[..]).map_err(|e| format!("Response 解码失败：{e}"))?;

    if response.need_ack {
        let ack = PushFrame { log_id: frame.log_id, payload_type: response.internal_ext.clone(), ..Default::default() };
        ws.send(WsMessage::Binary(ack.encode_to_vec().into())).await.map_err(|e| format!("回写 ack 失败：{e}"))?;
    }

    for message in &response.messages_list {
        match message.method.as_str() {
            "WebcastChatMessage" => {
                let Ok(chat) = ChatMessage::decode(&message.payload[..]) else { continue };
                let (viewer_id, display_name) = user_labels(&chat.user);
                let text = chat.content.clone();
                let state = state.clone();
                tokio::spawn(async move { handlers::handle_comment(&state, &viewer_id, &display_name, &text).await; });
            }
            "WebcastGiftMessage" => {
                let Ok(gift) = GiftMessage::decode(&message.payload[..]) else { continue };
                let (viewer_id, display_name) = user_labels(&gift.user);
                let gift_id = if gift.gift_id != 0 {
                    gift.gift_id.to_string()
                } else {
                    gift.gift.as_ref().map(|g| g.id.to_string()).filter(|id| id != "0").unwrap_or_default()
                };
                let gift_name = gift.gift.as_ref().map(|g| g.name.clone()).unwrap_or_default();
                let repeat = if gift.repeat_count > 0 { gift.repeat_count } else { 1 };
                let msg_id = gift.common.as_ref().map(|c| c.msg_id).unwrap_or(0);
                let event_id = if gift.group_id != 0 {
                    format!("{}:{}", gift.group_id, repeat)
                } else if msg_id != 0 {
                    msg_id.to_string()
                } else {
                    format!("{viewer_id}-{gift_id}-{repeat}")
                };
                let state = state.clone();
                tokio::spawn(async move {
                    handlers::handle_gift(&state, &viewer_id, &display_name, &gift_id, &gift_name, &event_id).await;
                });
            }
            "WebcastLikeMessage" => {
                let Ok(like) = LikeMessage::decode(&message.payload[..]) else { continue };
                let (viewer_id, display_name) = user_labels(&like.user);
                let count = if like.count > 0 { like.count } else if like.total > 0 { like.total } else { 1 };
                handlers::handle_like(state, &viewer_id, &display_name, count);
            }
            _ => {}
        }
    }
    Ok(())
}

fn user_labels(user: &Option<User>) -> (String, String) {
    let viewer_id = user
        .as_ref()
        .map(|u| u.id.to_string())
        .filter(|id| id != "0")
        .or_else(|| user.as_ref().map(|u| u.short_id.to_string()).filter(|id| id != "0"))
        .unwrap_or_else(|| "unknown".to_string());
    let display_name = user
        .as_ref()
        .map(|u| u.nick_name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| viewer_id.clone());
    (viewer_id, display_name)
}
