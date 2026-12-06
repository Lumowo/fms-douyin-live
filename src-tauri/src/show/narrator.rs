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
    /// 重要度 0/1/2，决定插队、间隔与丢弃顺序
    #[serde(default)]
    pub tier: u8,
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
    /// 上一条播出去的事件类型与时间，用于压掉同类型刷屏
    last_source: String,
    last_source_at: i64,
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

// ═══════════════════════════════════════════════════════════════
// 播报分级
//
// 21 种事件全都「同等重要」是直播里最伤节奏的事：贸易协定和灭国抢同一个话筒，
// 观众等到的是流水账。这里给每种事件分三档，配合「播报密度」过滤，
// 并且让重要事件能插到队头、能压缩间隔。
// ═══════════════════════════════════════════════════════════════

/// 2 = 震撼（改朝换代级）、1 = 要事、0 = 普通
fn tier_of(kind: &str, important: bool) -> u8 {
    if important {
        return 2;
    }
    match kind {
        "nation_destroyed" | "capital_fallen" | "capital_fall_civil_war" | "war_declared"
        | "civil_war_started" | "vassal_rebellion_started" | "war_ended" => 2,
        "nation_founded" | "nation_restored" | "peace_settled" | "state_reformed"
        | "dynasty_changed" | "leader_died" | "rebellion_started" | "alliance_formed"
        | "alliance_dissolved" | "vassal_established" | "election_held" | "leader_appointed" => 1,
        _ => 0,
    }
}

/// 播报密度对应的最低档位
fn min_tier(level: &str) -> u8 {
    match level {
        "all" => 0,
        "major" => 2,
        _ => 1,
    }
}

/// 同一类事件在这个窗口内只播一条（连续宣战刷屏时保一条，别念成流水账）
const SAME_KIND_WINDOW_MS: i64 = 6000;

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

fn should_narrate(event: &Value, level: &str) -> bool {
    let important = event.get("important").and_then(|v| v.as_bool()).unwrap_or(false);
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if !important && !EVENT_WHITELIST.contains(&kind) {
        return false;
    }
    tier_of(kind, important) >= min_tier(level)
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
    let important = event.get("important").and_then(|v| v.as_bool()).unwrap_or(false);
    Some(NarrateItem {
        id,
        kind: "event".to_string(),
        text: format!("{}{}", prefix_for(&kind), text),
        tone: tone_for(&kind).to_string(),
        source: kind.clone(),
        time: now_ms(),
        tier: tier_of(&kind, important),
    })
}

