//! 解说：定时拉取游戏历史事件与宏观局势，按规则生成中文解说词，
//! 交给 `show::tts`（系统语音）念出来，同时把文案推给前端弹气泡。
//!
//! 事件文本直接采用游戏 `historyTimeline` 里已本地化的 `text`（如「魏国向蜀国宣战」），
//! 这里只做筛选、加语气前缀和播报节奏控制，不接大模型。

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::{now_ms, AppState, NarratorConfig};

/// 前端保留的解说条数
pub const ITEM_LIMIT: usize = 60;
/// 去重集合上限
const SEEN_LIMIT: usize = 400;
/// 待播队列上限（超出丢弃最早的，避免解说落后于局势）
const PENDING_LIMIT: usize = 6;
/// 每次拉取的历史事件条数
const HISTORY_LIMIT: usize = 60;
/// 宏观播报里展示的国家数
const MACRO_TOP: usize = 3;

/// 拉取最近历史事件（文本已由游戏本地化）
const JS_HISTORY: &str = r#"(async () => {
  try {
    const model = await window.host.sim.query('historyTimeline', { limit: __LIMIT__ });
    const events = (model && model.events) || [];
    return { ok: true, value: events.map((e) => ({
      id: e.id, type: e.type, text: e.text, important: !!e.important,
      year: e.year, dayNumber: e.dayNumber,
    })) };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 宏观局势快照：日期、势力数、战争数、版图前三
const JS_MACRO: &str = r#"(async () => {
  try {
    const host = window.host;
    const date = host.data.Clock.GetDate();
    const pulse = await host.data.World.GetPulse();
    const frame = host.getRenderFrame ? host.getRenderFrame() : null;
    const top = [];
    if (frame && frame.nations && typeof frame.nations.forEach === 'function') {
      frame.nations.forEach((n) => {
        if (!n || n.active === false) return;
        const count = (n.provinceIds || []).length;
        if (count > 0) top.push({ name: n.name, provinces: count });
      });
      top.sort((a, b) => b.provinces - a.provinces);
    }
    return { ok: true, value: {
      year: date ? date.year : 0,
      month: date ? date.month : 0,
      day: date ? date.day : 0,
      nations: (pulse && pulse.nations) || 0,
      wars: (pulse && pulse.wars) || 0,
      top: top.slice(0, __TOP__),
    } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 一条解说（前端气泡与列表都用它）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NarrateItem {
    pub id: String,
    /// event / macro / test
    pub kind: String,
    pub text: String,
    /// calm / war / rise / fall / test，用于气泡配色
    pub tone: String,
    /// 事件类型（快讯才有）
    pub source: String,
    pub time: i64,
}

#[derive(Default)]
pub struct NarratorRuntime {
    /// 已播解说，最新在末尾
    pub items: VecDeque<NarrateItem>,
    seen: VecDeque<String>,
    seen_set: HashSet<String>,
    /// 待播快讯
    pending: VecDeque<NarrateItem>,
    /// 是否已用当前历史初始化过（避免开启时把旧事件全播一遍）
    seeded: bool,
    /// 上次记录的世界代号
    generation: Option<String>,
    last_spoken_at: i64,
    last_macro_at: i64,
    /// 正在合成 / 播放
    pub speaking: bool,
    pub last_error: Option<String>,
}

impl NarratorRuntime {
    fn is_seen(&self, id: &str) -> bool {
        self.seen_set.contains(id)
    }

    fn remember(&mut self, id: &str) {
        if !self.seen_set.insert(id.to_string()) {
            return;
        }
        self.seen.push_back(id.to_string());
        while self.seen.len() > SEEN_LIMIT {
            if let Some(old) = self.seen.pop_front() {
                self.seen_set.remove(&old);
            }
        }
    }

    fn reset(&mut self) {
        self.seen.clear();
        self.seen_set.clear();
        self.pending.clear();
        self.seeded = false;
    }

    pub fn view(&self) -> Vec<NarrateItem> {
        self.items.iter().cloned().collect()
    }
}

// ═══════════════════════════════════════════════════════════════
// 文案规则
// ═══════════════════════════════════════════════════════════════

/// 值得播报的事件类型（`important` 为真时也会播）
const EVENT_WHITELIST: &[&str] = &[
    "war_declared",
    "war_ended",
    "peace_settled",
    "capital_fallen",
    "capital_fall_civil_war",
    "nation_founded",
    "nation_destroyed",
    "nation_restored",
    "state_reformed",
    "dynasty_changed",
    "election_held",
    "leader_died",
    "leader_appointed",
    "rebellion_started",
    "civil_war_started",
    "vassal_established",
    "vassal_rebellion_started",
    "alliance_formed",
    "alliance_dissolved",
    "family_fate",
    "trade_agreement_signed",
];

fn prefix_for(kind: &str) -> &'static str {
    match kind {
        "war_declared" => "战火燃起，",
        "nation_destroyed" => "灭国，",
        "capital_fallen" | "capital_fall_civil_war" => "国都陷落，",
        "rebellion_started" | "civil_war_started" | "vassal_rebellion_started" => "内乱又起，",
        "nation_founded" | "nation_restored" => "新国崛起，",
        "leader_died" => "君主陨落，",
        "alliance_formed" => "同盟缔结，",
        "peace_settled" => "战事平息，",
        _ => "",
    }
}

fn tone_for(kind: &str) -> &'static str {
    match kind {
        "war_declared" | "war_ended" | "capital_fallen" | "capital_fall_civil_war"
        | "civil_war_started" | "rebellion_started" | "vassal_rebellion_started" => "war",
        "nation_founded" | "nation_restored" | "alliance_formed" | "vassal_established" => "rise",
        "nation_destroyed" | "leader_died" | "family_fate" | "alliance_dissolved" => "fall",
        _ => "calm",
    }
}

fn should_narrate(event: &Value) -> bool {
    let important = event.get("important").and_then(|v| v.as_bool()).unwrap_or(false);
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
    important || EVENT_WHITELIST.contains(&kind)
}

fn ensure_sentence(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let last = trimmed.chars().last().unwrap_or('.');
    if matches!(last, '。' | '！' | '？' | '.' | '!' | '?') {
        trimmed.to_string()
    } else {
        format!("{trimmed}。")
    }
}

fn build_event_item(event: &Value) -> Option<NarrateItem> {
    let id = event.get("id").and_then(|v| v.as_str())?.to_string();
    let text = ensure_sentence(event.get("text").and_then(|v| v.as_str()).unwrap_or(""));
    if text.is_empty() {
        return None;
    }
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
    Some(NarrateItem {
        id,
        kind: "event".to_string(),
        text: format!("{}{}", prefix_for(&kind), text),
        tone: tone_for(&kind).to_string(),
        source: kind,
        time: now_ms(),
    })
}

fn build_macro_text(snapshot: &Value) -> Option<String> {
    let year = snapshot.get("year").and_then(|v| v.as_i64()).unwrap_or(0);
    let month = snapshot.get("month").and_then(|v| v.as_i64()).unwrap_or(0);
    let day = snapshot.get("day").and_then(|v| v.as_i64()).unwrap_or(0);
    let nations = snapshot.get("nations").and_then(|v| v.as_i64()).unwrap_or(0);
    let wars = snapshot.get("wars").and_then(|v| v.as_i64()).unwrap_or(0);
    if year == 0 && nations == 0 {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    if year != 0 {
        parts.push(format!("现在是{year}年{month}月{day}日。"));
    }
    parts.push(format!("天下共有{nations}个势力"));
    if wars > 0 {
        parts.push(format!("，{wars}场战争正在进行。"));
    } else {
        parts.push("，暂无战事，局势平稳。".to_string());
    }

    let top: Vec<(String, i64)> = snapshot
        .get("top")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(|v| v.as_str())?.to_string();
                    let count = item.get("provinces").and_then(|v| v.as_i64()).unwrap_or(0);
                    Some((name, count))
                })
                .collect()
        })
        .unwrap_or_default();

    if let Some((name, count)) = top.first() {
        parts.push(format!("版图最大的是{name}，共{count}省。"));
        let rest: Vec<String> = top
            .iter()
            .skip(1)
            .map(|(name, count)| format!("{name}{count}省"))
            .collect();
        if !rest.is_empty() {
            parts.push(format!("紧随其后的是{}。", rest.join("、")));
        }
    }

    Some(parts.concat())
}

