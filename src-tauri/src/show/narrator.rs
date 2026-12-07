//! 解说：定时拉取游戏历史事件与宏观局势，按规则生成中文解说词，
//! 交给 `show::tts`（系统语音）念出来，同时把文案推给前端弹气泡。
//!
//! 事件文本直接采用游戏 `historyTimeline` 里已本地化的 `text`（如「魏国向蜀国宣战」），
//! 这里只做筛选、加语气前缀和播报节奏控制，不接大模型。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::{now_ms, AppState, FmsEvent, NarratorConfig};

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

/// 冷场时用的串场词：不讲具体事实，只维持「台上有人在讲」的存在感。
/// 宁可说一句有画面感的空话，也别让直播间静三十秒。
const IDLE_LINES: &[&str] = &[
    "地图静得像一张旧画，可谁都知道，画里的刀还没收。",
    "这会儿没人吭声，安静得能听见粮车压过土路。",
    "天下太平，这四个字，向来是最贵的。",
    "各位别急着走，好戏总在灯将尽的时候。",
    "疆界画得笔直，人心可从来没直过。",
    "有人在磨刀，有人在数粮，还有人只是在等。",
    "风过边境，旗子响了一声，又安静了。",
    "这一局打到这儿，比的不是兵，是谁更沉得住气。",
    "史官搁了笔，说：再等等，马上有得写。",
    "茶续上，火别灭，故事还在后头。",
];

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
    /// 节目效果标记：war / rise / fall（空表示不触发音效与字幕条）
    #[serde(default)]
    pub fx: String,
    /// 镜头聚焦到的势力名（字幕条的落款）
    #[serde(default)]
    pub focus: String,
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
    /// 每种事件上一次用过的开场说法（避免同一件事连着用同一句）
    prefix_last: HashMap<String, usize>,
    /// 宏观播报的句式轮换游标
    macro_seq: usize,
    /// 上一次真的开口的时间（冷场检测用）
    last_activity_at: i64,
    /// 串场词的轮换游标与上一次用过的那条
    idle_seq: usize,
    idle_last: usize,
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
        self.prefix_last.clear();
        self.macro_seq = 0;
        self.last_activity_at = 0;
        self.idle_seq = 0;
        self.idle_last = usize::MAX;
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


/// 同一类事件在这个窗口内只播一条（连续宣战刷屏时保一条，别念成流水账）
const SAME_KIND_WINDOW_MS: i64 = 6000;

/// 每种事件的 3 种开场说法：同一件事反复发生时换着说，直播里才不会像复读机。
/// 空串表示直接念事件原文（有的原文本身够有气势，不必再加前缀）。
fn prefix_variants(kind: &str) -> &'static [&'static str] {
    // 每条开场都得是能独立站住的短句：自己收句号，不挂半句。
    // 语气偏文人看戏：有点感慨，有点打趣，别像念公告。
    match kind {
        "war_declared" => &["烽火又起，天下不安。", "刀兵相见，礼数就免了。", "又一封战书，拍在案上。"],
        "war_ended" => &["鼓声停了，人也累了。", "烟尘落定，各回各家。", "仗打完了，账慢慢算。"],
        "peace_settled" => &["笔墨替了刀剑。", "两家在案前坐下，茶还热着。", "干戈化玉帛，难得。"],
        "capital_fallen" | "capital_fall_civil_war" => {
            &["城门开了，王旗倒了。", "王城易手，宫墙换了主人。", "都城破了，史官连夜改笔。"]
        }
        "nation_destroyed" => &["又一国，名字从地图上抹了。", "宗庙塌了，香火断了。", "山河改名，旧主无声。"],
        "nation_founded" | "nation_restored" => {
            &["新旗立起来，颜色还没晒旧。", "乱世里，又多一个名字。", "亡国的旧号，居然又亮了。"]
        }
        "rebellion_started" | "civil_war_started" | "vassal_rebellion_started" => {
            &["后院起火，火光映着宫墙。", "自家刀口向内，最伤。", "内乱一起，谁也说不清谁反了。"]
        }
        "leader_died" => &["王座空了，烛火还在摇。", "一代人退场，帘子落下。", "谥号未定，人已入土。"],
        "leader_appointed" => &["新君登阶，脚步还轻。", "权柄换了手，旧臣都在观望。", "换了个人，坐那把椅子。"],
        "alliance_formed" => &["两家的手，终于握在一处。", "盟书一签，酒也喝了。", "从此同进同退，说得好听。"],
        "alliance_dissolved" => &["盟书撕了，酒也凉了。", "昨日的兄弟，今日的对手。", "背过身去，各自磨刀。"],
        "vassal_established" => &["一方低了头，自称臣。", "大哥收了小弟，规矩立起来。", "旗子还在，主人换了。"],
        "state_reformed" => &["旧法撤了，新法贴满城门。", "变法如换血，疼是免不了的。", "条文改了，人心还悬着。"],
        "dynasty_changed" => &["旧朝落幕，新朝开张。", "换了国号，也换了忌讳。", "殿上的匾额，重新写了。"],
        "election_held" => &["票投完了，尘埃落地。", "吵了一整年，总算选出来了。", "数票的手在抖，看票的心更抖。"],
        "family_fate" => &["一家子的兴衰，写进一页纸。", "门楣或高或低，都是命。", "世家恩怨，又添一笔。"],
        "trade_agreement_signed" => &["商队出关，驼铃响起来了。", "两边落了笔，货就能走了。", "生意谈成，比打仗划算。"],
        _ => &["", "消息传来，茶还没凉。", "前线急报，字迹潦草。"],
    }
}

