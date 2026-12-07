//! 所有 Tauri 命令。前端通过 `window.__TAURI__.core.invoke(cmd, args)` 调用。

use std::sync::atomic::Ordering;

use rand::Rng;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::link::process;
use crate::live::{self, GiftPayload};
use crate::state::{AppState, FmsEvent, EVENT_VIEW_LIMIT};
use crate::link::douyin;
use crate::shell;
use crate::world::catalog as actions;

fn opt(v: Option<String>) -> String {
    v.unwrap_or_default().trim().to_string()
}

fn random_suffix() -> String {
    let value: u32 = rand::thread_rng().gen_range(0..1_679_616);
    format!("{value:06}")
}

// ═══════════════════════════════════════════════════════════════
// 窗口控制
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub fn win_minimize(window: tauri::Window) {
    let _ = window.minimize();
}

#[tauri::command]
pub fn win_toggle_maximize(window: tauri::Window) -> Result<(), String> {
    let ok = !window.is_maximized().unwrap_or(false);
    if ok { window.maximize().map_err(|e| e.to_string())?; } else { window.unmaximize().map_err(|e| e.to_string())?; }
    Ok(())
}

#[tauri::command]
pub fn win_close(window: tauri::Window) {
    // 主窗口隐藏到托盘，服务继续运行
    let _ = window.hide();
}

#[tauri::command]
pub fn win_start_drag(window: tauri::Window) -> Result<(), String> {
    window.start_dragging().map_err(|e| e.to_string())
}

/// 互动面板 / 礼物说明拖动底边或右下角时调整窗口尺寸
#[tauri::command]
pub fn win_set_size(window: tauri::Window, width: f64, height: f64) -> Result<(), String> {
    let width = width.clamp(260.0, 900.0);
    let height = height.clamp(260.0, 1800.0);
    window
        .set_size(tauri::LogicalSize::new(width, height))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn overlay_open(app: AppHandle) -> Result<(), String> {
    crate::app::open_overlay(&app)
}

#[tauri::command]
pub async fn overlay_close(app: AppHandle) {
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.close();
    }
}

#[tauri::command]
pub async fn subtitle_open(app: AppHandle) -> Result<(), String> {
    crate::app::open_subtitle(&app)
}

#[tauri::command]
pub async fn subtitle_close(app: AppHandle) {
    if let Some(w) = app.get_webview_window("subtitle") {
        let _ = w.close();
    }
}

#[tauri::command]
pub async fn gifts_open(app: AppHandle) -> Result<(), String> {
    crate::app::open_gifts(&app)
}

#[tauri::command]
pub async fn gifts_close(app: AppHandle) {
    if let Some(w) = app.get_webview_window("gifts") {
        let _ = w.close();
    }
}

#[tauri::command]
pub async fn board_open(app: AppHandle) -> Result<(), String> {
    crate::app::open_board(&app)
}

#[tauri::command]
pub async fn board_close(app: AppHandle) {
    if let Some(w) = app.get_webview_window("board") {
        let _ = w.close();
    }
}

// ═══════════════════════════════════════════════════════════════
// 状态
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_state(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let config = state.config_snapshot();
    let connected = state.connected.load(Ordering::SeqCst);

    let mut nations = Vec::new();
    let mut nations_error: Option<String> = None;
    if connected {
        match state.game.list_nations(false).await {
            Ok(list) => nations = list,
            Err(err) => nations_error = Some(err),
        }
    }

    let events: Vec<FmsEvent> = {
        let events = state.events.lock().unwrap();
        let skip = events.len().saturating_sub(EVENT_VIEW_LIMIT);
        events.iter().skip(skip).cloned().collect()
    };
    let memberships = state.membership.lock().unwrap().list();
    let viewer_stats = state.viewer_stats();
    let likes_total = state.likes.lock().unwrap().total;
    let (live_started_at, gift_count) = {
        let live = state.live.lock().unwrap();
        (live.started_at, live.gift_count)
    };
    let generation = state.generation.lock().unwrap().clone();
    let narrator = {
        let rt = state.narrator.lock().unwrap();
        json!({ "speaking": rt.speaking, "error": rt.last_error, "items": rt.view() })
    };
    let tts = crate::show::tts::view(&state);
    let runner = state.inner().clone();
    let game_running = tokio::task::spawn_blocking(move || runner.game_running_cached())
        .await
        .unwrap_or(false);

    Ok(json!({
        "version": state.version,
        "connected": connected,
        "debugPort": config.debug_port,
        "gameRunning": game_running,
        "generation": generation,
        "nations": nations,
        "nationsError": nations_error,
        "memberships": memberships,
        "viewerStats": viewer_stats,
        "likes": { "total": likes_total },
        "likeReward": state.like_reward_view(),
        "live": { "startedAt": live_started_at, "giftCount": gift_count },
        "online": state.online_count(),
        "queue": { "pending": state.queue.pending() },
        "giftRules": config.gift_rules,
        "douyin": douyin::status(&state),
        "narrator": narrator,
        "tts": tts,
        "events": events,
    }))
}