// ═══════════════════════════════════════════════════════════════
// 轮询主循环
// ═══════════════════════════════════════════════════════════════

/// 后台常驻任务：每 2 秒推进一次解说节奏。
pub async fn run_loop(state: Arc<AppState>) {
    tokio::time::sleep(Duration::from_secs(4)).await;
    loop {
        tick(&state).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn tick(state: &Arc<AppState>) {
    let cfg = state.config_snapshot().narrator;
    if !cfg.enabled {
        // 关闭时丢弃进度，重新开启会重新播种，不会补播历史
        let mut rt = state.narrator.lock().unwrap();
        rt.reset();
        rt.speaking = false;
        return;
    }
    if !state.connected.load(Ordering::SeqCst) {
        return;
    }

    // 换图 / 刷新页面后历史重置，需要重新播种
    let generation = state
        .generation
        .lock()
        .unwrap()
        .as_ref()
        .map(|v| v.to_string())
        .unwrap_or_default();
    {
        let mut rt = state.narrator.lock().unwrap();
        if rt.generation.as_deref() != Some(generation.as_str()) {
            rt.generation = Some(generation);
            rt.last_macro_at = 0;
            rt.reset();
        }
        if rt.speaking {
            return;
        }
    }

    let expr = JS_HISTORY.replace("__LIMIT__", &HISTORY_LIMIT.to_string());
    let events = match state.game.run(expr).await {
        Ok(Value::Array(list)) => list,
        Ok(_) => return,
        Err(err) => {
            state.narrator.lock().unwrap().last_error = Some(err);
            return;
        }
    };

    let mut fresh: Vec<NarrateItem> = Vec::new();
    {
        let mut rt = state.narrator.lock().unwrap();
        if !rt.seeded {
            for event in &events {
                if let Some(id) = event.get("id").and_then(|v| v.as_str()) {
                    rt.remember(id);
                }
            }
            rt.seeded = true;
            rt.last_macro_at = 0;
        } else {
            for event in &events {
                let Some(id) = event.get("id").and_then(|v| v.as_str()) else { continue };
                if rt.is_seen(id) {
                    continue;
                }
                rt.remember(id);
                if !should_narrate(event) {
                    continue;
                }
                if let Some(item) = build_event_item(event) {
                    fresh.push(item);
                }
            }
        }
        for item in fresh {
            rt.pending.push_back(item);
            while rt.pending.len() > PENDING_LIMIT {
                rt.pending.pop_front();
            }
        }
    }

    // 快讯优先：两条之间至少间隔 event_gap 秒
    let gap = (cfg.event_gap.max(1) as i64) * 1000;
    let next_event = {
        let mut rt = state.narrator.lock().unwrap();
        if !rt.pending.is_empty() && now_ms() - rt.last_spoken_at >= gap {
            let item = rt.pending.pop_front();
            if item.is_some() {
                rt.speaking = true;
                rt.last_spoken_at = now_ms();
            }
            item
        } else {
            None
        }
    };
    if let Some(item) = next_event {
        announce(state, &cfg, item).await;
        return;
    }

    // 宏观局势：没有待播快讯时按间隔播报
    let macro_due = {
        let rt = state.narrator.lock().unwrap();
        cfg.macro_interval > 0
            && rt.pending.is_empty()
            && now_ms() - rt.last_macro_at >= (cfg.macro_interval as i64) * 1000
    };
    if !macro_due {
        return;
    }

    let expr = JS_MACRO.replace("__TOP__", &MACRO_TOP.to_string());
    match state.game.run(expr).await {
        Ok(snapshot) => {
            if let Some(text) = build_macro_text(&snapshot) {
                let item = NarrateItem {
                    id: format!("macro-{}", now_ms()),
                    kind: "macro".to_string(),
                    text,
                    tone: "calm".to_string(),
                    source: String::new(),
                    time: now_ms(),
                };
                {
                    let mut rt = state.narrator.lock().unwrap();
                    rt.last_macro_at = now_ms();
                    rt.last_spoken_at = now_ms();
                    rt.speaking = true;
                }
                announce(state, &cfg, item).await;
            } else {
                state.narrator.lock().unwrap().last_macro_at = now_ms();
            }
        }
        Err(err) => {
            let mut rt = state.narrator.lock().unwrap();
            rt.last_macro_at = now_ms();
            rt.last_error = Some(err);
        }
    }
}

/// 推送到前端并（可选）语音播报。调用前 `speaking` 已置为 true。
async fn announce(state: &Arc<AppState>, cfg: &NarratorConfig, item: NarrateItem) {
    {
        let mut rt = state.narrator.lock().unwrap();
        rt.items.push_back(item.clone());
        while rt.items.len() > ITEM_LIMIT {
            rt.items.pop_front();
        }
    }
    state.emit_custom("fms-narrate", &item);

    if cfg.voice {
        match speak(state, cfg, &item.text).await {
            Ok(()) => state.narrator.lock().unwrap().last_error = None,
            Err(err) => state.narrator.lock().unwrap().last_error = Some(err),
        }
    }
    state.narrator.lock().unwrap().speaking = false;
}

/// 合成 + 播放，播放结束才返回。v2 用系统语音，一次调用即完成合成与播放。
async fn speak(state: &Arc<AppState>, cfg: &NarratorConfig, text: &str) -> Result<(), String> {
    // 语速 0.5–2.0 → SAPI 的 -10..10
    let rate = ((cfg.speed_factor() - 1.0) * 6.0).round() as i32;
    crate::show::tts::speak(state, text, rate).await
}

/// 测试播报：`text` 为空时用当前宏观局势生成一段解说词。
pub async fn preview(state: &Arc<AppState>, text: String) -> Result<NarrateItem, String> {
    let cfg = state.config_snapshot().narrator;
    let text = if text.trim().is_empty() {
        // 试听主要用来听音色，没连游戏也该能听到声音
        if !state.connected.load(Ordering::SeqCst) {
            "北狄三十万铁骑南下，大梁北境三城同日告急。".to_string()
        } else {
            let expr = JS_MACRO.replace("__TOP__", &MACRO_TOP.to_string());
            let snapshot = state.game.run(expr).await?;
            build_macro_text(&snapshot).ok_or_else(|| "暂无局势数据".to_string())?
        }
    } else {
        ensure_sentence(&text)
    };
    let item = NarrateItem {
        id: format!("test-{}", now_ms()),
        kind: "test".to_string(),
        text,
        tone: "test".to_string(),
        source: String::new(),
        time: now_ms(),
    };
    {
        let mut rt = state.narrator.lock().unwrap();
        if rt.speaking {
            return Err("正在播报中，请稍候".to_string());
        }
        rt.speaking = true;
        rt.items.push_back(item.clone());
        while rt.items.len() > ITEM_LIMIT {
            rt.items.pop_front();
        }
    }
    state.emit_custom("fms-narrate", &item);
    // 试听就是要听声音，不受「语音播报」开关影响
    let result = speak(state, &cfg, &item.text).await;
    {
        let mut rt = state.narrator.lock().unwrap();
        rt.speaking = false;
        rt.last_error = result.as_ref().err().cloned();
    }
    result.map(|_| item)
}

/// 清空已播解说列表（不动配置）。
pub fn clear(state: &Arc<AppState>) {
    state.narrator.lock().unwrap().items.clear();
}