/// 插入待播队列：重要的排前面（同级保持先来先播）。
fn enqueue(pending: &mut VecDeque<NarrateItem>, item: NarrateItem) {
    let pos = pending.iter().position(|q| q.tier < item.tier);
    match pos {
        Some(index) => pending.insert(index, item),
        None => pending.push_back(item),
    }
    // 队列满了丢最不重要的那条，而不是丢最早的——宁可漏报贸易协定，也别漏报灭国
    while pending.len() > PENDING_LIMIT {
        if let Some((index, _)) = pending.iter().enumerate().min_by_key(|(i, q)| (q.tier, *i)) {
            pending.remove(index);
        } else {
            break;
        }
    }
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
                if !should_narrate(event, &cfg.narrate_level) {
                    continue;
                }
                let Some(item) = build_event_item(event) else { continue };
                // 同类型刷屏只保一条：连续宣战、连续同盟不至于念成流水账
                if item.tier < 2 {
                    let same_in_queue = rt.pending.iter().any(|q| q.source == item.source);
                    let same_recent = rt.last_source == item.source
                        && now_ms() - rt.last_source_at < SAME_KIND_WINDOW_MS;
                    if same_in_queue || same_recent {
                        continue;
                    }
                }
                enqueue(&mut rt.pending, item);
            }
        }
    }

    // 快讯优先：间隔按重要度打折，震撼级事件不等满 gap（宣战要立刻开口）
    let gap = (cfg.event_gap.max(1) as i64) * 1000;
    let next_event = {
        let mut rt = state.narrator.lock().unwrap();
        let ready = rt
            .pending
            .front()
            .map(|q| {
                let wait = if q.tier >= 2 {
                    (gap / 3).max(1200)
                } else {
                    gap
                };
                now_ms() - rt.last_spoken_at >= wait
            })
            .unwrap_or(false);
        if ready {
            let item = rt.pending.pop_front();
            if let Some(ref it) = item {
                rt.speaking = true;
                rt.last_spoken_at = now_ms();
                rt.last_source = it.source.clone();
                rt.last_source_at = now_ms();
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
                    tier: 0,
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
        tier: 2,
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

/// 观众动作 / 开播收播的「现场稿件」：插到队头，等当前这句念完就播。
///
/// 和游戏事件的差别是：这是直播里观众自己干的事，必须优先、必须带名字，
/// 否则「花了钱看不出发生了什么」。
pub fn queue_viewer(state: &Arc<AppState>, text: String, tone: &str) -> bool {
    let cfg = state.config_snapshot().narrator;
    if !cfg.enabled || text.trim().is_empty() {
        return false;
    }
    let item = NarrateItem {
        id: format!("live-{}", now_ms()),
        kind: "viewer".to_string(),
        text: ensure_sentence(&text),
        tone: tone.to_string(),
        source: "viewer".to_string(),
        time: now_ms(),
        tier: 2,
    };
    let mut rt = state.narrator.lock().unwrap();
    // 插到队头：观众刚花了钱，不能排在贸易协定后面
    rt.pending.push_front(item);
    while rt.pending.len() > PENDING_LIMIT {
        rt.pending.pop_back();
    }
    true
}

/// 清空已播解说列表（不动配置）。
pub fn clear(state: &Arc<AppState>) {
    state.narrator.lock().unwrap().items.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(kind: &str, important: bool) -> Value {
        json!({ "id": format!("e-{kind}-{important}"), "type": kind, "text": kind, "important": important })
    }

    #[test]
    fn tier_grades_events() {
        assert_eq!(tier_of("war_declared", false), 2, "宣战是震撼级");
        assert_eq!(tier_of("nation_destroyed", false), 2, "灭国是震撼级");
        assert_eq!(tier_of("alliance_formed", false), 1, "同盟是要事");
        assert_eq!(tier_of("trade_agreement_signed", false), 0, "贸易协定是普通");
        assert_eq!(tier_of("trade_agreement_signed", true), 2, "游戏标了 important 就抬到最高");
    }

    #[test]
    fn level_filters_by_tier() {
        // all：三种都播
        assert!(should_narrate(&ev("trade_agreement_signed", false), "all"));
        assert!(should_narrate(&ev("alliance_formed", false), "all"));
        assert!(should_narrate(&ev("war_declared", false), "all"));
        // important（默认）：贸易协定不播
        assert!(!should_narrate(&ev("trade_agreement_signed", false), "important"));
        assert!(should_narrate(&ev("alliance_formed", false), "important"));
        // major：只播震撼级
        assert!(!should_narrate(&ev("alliance_formed", false), "major"));
        assert!(should_narrate(&ev("war_declared", false), "major"));
    }

    #[test]
    fn whitelist_still_applies() {
        assert!(!should_narrate(&ev("something_unknown", false), "all"));
        assert!(should_narrate(&ev("something_unknown", true), "all"));
    }

    #[test]
    fn queue_puts_big_news_first_and_drops_smallest() {
        let mk = |id: &str, tier: u8, source: &str| NarrateItem {
            id: id.to_string(),
            kind: "event".to_string(),
            text: id.to_string(),
            tone: "calm".to_string(),
            source: source.to_string(),
            time: 0,
            tier,
        };
        let mut q: VecDeque<NarrateItem> = VecDeque::new();
        enqueue(&mut q, mk("trade", 0, "trade_agreement_signed"));
        enqueue(&mut q, mk("ally", 1, "alliance_formed"));
        enqueue(&mut q, mk("war", 2, "war_declared"));
        assert_eq!(q.front().map(|i| i.id.as_str()), Some("war"), "宣战要插到队头");

        // 塞满后，被丢掉的应该是最不重要的那条
        for n in 0..PENDING_LIMIT + 3 {
            enqueue(&mut q, mk(&format!("war{n}"), 2, "war_declared"));
        }
        assert_eq!(q.len(), PENDING_LIMIT);
        assert!(q.iter().all(|i| i.tier == 2), "普通事件应被挤出去，而不是把宣战挤掉");
    }
}