// ═══════════════════════════════════════════════════════════════
// 评论 / 礼物 / 点赞
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_comment(
    state: State<'_, std::sync::Arc<AppState>>,
    viewer_id: Option<String>,
    display_name: Option<String>,
    text: Option<String>,
) -> Result<Value, String> {
    let state = state.inner().clone();
    let viewer = {
        let v = opt(viewer_id);
        if v.is_empty() { "mock-user".to_string() } else { v }
    };
    let name = {
        let n = opt(display_name);
        if n.is_empty() { "观众".to_string() } else { n }
    };
    Ok(live::handle_comment(&state, &viewer, &name, &opt(text)).await)
}

#[tauri::command]
pub async fn api_gift(
    state: State<'_, std::sync::Arc<AppState>>,
    viewer_id: Option<String>,
    display_name: Option<String>,
    gift_id: Option<String>,
    gift_name: Option<String>,
    event_id: Option<String>,
) -> Result<Value, String> {
    let state = state.inner().clone();
    let viewer = {
        let v = opt(viewer_id);
        if v.is_empty() { "mock-user".to_string() } else { v }
    };
    let name = {
        let n = opt(display_name);
        if n.is_empty() { "观众".to_string() } else { n }
    };
    let event = {
        let e = opt(event_id);
        if e.is_empty() {
            format!("mock-{}-{}", crate::state::now_ms(), random_suffix())
        } else {
            e
        }
    };
    Ok(live::handle_gift(&state, &viewer, &name, &opt(gift_id), &opt(gift_name), &event, 1).await)
}

#[tauri::command]
pub async fn api_action_test(
    state: State<'_, std::sync::Arc<AppState>>,
    action: Option<String>,
    display_name: Option<String>,
    viewer_id: Option<String>,
) -> Result<Value, String> {
    let act = opt(action);
    if !actions::is_valid(&act) {
        return Ok(json!({ "ok": false, "error": "未知动作" }));
    }
    let who = {
        let n = opt(display_name);
        if n.is_empty() { "测试观众".to_string() } else { n }
    };
    let viewer = {
        let v = opt(viewer_id);
        if v.is_empty() { "mock-user".to_string() } else { v }
    };
    let payload = GiftPayload {
        viewer_id: viewer,
        display_name: who,
        gift_id: format!("test:{act}"),
        gift_name: String::new(),
        event_id: format!("test-{}-{}", crate::state::now_ms(), random_suffix()),
        combo: 1,
    };
    let st = state.inner().clone();
    let runner = st.clone();
    let result = st
        .queue
        .push(move || async move { live::execute_gift(&runner, payload, Some(act), true).await })
        .await;
    Ok(result)
}

#[tauri::command]
pub async fn api_like(
    state: State<'_, std::sync::Arc<AppState>>,
    viewer_id: Option<String>,
    display_name: Option<String>,
    count: Option<f64>,
) -> Result<Value, String> {
    let n = count
        .filter(|v| v.is_finite() && *v >= 1.0)
        .map(|v| v.min(1_000_000.0) as u64)
        .unwrap_or(1);
    let viewer = {
        let v = opt(viewer_id);
        if v.is_empty() { "mock-user".to_string() } else { v }
    };
    let name = {
        let n = opt(display_name);
        if n.is_empty() { "观众".to_string() } else { n }
    };
    let total = live::handle_like(&state.inner().clone(), &viewer, &name, n);
    Ok(json!({ "ok": true, "total": total }))
}

