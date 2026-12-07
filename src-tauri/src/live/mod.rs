//! 互动处理：连接保活、加入势力、礼物动作、点赞奖励。
//! 命令层与抖音监听共用这里的实现。

pub mod rules;
pub mod vote;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;

use crate::world::catalog;
use crate::world::{ExecOpts, Nation};
use crate::membership::{normalize_name, JoinOutcome};
use crate::state::{AppState, FmsEvent};

// ═══════════════════════════════════════════════════════════════
// 连接保活 / 世界代号
// ═══════════════════════════════════════════════════════════════

/// 与旧版 ensureConnected 一致：已连接则探活，未连接则重连并广播状态。
pub async fn ensure_connected(state: &Arc<AppState>) -> bool {
    let bridge = &state.game.bridge;
    if bridge.is_connected().await {
        if bridge.eval("!!window.host").await.is_ok() {
            sync_generation(state).await;
            state.connected.store(true, Ordering::SeqCst);
            return true;
        }
        bridge.disconnect().await;
    }
    if bridge.connect().await.is_err() {
        if state.connected.swap(false, Ordering::SeqCst) {
            state.push_event(FmsEvent::new("system", "游戏连接已断开").with_ok(false));
        }
        return false;
    }
    if !state.connected.swap(true, Ordering::SeqCst) {
        state.push_event(FmsEvent::new("system", "已连接游戏").with_ok(true));
    }
    sync_generation(state).await;
    true
}

/// 拉取世界代号；发生切换时清空观众归属并提示重新加入。
pub async fn sync_generation(state: &Arc<AppState>) {
    let Ok(generation) = state.game.bridge.eval("window.host.generationToken ?? null").await else {
        return;
    };
    if generation.is_null() {
        return;
    }
    let previous = state.generation.lock().unwrap().clone();
    let mut notice = None;
    if let Some(previous) = previous.as_ref() {
        if previous != &generation {
            state.membership.lock().unwrap().clear();
            notice = Some(format!(
                "检测到世界已切换（generation {} → {}），已清空观众归属，请重新发送「加入 势力名」",
                generation_text(previous),
                generation_text(&generation)
            ));
        }
    }
    *state.generation.lock().unwrap() = Some(generation);
    if let Some(message) = notice {
        state.push_event(FmsEvent::new("system", message).with_ok(false));
    }
}