/// 震撼级事件念完之后补的一句“反应”，让播报有落点而不是干巴巴报事实。
fn tail_variants(tone: &str) -> &'static [&'static str] {
    match tone {
        "war" => &["这一战，避不开了。", "接下来，就看谁的粮先断。", "地图要变色了。"],
        "rise" => &["这盘棋，又多一颗子。", "有人要抬头了。", "风向，变了。"],
        "fall" => &["一个时代，就这么翻过去了。", "旧名字被划掉，新名字还没写稳。", "史书上，只留一行。"],
        _ => &["记下来。", "且看下文。", "茶还热着，故事没完。"],
    }
}
fn hash64(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 抽一条开场说法：和上一次用的不同（同类型连着来时一定换句）。
fn pick_variant(rt: &mut NarratorRuntime, kind: &str, seed: u64) -> usize {
    let len = prefix_variants(kind).len();
    if len <= 1 {
        rt.prefix_last.insert(kind.to_string(), 0);
        return 0;
    }
    let mut index = (seed as usize) % len;
    if rt.prefix_last.get(kind) == Some(&index) {
        index = (index + 1) % len;
    }
    rt.prefix_last.insert(kind.to_string(), index);
    index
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

/// 全部可播事件类型 + 观众互动，作为「全开」的默认值。
pub fn default_types() -> Vec<String> {
    let mut list: Vec<String> = EVENT_WHITELIST.iter().map(|k| k.to_string()).collect();
    list.push(VIEWER_KEY.to_string());
    list
}

/// 观众互动（进场、礼物）在类型表里的伪键
pub const VIEWER_KEY: &str = "viewer";

fn should_narrate(event: &Value, types: &[String]) -> bool {
    let important = event.get("important").and_then(|v| v.as_bool()).unwrap_or(false);
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if !important && !EVENT_WHITELIST.contains(&kind) {
        return false;
    }
    // 播不播只看勾选：勾了就播，没勾就不播（宏观局势照旧）。
    // 游戏临时标记的项目（类型不在白名单里）没法单独勾选，当作「大局必播」放行。
    if EVENT_WHITELIST.contains(&kind) && !types.iter().any(|t| t == kind) {
        return false;
    }
    true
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

/// 从句开头的连词：念出来像在读剧本，全去掉。
const CLAUSE_CONNECTIVES: &[&str] = &[
    "因为", "由于", "所以", "因此", "于是", "随后", "接着", "并且", "而且", "但是", "不过",
    "然而", "同时", "另外", "此外", "而",
];

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF)
        || matches!(
            c,
            '，' | '。' | '、' | '；' | '：' | '！' | '？' | '（' | '）' | '《' | '》' | '“' | '”'
        )
}

/// 游戏文案里「安庆市 的首都 东至县 陷落于 滁州市」这种汉字间空格，
/// 念出来会一顿一顿的，一律挤掉；数字和英文之间的空格保留。
fn squeeze_cjk_spaces(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' {
            let prev = i.checked_sub(1).map(|j| chars[j]);
            let next = chars.get(i + 1).copied();
            if prev.map(is_cjk).unwrap_or(false) || next.map(is_cjk).unwrap_or(false) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// 「宿州市的首都宿州市陷落于滁州市」——国都和国同名时念着绕口，
/// 收成「宿州市的国都陷落于滁州市」。
fn dedupe_capital_name(text: &str) -> String {
    let mut s = text.to_string();
    while let Some(pos) = s.find("的首都") {
        let head: Vec<char> = s[..pos].chars().collect();
        let tail: Vec<char> = s[pos + "的首都".len()..].chars().collect();
        let mut matched = 0;
        let max = 6.min(head.len()).min(tail.len());
        for len in (2..=max).rev() {
            if head[head.len() - len..] == tail[..len] {
                matched = len;
                break;
            }
        }
        if matched == 0 {
            break;
        }
        let head_str: String = head.iter().collect();
        let tail_str: String = tail[matched..].iter().collect();
        s = format!("{head_str}的国都{tail_str}");
    }
    s
}

/// 把游戏原始事件文本整理成一句「有头有尾、不带因果词」的播报。
///
/// 游戏文案常写成「因为……，某国……」「……，因此……」这种解释性长句；
/// 直播口播要的是干脆的报幕：谁、干了什么、结果如何。
/// 这里按标点切句切分句，丢掉连词和「因为……」的解释段，最后统一收句号。
fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

/// 游戏没给中文报文时，按事件类型补一句「有头有尾」的中文报幕。
fn zh_fallback(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "family_fate" => "一页家谱翻过去，某一家的名字换了行。",
        "nation_founded" => "一面新旗立了起来，史书又添一行。",
        "nation_restored" => "旧旗重新挂回去，只是人换了一批。",
        "leader_appointed" => "位子换了人坐，礼数照旧。",
        "leader_died" => "灯灭了，位子空出来。",
        "election_held" => "票投完了，名字定在纸上。",
        "state_reformed" => "旧章程撕了，新条文贴上门。",
        "dynasty_changed" => "牌匾换了字，底下的官还在。",
        "trade_agreement_signed" => "两家的货又能过境了，税照收。",
        "alliance_formed" => "两家把绳子系到一处，先看着。",
        "alliance_dissolved" => "绳子解了，各走各的路。",
        _ => return None,
    })
}