#[tauri::command]
pub async fn api_like_reward(
    state: State<'_, std::sync::Arc<AppState>>,
    threshold: Option<f64>,
    cooldown_seconds: Option<f64>,
) -> Result<Value, String> {
    let threshold = threshold
        .filter(|v| v.is_finite())
        .map(|v| v.floor() as i64)
        .filter(|v| (1..=100_000).contains(v))
        .ok_or_else(|| "点赞数需在 1–100000 之间".to_string())?;
    let cooldown = cooldown_seconds
        .filter(|v| v.is_finite())
        .map(|v| v.floor() as i64)
        .filter(|v| (0..=3600).contains(v))
        .ok_or_else(|| "冷却秒数需在 0–3600 之间（0 表示不限制）".to_string())?;

    let snapshot = {
        let mut cfg = state.config.lock().unwrap();
        // 保留用户已配的跳档表，这里只改基础阈值与冷却
        let ladder = cfg.like_reward.ladder.clone();
        cfg.like_reward =
            crate::state::LikeRewardConfig { threshold, cooldown_seconds: cooldown, ladder };
        cfg.clone()
    };
    state.save_config(&snapshot);
    state.push_event(FmsEvent::new(
        "system",
        format!("点赞奖励已更新：基础阈值 {threshold} 赞、冷却 {cooldown} 秒（按跳档表发兵）"),
    ));
    Ok(json!({ "ok": true, "likeReward": state.like_reward_view() }))
}

// ═══════════════════════════════════════════════════════════════
// 游戏 / 变更
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_game_launch(
    state: State<'_, std::sync::Arc<AppState>>,
    restart: Option<bool>,
) -> Result<Value, String> {
    let cfg = state.config_snapshot();
    let restart = restart.unwrap_or(false);
    let running = process::game_running();
    if running && restart {
        state.push_event(FmsEvent::new("system", "正在关闭游戏以启用调试端口…"));
    }
    state.push_event(FmsEvent::new("system", "正在等待游戏调试端口…"));
    match process::launch_game(&cfg.game_exe, cfg.debug_port, restart).await {
        Ok(()) => {
            state.game.bridge.disconnect().await;
            state.connected.store(false, Ordering::SeqCst);
            let connected = live::ensure_connected(&state.inner().clone()).await;
            Ok(json!({ "ok": true, "connected": connected }))
        }
        Err(err) => {
            state.push_event(FmsEvent::new("system", format!("启动游戏失败：{err}")));
            Ok(json!({ "ok": false, "needRestart": running && !restart, "error": err }))
        }
    }
}

#[tauri::command]
pub async fn api_changes(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let changes: Vec<_> = state.changes.lock().unwrap().iter().cloned().collect();
    Ok(json!({ "changes": changes }))
}

#[tauri::command]
pub async fn api_reconnect(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    state.game.bridge.disconnect().await;
    state.connected.store(false, Ordering::SeqCst);
    let connected = live::ensure_connected(&state.inner().clone()).await;
    Ok(json!({ "ok": connected, "connected": connected }))
}

// ═══════════════════════════════════════════════════════════════
// 地图
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_maps(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let st = state.inner().clone();
    if !live::ensure_connected(&st).await {
        return Ok(json!({ "ok": false, "error": "未连接游戏" }));
    }
    match st.game.list_maps().await {
        Ok(maps) => Ok(json!({ "ok": true, "maps": maps })),
        Err(err) => Ok(json!({ "ok": false, "error": err })),
    }
}

#[tauri::command]
pub async fn api_map_load(
    state: State<'_, std::sync::Arc<AppState>>,
    name: Option<String>,
) -> Result<Value, String> {
    let name = opt(name);
    if name.is_empty() {
        return Ok(json!({ "ok": false, "error": "请选择要加载的存档" }));
    }
    let st = state.inner().clone();
    if !live::ensure_connected(&st).await {
        return Ok(json!({ "ok": false, "error": "未连接游戏" }));
    }
    let result = st.game.load_map(&name).await;
    // 加载后立即同步世界代号：若发生切换会自动清空观众归属并提示重新加入
    live::sync_generation(&st).await;
    if result.get("ok") == Some(&Value::Bool(true)) {
        st.push_event(FmsEvent::new("system", format!("已加载地图：{name}")));
    } else {
        let err = result
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("加载失败");
        st.push_event(FmsEvent::new("system", format!("加载地图失败：{err}")).with_ok(false));
    }
    Ok(result)
}

// ═══════════════════════════════════════════════════════════════
// 礼物规则
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_gifts(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let config = state.config_snapshot();
    let names = state.gift_names.lock().unwrap().as_map();
    let seen = state.seen_gifts_view(&config.gift_rules);
    Ok(json!({
        "rules": config.gift_rules,
        "actions": actions::actions_map(),
        "audienceActions": actions::audience_map(),
        "hostOnly": actions::host_only_list(),
        "actionDetails": actions::details_map(),
        "names": names,
        "seen": seen,
    }))
}