fn generation_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn generation_mismatch(member: &Option<Value>, current: &Option<Value>) -> bool {
    match (member, current) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

// ═══════════════════════════════════════════════════════════════
// 评论加入
// ═══════════════════════════════════════════════════════════════

/// 「加入 势力名」解析；返回势力名（已做 NFKC 归一化前的原文）
pub fn parse_join_name(keywords: &[String], text: &str) -> Option<String> {
    let normalized: String = text.nfkc().collect();
    let normalized = normalized.trim();
    let fallback = ["加入".to_string()];
    let keywords = if keywords.is_empty() { &fallback[..] } else { keywords };
    for keyword in keywords {
        let kw: String = keyword.nfkc().collect();
        if let Some(rest) = normalized.strip_prefix(kw.as_str()) {
            let name = rest.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

enum NationLookup {
    Found(Nation),
    Ambiguous(usize),
    Missing,
}

fn find_nation_by_name(nations: &[Nation], raw_name: &str) -> NationLookup {
    let target = normalize_name(raw_name);
    if target.is_empty() {
        return NationLookup::Missing;
    }
    let matches: Vec<&Nation> = nations
        .iter()
        .filter(|nation| normalize_name(&nation.name) == target)
        .collect();
    match matches.len() {
        0 => NationLookup::Missing,
        1 => NationLookup::Found(matches[0].clone()),
        count => NationLookup::Ambiguous(count),
    }
}

pub async fn handle_comment(
    state: &Arc<AppState>,
    viewer_id: &str,
    display_name: &str,
    text: &str,
) -> Value {
    let viewer = if viewer_id.trim().is_empty() { "mock-user" } else { viewer_id.trim() };
    let name = if display_name.trim().is_empty() { "观众" } else { display_name.trim() };

    // 开战公投优先：投票期间「投 X」不再当成加入势力
    if state.vote.active() {
        if let Some(arg) = vote::parse_vote(text) {
            let (message, ok, ignored) = match state.vote.cast(viewer, &arg) {
                vote::Cast::Accepted { name: target, votes, .. } => {
                    (format!("{name} 投「{target}」（{votes} 票）"), true, false)
                }
                vote::Cast::Duplicate { name: target, .. } => {
                    (format!("{name} 已经投过「{target}」，一人一票"), true, true)
                }
                vote::Cast::Unknown => (
                    format!("{name} 想投「{arg}」，但不在选项里（发「投 序号」或「投 势力名」）"),
                    false,
                    true,
                ),
                vote::Cast::Closed => (format!("{name} 的票来晚了，这场投票已经结束"), false, true),
            };
            let mut event = FmsEvent::new("vote", message.clone())
                .with_viewer(name)
                .with_text(text)
                .with_ok(ok);
            if ignored {
                event = event.with_ignored();
            }
            state.push_event(event);
            return json!({ "ok": ok, "vote": true, "message": message });
        }
    }

    let keywords = state.config_snapshot().join_keywords;

    let Some(join_name) = parse_join_name(&keywords, text) else {
        state.push_event(
            FmsEvent::new("comment", format!("弹幕：{text}"))
                .with_viewer(name)
                .with_text(text)
                .with_ok(true),
        );
        return json!({ "ok": true, "ignored": true });
    };

    if !state.connected.load(Ordering::SeqCst) {
        let message = format!("{name} 想加入「{join_name}」，但游戏未连接");
        state.push_event(
            FmsEvent::new("join", message.clone())
                .with_viewer(name)
                .with_text(text)
                .with_ok(false),
        );
        return json!({ "ok": false, "error": message });
    }

    let nations = match state.game.list_nations(true).await {
        Ok(nations) => nations,
        Err(err) => {
            let message = format!("{name} 想加入「{join_name}」，但读取势力列表出错：{err}");
            state.push_event(
                FmsEvent::new("join", message.clone())
                    .with_viewer(name)
                    .with_text(text)
                    .with_ok(false),
            );
            return json!({ "ok": false, "error": message });
        }
    };

    let nation = match find_nation_by_name(&nations, &join_name) {
        NationLookup::Found(nation) => nation,
        lookup => {
            let why = match lookup {
                NationLookup::Ambiguous(count) => format!("有 {count} 个同名势力，无法确定"),
                _ => "找不到这个势力，只能加入已有势力".to_string(),
            };
            let message = format!("{name} 想加入「{join_name}」，但{why}");
            state.push_event(
                FmsEvent::new("join", message.clone())
                    .with_viewer(name)
                    .with_text(text)
                    .with_ok(false),
            );
            return json!({ "ok": false, "error": message });
        }
    };

    let generation = state.generation.lock().unwrap().clone();
    let mut replaced_from: Option<String> = None;
    let outcome = {
        let mut store = state.membership.lock().unwrap();
        if let Some(existing) = store.get(viewer) {
            // 原势力已灭亡（不在活跃列表中）→ 允许改投新势力
            if existing.nation_id != nation.id
                && !nations.iter().any(|item| item.id == existing.nation_id)
            {
                replaced_from = Some(existing.nation_name.clone());
                store.leave(viewer);
            }
        }
        store.join(viewer, name, nation.id, &nation.name, generation)
    };

    match outcome {
        JoinOutcome::Joined(membership) => {
            if let Some(previous) = replaced_from {
                let message = format!("{name} 原势力「{previous}」已灭亡，改为加入「{}」", nation.name);
                state.push_event(
                    FmsEvent::new("join", message.clone())
                        .with_viewer(name)
                        .with_text(text)
                        .with_ok(true),
                );
                json!({
                    "ok": true,
                    "replaced": true,
                    "previousNation": previous,
                    "membership": membership,
                })
            } else {
                let message = format!("{name} 加入「{}」", nation.name);
                state.push_event(
                    FmsEvent::new("join", message)
                        .with_viewer(name)
                        .with_text(text)
                        .with_ok(true),
                );
                json!({ "ok": true, "membership": membership })
            }
        }
        JoinOutcome::Duplicate(membership) => {
            let message = format!("{name} 已在「{}」", membership.nation_name);
            state.push_event(
                FmsEvent::new("join", message)
                    .with_viewer(name)
                    .with_text(text)
                    .with_ok(true)
                    .with_duplicate(),
            );
            json!({ "ok": true, "duplicate": true, "membership": membership })
        }
        JoinOutcome::Conflict { error, membership } => {
            let message = format!("{name} 想加入「{join_name}」，但{error}");
            state.push_event(
                FmsEvent::new("join", message.clone())
                    .with_viewer(name)
                    .with_text(text)
                    .with_ok(false),
            );
            json!({ "ok": false, "error": message, "membership": membership })
        }
    }
}

// ═══════════════════════════════════════════════════════════════
// 礼物
// ═══════════════════════════════════════════════════════════════

pub struct GiftPayload {
    pub viewer_id: String,
    pub display_name: String,
    pub gift_id: String,
    pub gift_name: String,
    pub event_id: String,
    /// 抖音连击数（1 = 单发）。同一个 group 只执行一次动作，连击数只用于播报。
    pub combo: u64,
}

pub async fn handle_gift(
    state: &Arc<AppState>,
    viewer_id: &str,
    display_name: &str,
    gift_id: &str,
    gift_name: &str,
    event_id: &str,
    combo: u64,
) -> Value {
    let payload = GiftPayload {
        viewer_id: viewer_id.to_string(),
        display_name: display_name.to_string(),
        gift_id: gift_id.to_string(),
        gift_name: gift_name.to_string(),
        event_id: event_id.to_string(),
        combo: combo.max(1),
    };
    let st = state.clone();
    state
        .queue
        .push(move || {
            let st = st.clone();
            async move { execute_gift(&st, payload, None, false).await }
        })
        .await
}

fn fmt1(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 && rounded.abs() < 9e15 {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded}")
    }
}

/// 观众能在画面上看见变化的动作：国旗色块、军团图标、交战标记会变
fn is_visible_action(action: &str) -> bool {
    matches!(
        action,
        "placeArmy"
            | "declareWar"
            | "ceasefire"
            | "alliance"
            | "vassalize"
            | "expand"
            | "annex"
            | "civilWar"
            | "inciteRebellion"
    )
}

/// 观众动作的镜头联动：切过去看一眼，停留 `AUTO_RETURN_MS` 后自动回全景。
///
/// 票号机制：期间来了新动作，旧票作废，不会把新镜头提前拉回全景。
pub(crate) fn focus_then_return(state: Arc<AppState>, kind: &'static str, id: u64) {
    let ticket = crate::world::camera::new_ticket();
    tokio::spawn(async move {
        // 镜头接口不可用时会自己失败返回，不影响主流程
        let _ = crate::world::camera::focus(&state.game.bridge, kind, id).await;
        tokio::time::sleep(std::time::Duration::from_millis(
            crate::world::camera::AUTO_RETURN_MS,
        ))
        .await;
        if crate::world::camera::ticket_is_current(ticket) {
            let _ = crate::world::camera::center(&state.game.bridge).await;
        }
    });
}

/// 解说联动：震撼级事件把镜头切到当事势力（和礼物动作共用同一套票号与自动回位）。
pub(crate) fn focus_nation(state: Arc<AppState>, nation_id: u64) {
    focus_then_return(state, "nation", nation_id);
}

/// 观众动作的「直播口播稿」：事实交给事件流，这一句专门给解说员念。
///
/// 原则：一句一口气（25～40 字念得完）、有主谓、有画面、有结果。
/// 没有可见结果的动作（已是最高档等）返回 None，不占话筒。
fn show_line(
    action: &str,
    viewer: &str,
    nation: &str,
    result: &Value,
    combo: u64,
) -> Option<(String, &'static str)> {
    let target = result
        .get("targetName")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let empty = target.trim().is_empty();
    let count = result.get("count").and_then(|v| v.as_u64()).unwrap_or(1);
    let provinces = result.get("provinceCount").and_then(|v| v.as_u64()).unwrap_or(0);

    let (line, tone) = match action {
        "placeArmy" => (
            format!("{viewer} 一挥手，{nation}的都城外旌旗蔽日，{count} 支新军入列"),
            "rise",
        ),
        "lowerCorruption" => (
            format!("{viewer} 的肃贪令传遍{nation}，贪官连夜出逃，国运回了一口气"),
            "rise",
        ),
        "ceasefire" if !empty => (
            format!("炮声停了。{viewer} 从中斡旋，{nation}与{target}在谈判桌上摁下了手印"),
            "calm",
        ),
        "declareWar" if !empty => (
            format!("{viewer} 把战书拍在桌上：{nation}，向{target}开战"),
            "war",
        ),
        "alliance" if !empty => (
            format!("{viewer} 牵线，{nation}与{target}歃血为盟"),
            "rise",
        ),
        "vassalize" if !empty => (
            format!("{target}跪了。{viewer} 一手把{nation}的旗，插上了{target}的城头"),
            "war",
        ),
        "expand" => (
            format!("{viewer} 一声令下，{nation}的疆界又往外挪了一省"),
            "rise",
        ),
        "annex" if !empty => (
            if provinces > 0 {
                format!("地图少了一块。{viewer} 让{nation}吞了{target}，{provinces} 省易主")
            } else {
                format!("地图少了一块。{viewer} 让{nation}吞了{target}")
            },
            "fall",
        ),
        "tradeAgreement" if !empty => (
            format!("{viewer} 打通商路，{nation}与{target}的驼队开始往来"),
            "rise",
        ),
        "cancelTrade" if !empty => (
            format!("{viewer} 掀了桌子，{nation}与{target}的商路就此断绝"),
            "fall",
        ),
        "releaseVassal" if !empty => (
            format!("{viewer} 放了手，{target}重获自由身"),
            "calm",
        ),
        "exitAlliance" => (format!("{viewer} 拂袖而去，{nation}退出了同盟"), "fall"),
        "dissolveAlliance" => (format!("{viewer} 一纸令下，{nation}的同盟散了"), "fall"),
        "independence" => (
            format!("{viewer} 让{nation}扯下宗主国的旗，宣布独立"),
            "rise",
        ),
        "inciteRebellion" if !empty => (
            format!("{viewer} 在{target}点了一把火，一省叛乱"),
            "war",
        ),
        "civilWar" if !empty => (
            format!("{viewer} 的一句话，{target}自己人打起来了，内战爆发"),
            "war",
        ),
        _ => return None,
    };

    // 连击是直播里最有面子的一句，单独加个前缀
    let line = if combo >= 3 {
        format!("连击 ×{combo}！{line}")
    } else {
        line
    };
    Some((line, tone))
}

fn is_unknown_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("cdp") || lower.contains("断开") || lower.contains("timeout") || lower.contains("超时")
}

/// 游戏返回的“势力已失效/找不到”类错误，需要再用存活检查确认是否已灭亡。
fn is_dead_error_text(message: &str) -> bool {
    message.contains("无效或已灭亡") || message.contains("找不到该势力")
}

pub async fn execute_gift(
    state: &Arc<AppState>,
    payload: GiftPayload,
    forced_action: Option<String>,
    from_test: bool,
) -> Value {
    let kind = if from_test { "test" } else { "gift" };
    let name = if payload.display_name.trim().is_empty() { "观众" } else { payload.display_name.as_str() };
    let viewer = if payload.viewer_id.trim().is_empty() { "mock-user" } else { payload.viewer_id.as_str() };

    // 连击去重：同一 event_id 只处理一次
    if !payload.event_id.is_empty() && !state.is_new_event(&payload.event_id) {
        return json!({ "ok": true, "duplicate": true });
    }
    if !from_test {
        state.live.lock().unwrap().gift_count += 1;
    }
    state.note_gift_name(&payload.gift_id, &payload.gift_name);

    let config = state.config_snapshot();
    let action = forced_action
        .or_else(|| config.gift_action(&payload.gift_id))
        .or_else(|| {
            if payload.gift_name.is_empty() { None } else { config.gift_action(&payload.gift_name) }
        });
    let gift_label = if payload.gift_name.is_empty() {
        payload.gift_id.clone()
    } else {
        format!("{}（{}）", payload.gift_name, payload.gift_id)
    };
    let Some(action) = action else {
        state.note_seen_gift(&payload.gift_id, name, &payload.gift_name);
        state.push_event(
            FmsEvent::new(kind, format!("未配置的礼物：{gift_label}（不执行操作）"))
                .with_viewer(name)
                .with_gift_id(&payload.gift_id)
                .with_ok(true)
                .with_ignored(),
        );
        return json!({ "ok": true, "ignored": true });
    };
    let intent = catalog::intent(&action);

    // 拦第一道：观众席白名单（catalog::audience_allowed）。
    // 旧版 16 个动作是全开的，这个闸门现在等于放行；
    // 留着是为了以后要收窄时只改 catalog 一处，礼物链路自动跟着拦。
    if !from_test && !catalog::audience_allowed(&action) {
        let message = format!("{name} 想{intent}，但这个操作只归主播，不对观众开放");
        state.push_event(
            FmsEvent::new(kind, message.clone())
                .with_viewer(name)
                .with_gift_id(&payload.gift_id)
                .with_ok(false)
                .with_ignored(),
        );
        return json!({ "ok": false, "ignored": true, "error": message });
    }

    let Some(member) = state.membership.lock().unwrap().get(viewer) else {
        let message = format!("{name} 想{intent}，但还没有加入势力");
        state.push_event(
            FmsEvent::new(kind, message.clone())
                .with_viewer(name)
                .with_gift_id(&payload.gift_id)
                .with_ok(false),
        );
        return json!({ "ok": false, "error": message });
    };

    let current_generation = state.generation.lock().unwrap().clone();
    if generation_mismatch(&member.generation, &current_generation) {
        let message = format!("{name} 想{intent}，但所属世界已切换，请重新发送「加入 势力名」");
        state.push_event(
            FmsEvent::new(kind, message.clone())
                .with_viewer(name)
                .with_gift_id(&payload.gift_id)
                .with_ok(false),
        );
        return json!({ "ok": false, "error": message });
    }

    if !state.connected.load(Ordering::SeqCst) {
        let message = format!("{name} 想{intent}，但游戏未连接");
        state.push_event(
            FmsEvent::new(kind, message.clone())
                .with_viewer(name)
                .with_gift_id(&payload.gift_id)
                .with_ok(false),
        );
        return json!({ "ok": false, "error": message });
    }

    if state.game.is_nation_alive(member.nation_id, false).await == Some(false) {
        let message = format!("{name} 想{intent}，但「{}」已灭亡", member.nation_name);
        state.push_event(
            FmsEvent::new(kind, message.clone())
                .with_viewer(name)
                .with_gift_id(&payload.gift_id)
                .with_ok(false),
        );
        return json!({ "ok": false, "error": message });
    }

    if !payload.event_id.is_empty() {
        state.remember_event(&payload.event_id);
    }

    // 拦第二道：附庸国。游戏里附庸只能做贸易、废贸易、放附庸，
    // 其余外交动作一律 `VassalNeedIndependence`；与其让礼物打空，不如当场讲明白。
    const VASSAL_BLOCKED: [&str; 7] = [
        "declareWar",
        "alliance",
        "vassalize",
        "annex",
        "ceasefire",
        "civilWar",
        "exitAlliance",
    ];
    if !from_test && VASSAL_BLOCKED.contains(&action.as_str()) {
        if let Some(overlord_id) = state.game.overlord_of(member.nation_id).await {
            let lord = state.game.nation_label(overlord_id).await;
            let message = format!(
                "{name} 想{intent}，但「{}」是「{lord}」的附庸，只能先独立，或做贸易、放附庸",
                member.nation_name
            );
            state.push_event(
                FmsEvent::new(kind, message.clone())
                    .with_viewer(name)
                    .with_gift_id(&payload.gift_id)
                    .with_ok(false)
                    .with_ignored(),
            );
            return json!({ "ok": false, "ignored": true, "vassalBlocked": true, "error": message });
        }
    }

    let opts = ExecOpts {
        count: config.army_count(),
        unit_key: config.army.unit_key.clone(),
    };

    // 配额闸门：「每分钟几次」「这个势力刚被操作过没有」「单次数量上限」
    let rule_key = crate::live::rules::key_of(&action);
    let amount = opts.count.max(1.0).round() as u32;
    if let crate::live::rules::Verdict::Deny(reason) =
        state.rules.guard(viewer, rule_key, Some(member.nation_id), amount)
    {
        let message = format!("{name} 想{intent}，但{reason}");
        state.push_event(
            FmsEvent::new(kind, message.clone())
                .with_viewer(name)
                .with_gift_id(&payload.gift_id)
                .with_ok(false)
                .with_ignored(),
        );
        return json!({ "ok": false, "ignored": true, "throttled": true, "error": message });
    }

    let result = state.game.execute(&action, member.nation_id, &opts).await;

    let ok = result.get("ok") == Some(&Value::Bool(true));

    // 镜头联动：只在「看得见」的动作上切镜头，慢变量（腐化、贸易）不抢画面
    if ok && config.focus_on_action && is_visible_action(&action) {
        focus_then_return(state.clone(), "nation", member.nation_id);
    }
    let skipped = result.get("skipped") == Some(&Value::Bool(true));
    let error_text = result.get("error").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let unknown = !ok && is_unknown_error(&error_text);
    let nation_dead = if !ok && !unknown && is_dead_error_text(&error_text) {
        state.game.is_nation_alive(member.nation_id, true).await == Some(false)
    } else {
        false
    };

    let mut change_text = String::new();
    let mut message = if !ok {
        if nation_dead {
            format!("{name} 想{intent}，但「{}」已灭亡", member.nation_name)
        } else if unknown {
            format!("{name} 想{intent}，但连接中断，结果未知，请人工确认")
        } else {
            format!("{name} 想{intent}，但{error_text}")
        }
    } else {
        match action.as_str() {
            "placeArmy" => {
                let count = result.get("count").and_then(|v| v.as_u64()).unwrap_or(1);
                let unit = result
                    .get("unitKey")
                    .and_then(|v| v.as_str())
                    .filter(|value| !value.is_empty())
                    .unwrap_or("默认兵种");
                change_text = format!("增兵 {count} 支（{unit}）");
                format!("{name} 为「{}」放置 {count} 支军队（{unit}）", member.nation_name)
            }
            "lowerCorruption" => {
                let tier = result.get("tierName").and_then(|v| v.as_str()).unwrap_or_default();
                if skipped {
                    format!("{name} 想降低「{}」腐化，但已是最高档「{tier}」", member.nation_name)
                } else {
                    let before = result.get("before").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let after = result.get("after").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    change_text = format!("腐化 {} → {}（{tier}）", fmt1(before), fmt1(after));
                    format!(
                        "{name} 降低「{}」腐化：{} → {}（{tier}）",
                        member.nation_name,
                        fmt1(before),
                        fmt1(after)
                    )
                }
            }
            "ceasefire" => {
                let target_id = result.get("targetId").and_then(|v| v.as_u64()).unwrap_or(0);
                let target = state.game.nation_label(target_id).await;
                change_text = format!("与「{target}」停战");
                format!("{name} 让「{}」与「{target}」停战", member.nation_name)
            }
            "declareWar" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                change_text = format!("向「{target}」宣战");
                format!("{name} 让「{}」向「{target}」宣战", member.nation_name)
            }
            "alliance" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                change_text = format!("与「{target}」结盟");
                format!("{name} 让「{}」与「{target}」缔结盟约", member.nation_name)
            }
            "vassalize" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                change_text = format!("收「{target}」为附庸");
                format!("{name} 让「{}」将「{target}」收为附庸", member.nation_name)
            }
            "expand" => {
                change_text = "扩张 1 省".to_string();
                format!("{name} 让「{}」扩张了 1 省", member.nation_name)
            }
            "annex" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                let count = result.get("provinceCount").and_then(|v| v.as_u64()).unwrap_or(0);
                change_text = if count > 0 {
                    format!("吞并「{target}」（{count} 省）")
                } else {
                    format!("吞并「{target}」")
                };
                format!("{name} 让「{}」吞并了「{target}」", member.nation_name)
            }
            "tradeAgreement" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                change_text = format!("与「{target}」签订贸易协定");
                format!("{name} 让「{}」与「{target}」签订贸易协定", member.nation_name)
            }
            "cancelTrade" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                change_text = format!("废除与「{target}」的贸易协定");
                format!("{name} 让「{}」废除与「{target}」的贸易协定", member.nation_name)
            }
            "releaseVassal" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                change_text = format!("解除「{target}」的附庸关系");
                format!("{name} 让「{}」解除「{target}」的附庸关系", member.nation_name)
            }
            "exitAlliance" => {
                change_text = "退出同盟".to_string();
                format!("{name} 让「{}」退出了同盟", member.nation_name)
            }
            "dissolveAlliance" => {
                change_text = "解散同盟".to_string();
                format!("{name} 让「{}」解散了同盟", member.nation_name)
            }
            "independence" => {
                change_text = "宣布独立".to_string();
                format!("{name} 让「{}」宣布独立", member.nation_name)
            }
            "inciteRebellion" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                let province = result
                    .get("provinceId")
                    .and_then(|v| v.as_u64())
                    .map(|id| format!("（省 #{id}）"))
                    .unwrap_or_default();
                change_text = format!("煽动「{target}」叛乱");
                format!(
                    "{name} 让「{}」的邻国「{target}」爆发叛乱{province}",
                    member.nation_name
                )
            }
            "civilWar" => {
                let target = result.get("targetName").and_then(|v| v.as_str()).unwrap_or_default();
                change_text = format!("让「{target}」爆发内战");
                format!("{name} 让「{}」的邻国「{target}」爆发内战", member.nation_name)
            }
            other => format!("{name} 触发 {other}"),
        }
    };

    if ok && !change_text.is_empty() {
        state.record_change(name, &member.nation_name, &action, &change_text);
    }

    // 连击只在播报里体现：一次 group 只执行一次动作，避免十连击刷十次
    if payload.combo > 1 {
        message = format!("{message}（连击 ×{}）", payload.combo);
    }

    // 解说员念的是「节目版」，事件流留的是「事实版」
    if ok && !skipped {
        if let Some((line, tone)) = show_line(&action, name, &member.nation_name, &result, payload.combo) {
            crate::show::narrator::queue_viewer(state, line, tone);
        }
    }

    state.push_event(
        FmsEvent::new(kind, message)
            .with_viewer(name)
            .with_gift_id(&payload.gift_id)
            .with_ok(ok)
            .with_unknown(unknown)
            .with_skipped(skipped)
            .with_detail(result.clone()),
    );
    result
}