fn polish_event_text(raw: &str) -> Option<String> {
    let normalized = dedupe_capital_name(&squeeze_cjk_spaces(
        &raw.trim()
            .replace("……", "。")
            .replace("...", "。")
            .replace('…', "。"),
    ));
    let mut sentences: Vec<String> = Vec::new();
    for sentence in normalized.split(|c: char| matches!(c, '。' | '！' | '？' | '；' | '!' | '?' | ';')) {
        let mut clauses: Vec<String> = Vec::new();
        for clause in sentence.split(|c: char| c == '，' || c == ',') {
            let mut piece = clause.trim();
            if piece.is_empty() {
                continue;
            }
            // 连词可能叠着出现（「但是随后」），剥到没有为止
            loop {
                let mut hit = false;
                for con in CLAUSE_CONNECTIVES {
                    if let Some(rest) = piece.strip_prefix(con) {
                        piece = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '，' || c == ',');
                        hit = true;
                    }
                }
                if !hit {
                    break;
                }
            }
            // 句子中间的「因为…」是解释，整段砍掉，只留前半句的主干
            if let Some(pos) = piece.find("因为") {
                piece = piece[..pos].trim_end_matches(|c: char| c.is_whitespace() || c == '、');
            }
            if piece.chars().count() < 2 {
                continue;
            }
            clauses.push(piece.to_string());
        }
        if !clauses.is_empty() {
            sentences.push(clauses.join("，"));
        }
    }
    if sentences.is_empty() {
        return None;
    }
    let mut out = sentences.join("。");
    if !out.ends_with('。') {
        out.push('。');
    }
    // 太碎的残句宁可不说，也别播半句
    if out.chars().count() < 6 {
        return None;
    }
    Some(squeeze_cjk_spaces(&out))
}