#[tauri::command]
pub async fn api_gifts_set(
    state: State<'_, std::sync::Arc<AppState>>,
    gift_id: Option<String>,
    action: Option<String>,
) -> Result<Value, String> {
    let gid = opt(gift_id);
    let act = opt(action);
    if gid.is_empty() {
        return Ok(json!({ "ok": false, "error": "礼物 ID 不能为空" }));
    }
    let Some(desc) = actions::label(&act) else {
        return Ok(json!({ "ok": false, "error": "未知动作" }));
    };
    let snapshot = {
        let mut cfg = state.config.lock().unwrap();
        cfg.gift_rules.insert(gid.clone(), Value::String(act.clone()));
        cfg.clone()
    };
    state.save_config(&snapshot);
    state.remove_seen_gift(&gid);
    state.push_event(FmsEvent::new("system", format!("已设置礼物 {gid} → {desc}")));
    Ok(json!({ "ok": true, "rules": snapshot.gift_rules }))
}

#[tauri::command]
pub async fn api_gifts_remove(
    state: State<'_, std::sync::Arc<AppState>>,
    gift_id: Option<String>,
) -> Result<Value, String> {
    let gid = opt(gift_id);
    let removed = {
        let mut cfg = state.config.lock().unwrap();
        cfg.gift_rules.remove(&gid).is_some()
    };
    let snapshot = state.config_snapshot();
    if removed {
        state.save_config(&snapshot);
        state.push_event(FmsEvent::new("system", format!("已移除礼物配置 {gid}")));
    }
    Ok(json!({ "ok": true, "rules": snapshot.gift_rules }))
}