// ═══════════════════════════════════════════════════════════════
// 点赞 / 点赞奖励
// ═══════════════════════════════════════════════════════════════

/// 累计点赞，返回总点赞数；跨过个人档位时入队增兵奖励。
pub fn handle_like(state: &Arc<AppState>, viewer_id: &str, display_name: &str, count: u64) -> u64 {
    let count = count.max(1);
    let now = crate::state::now_ms();
    let (_, cooldown_seconds) = state.like_reward_cfg();
    let cooldown_ms = cooldown_seconds * 1000;
    let ladder = state.like_ladder();
    // 落在第几档（0 = 还没到第一档）
    let tier_of = |n: u64| ladder.iter().filter(|(at, _)| n >= *at).count();

    let mut likes = state.likes.lock().unwrap();
    likes.total += count;
    likes.burst += count;
    let viewer = if viewer_id.trim().is_empty() { display_name } else { viewer_id };
    let (before, current) = {
        let entry = likes.by_viewer.entry(viewer.to_string()).or_default();
        let before = entry.count;
        entry.count += count;
        entry.display_name = display_name.to_string();
        (before, entry.count)
    };

    let mut flush = None;
    if now - likes.last_flush_at >= 800 {
        likes.last_flush_at = now;
        let burst = likes.burst;
        likes.burst = 0;
        flush = Some((burst, likes.total));
    }

    // 跨档才奖励，且受冷却约束；一档只奖一次
    let before_tier = tier_of(before);
    let after_tier = tier_of(current);
    let mut reward: Option<(u64, f64)> = None;
    if after_tier > before_tier {
        if let Some(entry) = likes.by_viewer.get_mut(viewer) {
            if now - entry.last_milestone_at >= cooldown_ms {
                entry.last_milestone_at = now;
                reward = ladder.get(after_tier - 1).copied();
            }
        }
    }
    let total = likes.total;
    let personal = likes.by_viewer.get(viewer).map(|entry| entry.count).unwrap_or(current);
    drop(likes);

    if let Some((burst, total_at_flush)) = flush {
        state.push_event(
            FmsEvent::new("like", format!("{display_name} 点赞 +{burst}（累计 {total_at_flush}）"))
                .with_viewer(display_name)
                .with_ok(true)
                .with_total(total_at_flush),
        );
    }
    if let Some((tier_at, army)) = reward {
        let st = state.clone();
        let viewer = viewer.to_string();
        let who = display_name.to_string();
        let future = state.queue.push(move || {
            let st = st.clone();
            async move { like_reward(&st, &viewer, &who, personal, tier_at, army).await }
        });
        tokio::spawn(future);
    }
    total
}