fn build_event_item(rt: &mut NarratorRuntime, event: &Value) -> Option<NarrateItem> {
    let id = event.get("id").and_then(|v| v.as_str())?.to_string();
    // 游戏原文先洗干净：去因果词、补全句
    let text = polish_event_text(event.get("text").and_then(|v| v.as_str()).unwrap_or(""))?;
    if text.is_empty() {
        return None;
    }
    let kind = event.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
    // 有些事件游戏只给英文键名（「family · founded」），照念出去像系统报错；
    // 认得的类型换一句中文报幕，认不得的宁可不说，也不念这串字母。
    let text = if contains_cjk(&text) {
        text
    } else {
        match zh_fallback(&kind) {
            Some(line) => line.to_string(),
            None => return None,
        }
    };
    let important = event.get("important").and_then(|v| v.as_bool()).unwrap_or(false);
    let tier = tier_of(&kind, important);
    let tone = tone_for(&kind);

    // 同一件事每次换一种说法：开场句随机抽，且不与上次重复
    let seed = hash64(&id) ^ (now_ms() as u64);
    let index = pick_variant(rt, &kind, seed);
    let prefix = prefix_variants(&kind).get(index).copied().unwrap_or("");
    let mut spoken = format!("{prefix}{text}");
    // 震撼级事件隔一次补一句反应，节奏有落点又不至于每条都拖长
    if tier >= 2 && seed % 2 == 0 {
        let tails = tail_variants(tone);
        if !tails.is_empty() {
            spoken.push_str(tails[(seed >> 7) as usize % tails.len()]);
        }
    }

    Some(NarrateItem {
        id,
        kind: "event".to_string(),
        text: spoken,
        tone: tone.to_string(),
        source: kind,
        time: now_ms(),
        tier,
        // 只有震撼级才配音效与字幕条：满屏弹字幕等于没有字幕
        fx: if tier >= 2 { tone.to_string() } else { String::new() },
        focus: String::new(),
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

fn build_macro_text(snapshot: &Value, seq: usize) -> Option<String> {
    let year = snapshot.get("year").and_then(|v| v.as_i64()).unwrap_or(0);
    let month = snapshot.get("month").and_then(|v| v.as_i64()).unwrap_or(0);
    let day = snapshot.get("day").and_then(|v| v.as_i64()).unwrap_or(0);
    let nations = snapshot.get("nations").and_then(|v| v.as_i64()).unwrap_or(0);
    let wars = snapshot.get("wars").and_then(|v| v.as_i64()).unwrap_or(0);
    if year == 0 && nations == 0 {
        return None;
    }

    // 宏观播报每隔一会儿就来一次，句式必须轮着说，否则一次直播要听同一段几十遍
    let pick = |list: &[&str]| list[seq % list.len()].to_string();

    let mut parts: Vec<String> = Vec::new();
    if year != 0 {
        parts.push(format!(
            "{}",
            pick(&[
                "现在是{year}年{month}月{day}日。",
                "日历翻到{year}年{month}月{day}日。",
                "{year}年{month}月{day}，这盘棋又走了一步。",
            ])
            .replace("{year}", &year.to_string())
            .replace("{month}", &month.to_string())
            .replace("{day}", &day.to_string())
        ));
    }
    parts.push(
        pick(&["天下共有{nations}个势力", "{nations}面旗，还在风里", "数一数，图上还有{nations}家"])
            .replace("{nations}", &nations.to_string()),
    );
    if wars > 0 {
        parts.push(
            pick(&[
                "，{wars}处烽火正旺。",
                "，{wars}条战线还热着。",
                "，同时有{wars}场仗在打。",
            ])
            .replace("{wars}", &wars.to_string()),
        );
    } else {
        parts.push(pick(&["，暂无战事，难得清静。", "，刀都收着，天下太平。", "，四境无警，风平浪静。"]));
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
        parts.push(
            pick(&[
                "版图最大的是{name}，{count}省在手。",
                "{name}坐拥{count}省，稳坐头把交椅。",
                "头名还是{name}，{count}省，一时无人撼动。",
            ])
            .replace("{name}", name)
            .replace("{count}", &count.to_string()),
        );
        let rest: Vec<String> = top
            .iter()
            .skip(1)
            .map(|(name, count)| format!("{name}{count}省"))
            .collect();
        if !rest.is_empty() {
            parts.push(
                pick(&["紧随其后的是{}。", "后面排着{}。", "第二梯队：{}。"])
                    .replace("{}", &rest.join("、")),
            );
        }
    }

    Some(parts.concat())
}

// ═══════════════════════════════════════════════════════════════
// 轮询主循环
// ═══════════════════════════════════════════════════════════════

/// 后台常驻任务：每 1 秒推进一次解说节奏（拖到 2 秒，战报就跟不上画面了）。
pub async fn run_loop(state: Arc<AppState>) {
    tokio::time::sleep(Duration::from_secs(4)).await;
    loop {
        tick(&state).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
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
            // 冷场检测从现在起算，别刚开启解说就先来一句串场词
            rt.last_activity_at = now_ms();
        } else {
            for event in &events {
                let Some(id) = event.get("id").and_then(|v| v.as_str()) else { continue };
                if rt.is_seen(id) {
                    continue;
                }
                rt.remember(id);
                if !should_narrate(event, &cfg.narrate_types) {
                    continue;
                }
                let Some(item) = build_event_item(&mut rt, event) else { continue };
                // 同一条战报也灌进「事件流」：面板不能只有系统消息和礼物
                let feed_kind = match item.tone.as_str() {
                    "war" => "war",
                    "rise" => "rise",
                    "fall" => "fall",
                    _ => "court",
                };
                state.push_event(FmsEvent::new(feed_kind, item.text.clone()));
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

    // 快讯要跟着画面走：间隔只当作「别抢话」的下限，不再当固定节拍。
    // 震撼级几乎立刻开口，其余也压在 1~2 秒内，念不完自然由 speaking 挡住下一条。
    let gap = (cfg.event_gap.max(1) as i64) * 1000;
    let next_event = {
        let mut rt = state.narrator.lock().unwrap();
        let ready = rt
            .pending
            .front()
            .map(|q| {
                let wait = match q.tier {
                    2 => 400,
                    1 => gap.clamp(600, 1500),
                    // 小事按主播设的间隔攒着念，别为一条贸易协定打断战报
                    _ => gap,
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

    // 冷场补白：安静太久了，抛一句串场词把节奏接住（宏观播报之前先垫一句，别干等下一个整点）
    let idle_due = {
        let rt = state.narrator.lock().unwrap();
        cfg.idle_interval > 0
            && rt.pending.is_empty()
            && rt.last_activity_at > 0
            && now_ms() - rt.last_activity_at >= (cfg.idle_interval as i64) * 1000
    };
    if idle_due {
        let line = {
            let mut rt = state.narrator.lock().unwrap();
            next_idle_line(&mut rt)
        };
        if let Some(text) = line {
            let item = NarrateItem {
                id: format!("idle-{}", now_ms()),
                kind: "idle".to_string(),
                text,
                tone: "calm".to_string(),
                source: "idle".to_string(),
                time: now_ms(),
                tier: 0,
                fx: String::new(),
                focus: String::new(),
            };
            {
                let mut rt = state.narrator.lock().unwrap();
                rt.last_spoken_at = now_ms();
                rt.speaking = true;
            }
            announce(state, &cfg, item).await;
            return;
        }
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
    let macro_seq = {
        let mut rt = state.narrator.lock().unwrap();
        let seq = rt.macro_seq;
        rt.macro_seq = rt.macro_seq.wrapping_add(1);
        seq
    };
    match state.game.run(expr).await {
        Ok(snapshot) => {
            if let Some(text) = build_macro_text(&snapshot, macro_seq) {
                let item = NarrateItem {
                    id: format!("macro-{}", now_ms()),
                    kind: "macro".to_string(),
                    text,
                    tone: "calm".to_string(),
                    source: String::new(),
                    time: now_ms(),
                    tier: 0,
                    fx: String::new(),
                    focus: String::new(),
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

/// 从解说词里认出「这条新闻说的是哪个势力」，用来切镜头。
///
/// 事件文本是游戏本地化的自然语言（「魏国向蜀国宣战」），没有 id，只能拿势力名去比。
/// 默认取文中**最后出现**的名字（被动作的一方才是看点）；
/// 但「灭亡」类要取**开头**那个——最后出现的往往正是刚死掉的势力，镜头推过去只有一片空白。
async fn resolve_focus(state: &Arc<AppState>, text: &str, source: &str) -> Option<(String, u64)> {
    let cards = state.board.cards(&state.game.bridge, 0, &[]).await.ok()?;
    let names: Vec<(String, String, u64)> = cards
        .into_iter()
        .filter(|card| !card.name.is_empty() && card.id != 0)
        .map(|card| (card.name, card.full_name, card.id))
        .collect();
    let prefer_first = matches!(source, "nation_destroyed" | "war_ended" | "annexed");
    pick_focus(text, &names, prefer_first)
}

/// 纯匹配逻辑（与游戏连接解耦，方便单测）：`names` 是 (短名, 全名, id)。
fn pick_focus(text: &str, names: &[(String, String, u64)], prefer_first: bool) -> Option<(String, u64)> {
    let mut best: Option<(usize, usize, String, u64)> = None; // (位置, 名字长度, 名字, id)
    for (name, full_name, id) in names {
        for needle in [full_name.as_str(), name.as_str()] {
            if needle.is_empty() {
                continue;
            }
            let Some(pos) = text.rfind(needle) else { continue };
            // 同一位置时更长的名字优先（别让「魏」抢了「魏国」）
            let better = match &best {
                None => true,
                Some((best_pos, best_len, _, _)) => {
                    let same = pos == *best_pos;
                    let pos_better = if prefer_first { pos < *best_pos } else { pos > *best_pos };
                    pos_better || (same && needle.len() > *best_len)
                }
            };
            if better {
                best = Some((pos, needle.len(), name.clone(), *id));
            }
        }
    }
    best.map(|(_, _, name, id)| (name, id))
}

/// 抽一条串场词：轮着来，且不与上一条重复。
fn next_idle_line(rt: &mut NarratorRuntime) -> Option<String> {
    if IDLE_LINES.is_empty() {
        return None;
    }
    let len = IDLE_LINES.len();
    let mut index = rt.idle_seq % len;
    if index == rt.idle_last && len > 1 {
        index = (index + 1) % len;
    }
    rt.idle_last = index;
    rt.idle_seq = index + 1;
    Some(IDLE_LINES[index].to_string())
}

/// 推送到前端并（可选）语音播报。调用前 `speaking` 已置为 true。
async fn announce(state: &Arc<AppState>, cfg: &NarratorConfig, mut item: NarrateItem) {
    // 震撼级事件的三件套之一：先把镜头推到当事势力，观众才看得见「哪儿出事了」
    if item.tier >= 2 && cfg.focus_on_event {
        if let Some((name, id)) = resolve_focus(state, &item.text, &item.source).await {
            item.focus = name;
            crate::live::focus_nation(state.clone(), id);
        }
    }
    {
        let mut rt = state.narrator.lock().unwrap();
        rt.items.push_back(item.clone());
        while rt.items.len() > ITEM_LIMIT {
            rt.items.pop_front();
        }
        rt.last_activity_at = now_ms();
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
            let seq = {
                let mut rt = state.narrator.lock().unwrap();
                let seq = rt.macro_seq;
                rt.macro_seq = rt.macro_seq.wrapping_add(1);
                seq
            };
            build_macro_text(&snapshot, seq).ok_or_else(|| "暂无局势数据".to_string())?
        }
    } else {
        // 试听也走同一套清洗：听到的就是真实播出时的句式
        polish_event_text(&text).unwrap_or_else(|| ensure_sentence(&text))
    };
    let item = NarrateItem {
        id: format!("test-{}", now_ms()),
        kind: "test".to_string(),
        text,
        tone: "test".to_string(),
        source: String::new(),
        time: now_ms(),
        tier: 2,
        fx: String::new(),
        focus: String::new(),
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
    // 观众互动也归主播开关管：不想念进场欢迎就把「观众互动」关掉
    if !cfg.narrate_types.iter().any(|t| t == VIEWER_KEY) {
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
        fx: String::new(),
        focus: String::new(),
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
    fn type_filter_picks_only_checked() {
        let only_war = vec!["war_declared".to_string()];
        assert!(should_narrate(&ev("war_declared", false), &only_war));
        assert!(
            !should_narrate(&ev("alliance_formed", false), &only_war),
            "没勾外交就不该播"
        );
        assert!(!should_narrate(&ev("war_declared", false), &[]), "一个都不勾＝不播");
    }

    #[test]
    fn event_text_gets_polished() {
        let clean = polish_event_text("因为边境纠纷，魏国向蜀国宣战。").expect("应能播");
        assert!(!clean.contains("因为"), "不能出现「因为」：{clean}");
        assert!(clean.contains("宣战"), "{clean}");
        assert!(clean.ends_with('。'), "{clean}");

        let clean = polish_event_text("魏国大举东进，因此蜀国全线告急。").expect("应能播");
        assert!(!clean.contains("因此"), "不能出现「因此」：{clean}");
        assert!(!clean.starts_with('，'), "不能以逗号开头：{clean}");

        let clean = polish_event_text("由于粮草不足，蜀国退守剑阁，随后双方罢兵。").expect("应能播");
        assert!(!clean.contains("由于") && !clean.contains("随后"), "{clean}");
        assert!(clean.ends_with('。'), "{clean}");

        assert!(polish_event_text("……").is_none(), "只剩标点不该播");
        assert!(polish_event_text("因为").is_none(), "只剩连词不该播");

        // 游戏真实句子的空格要挤掉，不然听着一顿一顿
        let clean = polish_event_text("王城易手，安庆市 的首都 东至县 陷落于 滁州市。").expect("应能播");
        assert!(!clean.contains(' '), "汉字间不应留空格：{clean}");
        assert!(clean.ends_with('。'), "{clean}");

        // 国都和国同名时收成「的国都」
        let clean = polish_event_text("都城破了，宿州市的首都宿州市陷落于滁州市。").expect("应能播");
        assert!(clean.contains("宿州市的国都陷落于滁州市"), "{clean}");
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
    fn whitelist_still_applies() {
        assert!(!should_narrate(&ev("something_unknown", false), &default_types()));
        // 类型不在白名单但被游戏标成重大：没法单独勾选，当作「大局必播」放行
        assert!(should_narrate(&ev("something_unknown", true), &default_types()));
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
            fx: String::new(),
            focus: String::new(),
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


// ═══════════════════════════════════════════════════════════════
// 文案变体自测
// ═══════════════════════════════════════════════════════════════

#[cfg(test)]
mod variant_tests {
    use super::*;
    use serde_json::json;

    fn event(id: &str, kind: &str) -> Value {
        json!({ "id": id, "type": kind, "text": "魏国向蜀国宣战。", "important": true })
    }

    #[test]
    fn 同种事件的开场句不会连着重复() {
        let mut rt = NarratorRuntime::default();
        let variants = prefix_variants("war_declared");
        let mut last: Option<&'static str> = None;
        for index in 0..40 {
            let item = build_event_item(&mut rt, &event(&format!("e{index}"), "war_declared")).unwrap();
            let used = variants
                .iter()
                .copied()
                .find(|prefix| !prefix.is_empty() && item.text.starts_with(prefix))
                .expect("必须命中某个开场说法");
            if let Some(prev) = last {
                assert_ne!(prev, used, "第 {index} 条和上一条用了同一句开场");
            }
            last = Some(used);
        }
    }

    #[test]
    fn 每条开场句都是完整短句() {
        for kind in EVENT_WHITELIST {
            for prefix in prefix_variants(kind) {
                if prefix.is_empty() {
                    continue;
                }
                assert!(
                    prefix.ends_with('。'),
                    "{kind} 的开场句「{prefix}」没有收句，念出来是半句"
                );
                assert!(!prefix.ends_with("，。"), "{kind}：「{prefix}」");
            }
        }
    }

    #[test]
    fn 三种说法都会被用到() {
        let mut rt = NarratorRuntime::default();
        let variants = prefix_variants("war_declared");
        let mut seen = std::collections::HashSet::new();
        for index in 0..40 {
            let item = build_event_item(&mut rt, &event(&format!("x{index}"), "war_declared")).unwrap();
            for prefix in variants {
                if !prefix.is_empty() && item.text.starts_with(prefix) {
                    seen.insert(*prefix);
                }
            }
        }
        assert_eq!(seen.len(), variants.len(), "3 种说法都该轮到");
    }

    #[test]
    fn 震撼级事件偶尔带反应句但普通事件不带() {
        let war_tails = tail_variants("war");
        let mut rt = NarratorRuntime::default();
        let mut with_tail = 0;
        for index in 0..40 {
            let item = build_event_item(&mut rt, &event(&format!("t{index}"), "war_declared")).unwrap();
            assert_eq!(item.tier, 2);
            if war_tails.iter().any(|tail| item.text.ends_with(tail)) {
                with_tail += 1;
            }
        }
        assert!(with_tail > 0, "震撼级该有反应句");
        assert!(with_tail < 40, "反应句不该每条都加");

        let mut calm = NarratorRuntime::default();
        let tails = tail_variants("calm");
        for index in 0..10 {
            let plain = json!({
                "id": format!("c{index}"), "type": "trade_agreement_signed",
                "text": "魏国向蜀国宣战。", "important": false
            });
            let item = build_event_item(&mut calm, &plain).unwrap();
            assert_eq!(item.tier, 0);
            assert!(
                !tails.iter().any(|tail| item.text.contains(tail)),
                "普通事件不该带反应句"
            );
            assert!(item.text.ends_with("宣战。"));
        }
    }

    #[test]
    fn 宏观播报句式会轮换() {
        let snapshot = json!({
            "year": 218, "month": 3, "day": 12,
            "nations": 7, "wars": 2,
            "top": [ {"name": "魏国", "provinces": 24}, {"name": "蜀国", "provinces": 18} ],
        });
        let texts: Vec<String> = (0..3).map(|seq| build_macro_text(&snapshot, seq).unwrap()).collect();
        assert_ne!(texts[0], texts[1]);
        assert_ne!(texts[1], texts[2]);
        assert!(texts[0].contains("218年3月12日"));
        assert!(texts[0].contains("7"));
        assert!(texts[0].contains("魏国"));
    }

    #[test]
    fn 镜头对准句子里最后提到的势力() {
        let names = vec![
            ("魏国".to_string(), "大魏".to_string(), 1u64),
            ("蜀国".to_string(), "季汉".to_string(), 2u64),
            ("吴国".to_string(), "东吴".to_string(), 3u64),
        ];
        // 宣战：被宣的一方才有看点
        assert_eq!(pick_focus("魏国向蜀国宣战。", &names, false).map(|v| v.1), Some(2));
        // 没提名字就不切镜头
        assert!(pick_focus("一支无名军队越过了边境。", &names, false).is_none());
        // 全名也算命中
        assert_eq!(pick_focus("东吴宣布中立。", &names, false).map(|v| v.1), Some(3));
    }

    #[test]
    fn 灭国事件把镜头给动手的那一方() {
        let names = vec![
            ("滁州市".to_string(), "滁州市".to_string(), 7u64),
            ("灵璧县".to_string(), "灵璧县".to_string(), 9u64),
        ];
        // 最后出现的往往正是刚死掉的势力，镜头推过去只剩一片空白
        assert_eq!(pick_focus("滁州市灭亡了灵璧县。", &names, false).map(|v| v.1), Some(9));
        assert_eq!(pick_focus("滁州市灭亡了灵璧县。", &names, true).map(|v| v.1), Some(7));
    }

    #[test]
    fn 串场词轮换且不连读同一条() {
        let mut rt = NarratorRuntime::default();
        let mut last = String::new();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..IDLE_LINES.len() * 3 {
            let line = next_idle_line(&mut rt).expect("应有串场词");
            assert_ne!(line, last, "不能连着说同一句");
            seen.insert(line.clone());
            last = line;
        }
        assert_eq!(seen.len(), IDLE_LINES.len(), "所有串场词都该轮到");
    }

    #[test]
    fn 按类型关掉之后该类不播() {
        let mk = |kind: &str, important: bool| {
            json!({ "id": format!("g-{kind}-{important}"), "type": kind, "text": kind, "important": important })
        };
        let war_only = vec!["war_declared".to_string(), "nation_destroyed".to_string()];
        assert!(should_narrate(&mk("war_declared", false), &war_only));
        assert!(!should_narrate(&mk("alliance_formed", false), &war_only), "没勾同盟");
        assert!(!should_narrate(&mk("leader_died", false), &war_only), "没勾君主去世");
        // 游戏临时标记的重大事件类型不在白名单里，没法单独勾选，按「大局必播」处理
        assert!(should_narrate(&mk("something_unknown", true), &[]));
        // 白名单里的事件一个都不勾 = 一条都不播
        assert!(!should_narrate(&mk("war_declared", false), &[]));
        // 密度档不再参与过滤：这类小事勾了就播
        assert!(should_narrate(&mk("trade_agreement_signed", false), &default_types()));
    }
}