// ═══════════════════════════════════════════════════════════════
// 抖音
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_douyin_start(
    state: State<'_, std::sync::Arc<AppState>>,
    room_id: Option<String>,
    host: Option<String>,
    cookie: Option<String>,
) -> Result<Value, String> {
    let state = state.inner().clone();
    let cfg = state.config_snapshot();
    let room = {
        let input = opt(room_id);
        if input.is_empty() { cfg.douyin.room_id.clone() } else { input }
    };
    if room.is_empty() {
        return Ok(json!({ "ok": false, "error": "请填写抖音直播间号或直播间链接" }));
    }
    let host = host
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .or_else(|| Some(cfg.douyin.host).filter(|h| !h.is_empty()));
    let cookie = cookie
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .or_else(|| Some(cfg.douyin.cookie).filter(|c| !c.is_empty()));
    let cookie_for_save = cookie.clone();
    let host_for_save = host.clone();

    let result = douyin::start(state.clone(), room.clone(), host, cookie).await;
    let ok = result.get("ok") == Some(&Value::Bool(true));
    if ok {
        // 连上就把房间号 / 网关 / cookie 落盘，下次开播不用重填
        let room_saved = result
            .get("roomId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(room.as_str())
            .to_string();
        let host_saved = result
            .get("host")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or(host_for_save)
            .unwrap_or_default();
        let snapshot = {
            let mut cfg = state.config.lock().unwrap();
            cfg.douyin.room_id = room_saved;
            if !host_saved.is_empty() {
                cfg.douyin.host = host_saved;
            }
            if let Some(c) = cookie_for_save {
                cfg.douyin.cookie = c;
            }
            cfg.clone()
        };
        state.save_config(&snapshot);
        let title = result.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let resolved = result.get("resolved").and_then(|v| v.as_bool()).unwrap_or(false);
        let target = result.get("roomId").and_then(|v| v.as_str()).unwrap_or("");
        let gateway = result.get("host").and_then(|v| v.as_str()).unwrap_or("");
        let label = if !title.is_empty() {
            format!("「{title}」")
        } else if resolved {
            format!("直播间 {target}")
        } else {
            format!("直播间 {room}")
        };
        state.push_event(FmsEvent::new("system", format!("已连接抖音{label}（网关 {gateway}）")));
    } else {
        let error = result.get("error").and_then(|v| v.as_str()).unwrap_or("未知错误");
        state.push_event(FmsEvent::new("system", format!("抖音连接失败：{error}")));
    }
    Ok(result)
}

#[tauri::command]
pub async fn api_douyin_stop(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let value = douyin::stop(&state);
    state.push_event(FmsEvent::new("system", "已断开抖音直播间"));
    Ok(value)
}

// ═══════════════════════════════════════════════════════════════
// 系统集成
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_shell(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let cfg = state.config_snapshot();
    Ok(json!({
        "ok": true,
        "autostart": shell::autostart_enabled(),
        "autoStartGame": cfg.auto_start_game,
    }))
}

#[tauri::command]
pub async fn api_shell_set(
    state: State<'_, std::sync::Arc<AppState>>,
    autostart: Option<bool>,
    auto_start_game: Option<bool>,
) -> Result<Value, String> {
    let mut messages: Vec<String> = Vec::new();
    if let Some(enabled) = autostart {
        if let Err(err) = shell::set_autostart(enabled) {
            return Ok(json!({ "ok": false, "error": format!("开机自启设置失败：{err}") }));
        }
        messages.push(
            if enabled { "已开启开机自启" } else { "已关闭开机自启" }.to_string(),
        );
    }
    if let Some(enabled) = auto_start_game {
        let snapshot = {
            let mut cfg = state.config.lock().unwrap();
            cfg.auto_start_game = enabled;
            cfg.clone()
        };
        state.save_config(&snapshot);
        messages.push(
            if enabled { "已开启启动时自动启动游戏" } else { "已关闭启动时自动启动游戏" }
                .to_string(),
        );
    }
    for message in messages {
        state.push_event(FmsEvent::new("system", message));
    }
    Ok(json!({
        "ok": true,
        "autostart": shell::autostart_enabled(),
        "autoStartGame": state.config_snapshot().auto_start_game,
    }))
}

// ═══════════════════════════════════════════════════════════════
// AI 解说
// ═══════════════════════════════════════════════════════════════

fn clamp_num(value: Option<f64>, min: f64, max: f64, label: &str) -> Result<Option<f64>, String> {
    match value {
        None => Ok(None),
        Some(v) if v.is_finite() => Ok(Some(v.clamp(min, max))),
        Some(_) => Err(format!("{label}需要是数字")),
    }
}

#[tauri::command]
pub async fn api_narrator(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let cfg = state.config_snapshot().narrator;
    let (items, speaking, error) = {
        let rt = state.narrator.lock().unwrap();
        (rt.view(), rt.speaking, rt.last_error.clone())
    };
    Ok(json!({
        "ok": true,
        "config": cfg,
        "items": items,
        "speaking": speaking,
        "error": error,
    }))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn api_narrator_set(
    state: State<'_, std::sync::Arc<AppState>>,
    enabled: Option<bool>,
    voice: Option<bool>,
    volume: Option<f64>,
    macro_interval: Option<f64>,
    event_gap: Option<f64>,
    narrate_level: Option<String>,
    narrate_types: Option<Vec<String>>,
    idle_interval: Option<f64>,
    focus_on_event: Option<bool>,
    tts_backend: Option<String>,
    edge_voice: Option<String>,
    tts_fallback: Option<bool>,
    tts_url: Option<String>,
    ref_audio: Option<String>,
    prompt_text: Option<String>,
    prompt_lang: Option<String>,
    text_lang: Option<String>,
    speed: Option<f64>,
    install_dir: Option<String>,
) -> Result<Value, String> {
    let volume = clamp_num(volume, 0.0, 1.0, "音量")?;
    let macro_interval = clamp_num(macro_interval, 0.0, 3600.0, "宏观间隔")?.map(|v| v.round() as u64);
    let event_gap = clamp_num(event_gap, 1.0, 120.0, "快讯间隔")?.map(|v| v.round() as u64);
    let speed = clamp_num(speed, 0.5, 2.0, "语速")?;

    let snapshot = {
        let mut cfg = state.config.lock().unwrap();
        {
            let n = &mut cfg.narrator;
            if let Some(v) = enabled {
                n.enabled = v;
            }
            if let Some(v) = voice {
                n.voice = v;
            }
            if let Some(v) = volume {
                n.volume = v;
            }
            if let Some(v) = macro_interval {
                n.macro_interval = v;
            }
            if let Some(v) = event_gap {
                n.event_gap = v;
            }
            if let Some(v) = speed {
                n.speed = v;
            }
            if let Some(v) = narrate_level {
                let key = v.trim().to_ascii_lowercase();
                if matches!(key.as_str(), "all" | "important" | "major") {
                    n.narrate_level = key;
                }
            }
            if let Some(types) = &narrate_types {
                // 只认白名单里的事件键 + viewer；全空就当「事件一条都不播」，让取消勾选真的生效
                let allowed = crate::show::narrator::default_types();
                let cleaned: Vec<String> = types
                    .iter()
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| allowed.iter().any(|a| a == t))
                    .collect();
                n.narrate_types = cleaned;
            }
            if let Some(v) = idle_interval {
                n.idle_interval = v.round().max(0.0) as u64;
            }
            if let Some(v) = focus_on_event {
                n.focus_on_event = v;
            }
            if let Some(v) = tts_backend {
                let key = v.trim().to_ascii_lowercase();
                if matches!(key.as_str(), "edge" | "sovits" | "system") {
                    n.tts_backend = key;
                }
            }
            if let Some(v) = edge_voice {
                let v = v.trim();
                if !v.is_empty() {
                    n.edge_voice = v.to_string();
                }
            }
            if let Some(v) = tts_fallback {
                n.tts_fallback = v;
            }
            if let Some(v) = tts_url {
                let v = v.trim();
                if !v.is_empty() {
                    n.tts_url = v.to_string();
                }
            }
            if let Some(v) = ref_audio {
                n.ref_audio = v.trim().to_string();
            }
            if let Some(v) = prompt_text {
                n.prompt_text = v.trim().to_string();
            }
            if let Some(v) = prompt_lang {
                let v = v.trim();
                if !v.is_empty() {
                    n.prompt_lang = v.to_string();
                }
            }
            if let Some(v) = text_lang {
                let v = v.trim();
                if !v.is_empty() {
                    n.text_lang = v.to_string();
                }
            }
            if let Some(v) = install_dir {
                n.install_dir = v.trim().to_string();
            }
        }
        cfg.clone()
    };
    state.save_config(&snapshot);
    if let Some(on) = enabled {
        state.push_event(FmsEvent::new(
            "system",
            if on { "AI 解说已开启" } else { "AI 解说已关闭" },
        ));
    }
    Ok(json!({ "ok": true, "config": snapshot.narrator }))
}

#[tauri::command]
pub async fn api_narrator_test(
    state: State<'_, std::sync::Arc<AppState>>,
    text: Option<String>,
) -> Result<Value, String> {
    let st = state.inner().clone();
    match crate::show::narrator::preview(&st, opt(text)).await {
        Ok(item) => Ok(json!({ "ok": true, "item": item })),
        Err(err) => Ok(json!({ "ok": false, "error": err })),
    }
}

#[tauri::command]
pub async fn api_narrator_clear(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    crate::show::narrator::clear(&state.inner().clone());
    Ok(json!({ "ok": true }))
}

// ═══════════════════════════════════════════════════════════════
// GPT-SoVITS 安装与语音服务
// ═══════════════════════════════════════════════════════════════

#[tauri::command]
pub async fn api_tts_status(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    Ok(json!({ "ok": true, "tts": crate::show::tts::view(&state) }))
}

#[tauri::command]
pub async fn api_tts_install(
    state: State<'_, std::sync::Arc<AppState>>,
    version: Option<String>,
) -> Result<Value, String> {
    let version = {
        let v = opt(version);
        if v.is_empty() { "v5".to_string() } else { v }
    };
    match crate::show::tts::spawn_install(state.inner().clone(), version) {
        Ok(()) => Ok(json!({ "ok": true })),
        Err(err) => Ok(json!({ "ok": false, "error": err })),
    }
}

#[tauri::command]
pub async fn api_tts_cancel(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    crate::show::tts::cancel(&state);
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn api_tts_start(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    match crate::show::tts::start_service(&state) {
        Ok(message) => Ok(json!({ "ok": true, "message": message })),
        Err(error) => Ok(json!({ "ok": false, "error": error })),
    }
}

#[tauri::command]
pub async fn api_tts_stop(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    match crate::show::tts::stop_service(&state) {
        Ok(()) => Ok(json!({ "ok": true })),
        Err(error) => Ok(json!({ "ok": false, "error": error })),
    }
}

#[tauri::command]
pub async fn api_tts_open_dir(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    match crate::show::tts::open_dir(&state) {
        Ok(()) => Ok(json!({ "ok": true })),
        Err(error) => Ok(json!({ "ok": false, "error": error })),
    }
}

#[tauri::command]
pub async fn api_tts_probe(
    state: State<'_, std::sync::Arc<AppState>>,
    url: Option<String>,
) -> Result<Value, String> {
    let mut cfg = state.config_snapshot().narrator;
    if let Some(u) = url.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        cfg.tts_url = u;
    }
    Ok(crate::show::tts::probe_sovits(&cfg).await)
}

// ═══════════════════════════════════════════════════════════════
// v2 新通道：通用意图 / 势力盘 / 镜头 / 观众配额
// 前端只需认识这五个命令，加上新动作不必再改 Rust。
// ═══════════════════════════════════════════════════════════════

/// 通用意图写入。`intent` 形如 `{"type":"nation_action","action":"expand","nationId":3}`。
#[tauri::command]
pub async fn api_intent(
    state: State<'_, std::sync::Arc<AppState>>,
    intent: Value,
) -> Result<Value, String> {
    let st = state.inner().clone();
    if !st.connected.load(Ordering::SeqCst) {
        return Ok(json!({ "ok": false, "error": "游戏未连接" }));
    }
    let out = crate::world::intent::run(&st.game.bridge, &intent).await;
    st.board.invalidate();
    Ok(json!({
        "ok": out.ok,
        "changed": out.changed,
        "notice": out.notice,
        "error": out.error,
        "value": out.value,
        "attempts": out.attempts,
        "summary": out.summary(),
    }))
}

/// 游戏是否可写入（月度结算、地图生成时会短暂拒绝）。
#[tauri::command]
pub async fn api_ready(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let st = state.inner().clone();
    Ok(crate::world::intent::readiness(&st.game.bridge).await)
}

/// 势力盘：`limit` 为 0 表示全部；`detailIds` 只查这几个势力的详情。
#[tauri::command]
pub async fn api_board(
    state: State<'_, std::sync::Arc<AppState>>,
    limit: Option<usize>,
    detail_ids: Option<Vec<u64>>,
) -> Result<Value, String> {
    let st = state.inner().clone();
    let cards = st
        .board
        .cards(&st.game.bridge, limit.unwrap_or(0), &detail_ids.unwrap_or_default())
        .await;
    match cards {
        Ok(cards) => Ok(json!({ "ok": true, "cards": cards })),
        Err(err) => Ok(json!({ "ok": false, "error": err, "cards": [] })),
    }
}

/// 单个势力的详情：原始字段 + 正在打的仗 + 是否还活着。
/// 字段名跟着游戏版本变，所以原样透传，由前端挑认识的显示。
#[tauri::command]
pub async fn api_nation_detail(
    state: State<'_, std::sync::Arc<AppState>>,
    nation_id: u64,
) -> Result<Value, String> {
    let st = state.inner().clone();
    let detail = crate::world::query::nation_detail(&st.game.bridge, nation_id).await;
    let wars = st.game.wars_for(nation_id).await;
    let alive = st.game.is_nation_alive(nation_id, false).await;
    let name = st.game.nation_label(nation_id).await;
    Ok(json!({
        "ok": true,
        "id": nation_id,
        "name": name,
        "alive": alive,
        "detail": detail,
        "wars": wars,
    }))
}

// ═══════════════════════════════════════════════════════════════
// 开战公投
// ═══════════════════════════════════════════════════════════════

/// 开票：选项取势力盘前 N 名（去掉霸主自己），霸主 = 当前第一名。
#[tauri::command]
pub async fn api_vote_open(
    state: State<'_, std::sync::Arc<AppState>>,
    seconds: Option<i64>,
    limit: Option<usize>,
) -> Result<Value, String> {
    let st = state.inner().clone();
    let cards = match st.board.cards(&st.game.bridge, 0, &[]).await {
        Ok(cards) => cards,
        Err(err) => return Ok(json!({ "ok": false, "error": err })),
    };
    let Some(attacker) = cards.first().cloned() else {
        return Ok(json!({ "ok": false, "error": "盘面为空，读不到势力" }));
    };
    let limit = limit.unwrap_or(6).clamp(2, 10);
    let choices: Vec<crate::live::vote::Choice> = cards
        .iter()
        .filter(|c| c.id != attacker.id)
        .take(limit)
        .map(|c| crate::live::vote::Choice { nation_id: c.id, name: c.name.clone() })
        .collect();
    let seconds = seconds.unwrap_or(60).clamp(15, 600);
    let question = format!("{} 该打谁？", attacker.name);

    match st.vote.open(question.clone(), attacker.id, attacker.name.clone(), choices, seconds) {
        Ok(snap) => {
            st.push_event(
                FmsEvent::new("vote", format!("开票：{question}（{seconds} 秒内发「投 序号」或「投 势力名」）"))
                    .with_ok(true),
            );
            Ok(json!({ "ok": true, "vote": snap }))
        }
        Err(err) => Ok(json!({ "ok": false, "error": err })),
    }
}

/// 结算：票最多者被霸主宣战。`apply=false` 只公布不动手。
#[tauri::command]
pub async fn api_vote_close(
    state: State<'_, std::sync::Arc<AppState>>,
    apply: Option<bool>,
) -> Result<Value, String> {
    let st = state.inner().clone();
    let plan = match st.vote.close() {
        Ok(Some(plan)) => plan,
        Ok(None) => return Ok(json!({ "ok": true, "vote": Value::Null, "note": "当前没有投票" })),
        Err(err) => return Ok(json!({ "ok": false, "error": err })),
    };

    let winner_id = plan.get("winner").and_then(|w| w.get("nationId")).and_then(|v| v.as_u64());
    let winner_name = plan
        .get("winner")
        .and_then(|w| w.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let attacker_id = plan.get("attackerId").and_then(|v| v.as_u64()).unwrap_or(0);
    let attacker_name = plan
        .get("attackerName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut applied = false;
    let note = match (winner_id, apply.unwrap_or(true)) {
        (None, _) => "这场没人投票，什么都没发生".to_string(),
        (Some(_), false) => format!("公投结果：打 {winner_name}（只公布，未执行）"),
        (Some(target), true) => {
            if !st.connected.load(Ordering::SeqCst) {
                "游戏未连接，公投结果没能执行".to_string()
            } else {
                let result = st.game.declare_war_on(attacker_id, target).await;
                applied = result.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if applied {
                    let _ = crate::world::camera::focus(&st.game.bridge, "nation", target).await;
                    format!("公投通过：{attacker_name} 对 {winner_name} 宣战")
                } else {
                    format!(
                        "公投通过，但宣战没成功：{}",
                        result.get("error").and_then(|v| v.as_str()).unwrap_or("未知原因")
                    )
                }
            }
        }
    };

    st.vote.annotate(applied, &note);
    st.push_event(FmsEvent::new("vote", note.clone()).with_ok(applied));
    Ok(json!({ "ok": true, "applied": applied, "note": note, "vote": st.vote.snapshot() }))
}

/// 票数快照（叠加层每秒读一次）。
#[tauri::command]
pub fn api_vote_state(state: State<'_, std::sync::Arc<AppState>>) -> Value {
    state.vote.snapshot()
}

/// 中途取消，不计票也不算结果。
#[tauri::command]
pub fn api_vote_cancel(state: State<'_, std::sync::Arc<AppState>>) -> Value {
    state.vote.clear();
    state.push_event(FmsEvent::new("vote", "投票已取消").with_ok(true));
    json!({ "ok": true })
}

/// 盘面 + 时钟 + 就绪状态，主播面板一次拿全。
#[tauri::command]
pub async fn api_board_snapshot(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let st = state.inner().clone();
    Ok(st.board.snapshot(&st.game.bridge).await)
}

/// 镜头跟随：`kind` = nation / province / army / navy；传 `world` 则整图居中。
#[tauri::command]
pub async fn api_camera(
    state: State<'_, std::sync::Arc<AppState>>,
    kind: String,
    id: u64,
) -> Result<Value, String> {
    let st = state.inner().clone();
    let k = opt(Some(kind));
    if k == "world" || k == "all" {
        return Ok(match crate::world::camera::center(&st.game.bridge).await {
            Ok(v) => json!({ "ok": true, "how": v.get("how").cloned().unwrap_or(Value::Null), "camera": v.get("camera").cloned().unwrap_or(Value::Null) }),
            Err(err) => json!({ "ok": false, "error": err }),
        });
    }
    Ok(crate::world::camera::focus(&st.game.bridge, k.as_str(), id).await)
}

/// 解除跟随，回到自由视角。
#[tauri::command]
pub async fn api_camera_release(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    let st = state.inner().clone();
    match crate::world::camera::release(&st.game.bridge).await {
        Ok(v) => Ok(json!({ "ok": true, "value": v })),
        Err(err) => Ok(json!({ "ok": false, "error": err })),
    }
}

/// 当前配额表（主播面板展示，也可给观众看「你还能用几次」）。
#[tauri::command]
pub async fn api_rules(state: State<'_, std::sync::Arc<AppState>>) -> Result<Value, String> {
    Ok(json!({ "ok": true, "rules": state.rules.snapshot() }))
}

/// 调整某个动作的配额。
#[tauri::command]
pub async fn api_rules_set(
    state: State<'_, std::sync::Arc<AppState>>,
    action: String,
    enabled: bool,
    per_viewer_min: u32,
    target_cooldown_s: u64,
    max_amount: u32,
) -> Result<Value, String> {
    state.rules.set(
        &action,
        crate::live::rules::ActionLimit { enabled, per_viewer_min, target_cooldown_s, max_amount },
    );
    Ok(json!({ "ok": true, "rules": state.rules.snapshot() }))
}