async fn like_reward(
    state: &Arc<AppState>,
    viewer_id: &str,
    display_name: &str,
    total_likes: u64,
    tier_at: u64,
    army: f64,
) -> Value {
    let Some(member) = state.membership.lock().unwrap().get(viewer_id) else {
        state.push_event(
            FmsEvent::new(
                "like",
                format!("{display_name} 点赞达 {tier_at}（个人 {total_likes}），但未加入势力，跳过奖励"),
            )
            .with_viewer(display_name)
            .with_ok(true)
            .with_ignored(),
        );
        return json!({ "ok": true, "skipped": true });
    };

    let current_generation = state.generation.lock().unwrap().clone();
    if generation_mismatch(&member.generation, &current_generation) {
        return json!({ "ok": false, "error": "所属世界已切换" });
    }
    if !state.connected.load(Ordering::SeqCst) {
        state.push_event(
            FmsEvent::new("like", format!("{display_name} 点赞奖励未执行：游戏未连接"))
                .with_viewer(display_name)
                .with_ok(false),
        );
        return json!({ "ok": false, "error": "游戏未连接" });
    }

    if state.game.is_nation_alive(member.nation_id, false).await == Some(false) {
        let message = format!("{display_name} 点赞达 {tier_at}，但「{}」已灭亡，跳过奖励", member.nation_name);
        state.push_event(
            FmsEvent::new("like", message.clone())
                .with_viewer(display_name)
                .with_ok(false)
                .with_skipped(true),
        );
        return json!({ "ok": false, "skipped": true, "error": message });
    }

    let config = state.config_snapshot();
    let opts = ExecOpts {
        count: army,
        unit_key: config.army.unit_key.clone(),
    };
    let result = state.game.execute("placeArmy", member.nation_id, &opts).await;
    if result.get("ok") != Some(&Value::Bool(true)) {
        let reason = result.get("error").and_then(|v| v.as_str()).unwrap_or("游戏执行失败");
        let dead = is_dead_error_text(reason)
            && state.game.is_nation_alive(member.nation_id, true).await == Some(false);
        let message = if dead {
            format!("{display_name} 点赞达 {tier_at}，但「{}」已灭亡，跳过奖励", member.nation_name)
        } else {
            format!("{display_name} 点赞奖励执行失败：{reason}")
        };
        state.push_event(
            FmsEvent::new("like", message)
                .with_viewer(display_name)
                .with_ok(false)
                .with_skipped(dead),
        );
        return result;
    }

    let unit = result
        .get("unitKey")
        .and_then(|v| v.as_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("默认兵种")
        .to_string();
    let army_text = fmt1(army);
    state.record_change(
        display_name,
        &member.nation_name,
        "likeBonus",
        &format!("点赞满 {tier_at}，增兵 {army_text} 支（{unit}）"),
    );
    state.push_event(
        FmsEvent::new(
            "like",
            format!(
                "{display_name} 点赞满 {tier_at}，为「{}」增兵 {army_text} 支（{unit}）",
                member.nation_name
            ),
        )
        .with_viewer(display_name)
        .with_ok(true)
        .with_milestone(),
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_keyword_parsing() {
        let keywords = vec!["加入".to_string()];
        assert_eq!(parse_join_name(&keywords, "加入 魏"), Some("魏".to_string()));
        assert_eq!(parse_join_name(&keywords, " 加入魏 "), Some("魏".to_string()));
        assert_eq!(parse_join_name(&keywords, "加入"), None);
        assert_eq!(parse_join_name(&keywords, "你好"), None);
        assert_eq!(parse_join_name(&keywords, "加入 ＡＢ"), Some("AB".to_string()));
    }

    #[test]
    fn error_classification() {
        assert!(is_unknown_error("CDP 调用超时（8 秒）"));
        assert!(!is_unknown_error("找不到该势力"));
        assert!(is_dead_error_text("该势力无效或已灭亡"));
        assert!(!is_dead_error_text("游戏尚未就绪"));
    }
}
