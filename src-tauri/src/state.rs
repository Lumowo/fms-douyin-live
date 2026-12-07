//! 全局共享状态：配置、事件、观众归属、点赞、直播计数、礼物缓存、变更记录、串行队列。
//! 所有命令通过 `State<'_, Arc<AppState>>` 访问。

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter};

use crate::world::GameService;
use crate::membership::MembershipStore;
use crate::queue::SerialQueue;

pub const EVENT_LIMIT: usize = 400;
/// 高频互动类事件的保留上限。直播间一开播，进场/点赞/关注能在一分钟内刷上百条，
/// 把战报、灭亡这些「节目内容」全挤到 400 条之外。这里按类单独限额，
/// 超了就丢最早的那几条，保证时间线不被互动淹没。
const EVENT_KIND_CAPS: &[(&str, usize)] = &[("enter", 60), ("like", 60), ("social", 40), ("comment", 80)];
/// `/api/state` 只返回最近 120 条
pub const EVENT_VIEW_LIMIT: usize = 120;
pub const CHANGE_LIMIT: usize = 100;
pub const SEEN_GIFT_LIMIT: usize = 50;
pub const SEEN_EVENT_LIMIT: usize = 2000;
pub const GIFT_NAME_LIMIT: usize = 200;
pub const QUEUE_LIMIT: usize = 200;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 事件流裁剪：先按「高频互动类」各自限额，再压总量。
/// 抽成纯函数是为了能直接单测，不用起整个 AppState。
pub fn trim_events(events: &mut Vec<FmsEvent>) {
    for (kind, cap) in EVENT_KIND_CAPS {
        let hits = events.iter().filter(|e| e.kind == *kind).count();
        if hits > *cap {
            // 只丢这个类最早的几条，别动时间线上其他内容
            let mut to_drop = hits - *cap;
            events.retain(|e| {
                if to_drop > 0 && e.kind == *kind {
                    to_drop -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }
    if events.len() > EVENT_LIMIT {
        let excess = events.len() - EVENT_LIMIT;
        *events = events.split_off(excess);
    }
}

// ═══════════════════════════════════════════════════════════════
// 配置
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub game_exe: String,
    pub debug_port: u16,
    pub join_keywords: Vec<String>,
    pub gift_rules: Map<String, Value>,
    pub army: ArmyConfig,
    pub douyin: DouyinConfig,
    pub like_reward: LikeRewardConfig,
    pub auto_start_game: bool,
    pub narrator: NarratorConfig,
    /// 观众动作生效后是否把镜头切到该国。
    /// 默认关：每来一个动作就推一次镜头、停 25 秒再回全景，事件一密画面就一直在晃。
    pub focus_on_action: bool,
    /// 观众动作配额（短键 → 限额）。空表示全用 `Rules::with_defaults()` 的默认档。
    /// 之前这张表只在内存里，主播在界面上改完一重启就没了。
    pub rules: std::collections::HashMap<String, crate::live::rules::ActionLimit>,
}

impl Default for Config {
    fn default() -> Self {
        let mut gift_rules = Map::new();
        gift_rules.insert("mock.gift.reinforce".into(), Value::String("placeArmy".into()));
        gift_rules.insert("mock.gift.corruptionDown".into(), Value::String("lowerCorruption".into()));
        gift_rules.insert("mock.gift.ceasefire".into(), Value::String("ceasefire".into()));
        Self {
            game_exe: String::new(),
            debug_port: 9222,
            join_keywords: vec!["加入".to_string()],
            gift_rules,
            army: ArmyConfig::default(),
            douyin: DouyinConfig::default(),
            like_reward: LikeRewardConfig::default(),
            auto_start_game: false,
            narrator: NarratorConfig::default(),
            focus_on_action: false,
            rules: std::collections::HashMap::new(),
        }
    }
}

impl Config {
    /// 军队数量：非数值或非正数时回落到 1
    pub fn army_count(&self) -> f64 {
        let v = self.army.count;
        if v.is_finite() && v > 0.0 { v } else { 1.0 }
    }

    pub fn gift_action(&self, key: &str) -> Option<String> {
        self.gift_rules.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArmyConfig {
    pub count: f64,
    pub unit_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LikeRewardConfig {
    /// 旧版单档阈值：`ladder` 为空时才用它
    pub threshold: i64,
    pub cooldown_seconds: i64,
    /// 累计跳档：个人点赞每跨过一档，按该档兵力奖励一次（越往后越重）
    #[serde(default = "default_like_ladder")]
    pub ladder: Vec<LikeTier>,
}

/// 老配置文件没有 `ladder` 字段时用它，而不是退化成空表
fn default_like_ladder() -> Vec<LikeTier> {
    vec![
        LikeTier { at: 100, army: 1.0 },
        LikeTier { at: 300, army: 2.0 },
        LikeTier { at: 600, army: 3.0 },
        LikeTier { at: 1000, army: 5.0 },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LikeTier {
    /// 个人累计点赞数
    pub at: u64,
    /// 该档奖励的军队数量
    pub army: f64,
}

impl Default for LikeTier {
    fn default() -> Self {
        Self { at: 0, army: 1.0 }
    }
}

impl Default for LikeRewardConfig {
    fn default() -> Self {
        Self {
            threshold: 100,
            cooldown_seconds: 60,
            // 一档轻、四档重：点赞是免费动作，靠后档拉长观众停留时间
            ladder: default_like_ladder(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DouyinConfig {
    pub room_id: String,
    pub host: String,
    pub cookie: String,
}

/// AI 解说配置：轮询游戏事件 → 生成解说词 → 合成语音 → 本机扬声器播放。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NarratorConfig {
    /// 总开关：关闭后不再拉取事件
    pub enabled: bool,
    /// 语音播报开关（关闭只弹气泡不出声）
    pub voice: bool,
    /// 音量 0–1
    pub volume: f64,
    /// 宏观局势播报间隔（秒），0 表示不播宏观
    pub macro_interval: u64,
    /// 两条快讯之间的最小间隔（秒）
    pub event_gap: u64,
    /// 震撼级事件是否把镜头切到当事势力（看完自动回全景）。默认关。
    pub focus_on_event: bool,
    /// 冷场补白：这么久没有新事件就抛一句串场词，0 关闭
    pub idle_interval: u64,
    /// 播哪些事件（事件类型键 + 伪类型 viewer 表示观众互动）；空 = 一条事件都不播
    pub narrate_types: Vec<String>,
    /// 语音后端：edge（默认，联网神经语音）/ sovits（可克隆音色）/ system（系统兜底）
    pub tts_backend: String,
    /// Edge 音色名，如 zh-CN-YunxiNeural
    pub edge_voice: String,
    /// Edge 失败时是否降级到系统语音
    pub tts_fallback: bool,
    /// GPT-SoVITS 接口地址
    pub tts_url: String,
    /// 参考音频路径（GPT-SoVITS 服务端可见的本地路径）
    pub ref_audio: String,
    /// 参考音频对应文本
    pub prompt_text: String,
    /// 参考音频语言
    pub prompt_lang: String,
    /// 合成文本语言
    pub text_lang: String,
    /// 语速
    pub speed: f64,
    /// GPT-SoVITS 安装目录（空则用默认目录）
    pub install_dir: String,
}

impl Default for NarratorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            voice: true,
            volume: 0.8,
            macro_interval: 180,
            event_gap: 8,
            focus_on_event: false,
            idle_interval: 30,
            narrate_types: crate::show::narrator::default_types(),
            tts_backend: "edge".to_string(),
            edge_voice: "zh-CN-YunxiNeural".to_string(),
            tts_fallback: true,
            tts_url: "http://127.0.0.1:9880/tts".to_string(),
            ref_audio: String::new(),
            prompt_text: String::new(),
            prompt_lang: "zh".to_string(),
            text_lang: "zh".to_string(),
            speed: 1.0,
            install_dir: String::new(),
        }
    }
}

impl NarratorConfig {
    pub fn volume_level(&self) -> f32 {
        if self.volume.is_finite() {
            (self.volume as f32).clamp(0.0, 1.0)
        } else {
            0.8
        }
    }

    pub fn speed_factor(&self) -> f32 {
        if self.speed.is_finite() {
            (self.speed as f32).clamp(0.5, 2.0)
        } else {
            1.0
        }
    }
}

// ═══════════════════════════════════════════════════════════════
// 事件与变更
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FmsEvent {
    pub id: String,
    pub kind: String,
    pub message: String,
    pub time: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gift_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

static EVENT_SEQ: AtomicU64 = AtomicU64::new(0);

impl FmsEvent {
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        let now = now_ms();
        Self {
            id: format!("e-{now}-{}", EVENT_SEQ.fetch_add(1, Ordering::Relaxed)),
            kind: kind.to_string(),
            message: message.into(),
            time: now,
            viewer: None,
            text: None,
            ok: None,
            gift_id: None,
            ignored: None,
            duplicate: None,
            skipped: None,
            unknown: None,
            milestone: None,
            total: None,
            change: None,
            detail: None,
        }
    }

    pub fn with_ok(mut self, ok: bool) -> Self {
        self.ok = Some(ok);
        self
    }

    pub fn with_viewer(mut self, viewer: impl Into<String>) -> Self {
        self.viewer = Some(viewer.into());
        self
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    pub fn with_gift_id(mut self, gift_id: impl Into<String>) -> Self {
        self.gift_id = Some(gift_id.into());
        self
    }

    pub fn with_ignored(mut self) -> Self {
        self.ignored = Some(true);
        self
    }

    pub fn with_duplicate(mut self) -> Self {
        self.duplicate = Some(true);
        self
    }

    pub fn with_skipped(mut self, skipped: bool) -> Self {
        self.skipped = Some(skipped);
        self
    }

    pub fn with_unknown(mut self, unknown: bool) -> Self {
        self.unknown = Some(unknown);
        self
    }

    pub fn with_milestone(mut self) -> Self {
        self.milestone = Some(true);
        self
    }

    pub fn with_total(mut self, total: u64) -> Self {
        self.total = Some(total);
        self
    }

    pub fn with_change(mut self, change: Change) -> Self {
        self.change = Some(change);
        self
    }

    pub fn with_detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub id: u64,
    pub time: i64,
    pub viewer: String,
    pub nation_name: String,
    pub action: String,
    pub change: String,
}

// ═══════════════════════════════════════════════════════════════
// 点赞 / 直播
// ═══════════════════════════════════════════════════════════════

#[derive(Default)]
pub struct ViewerLikes {
    pub count: u64,
    pub last_milestone_at: i64,
    pub display_name: String,
    /// 这个观众攒着还没播出去的点赞数。原来只有全局 burst，播报时把别人的点赞算到当前这个人头上，是错的。
    pub burst: u64,
}

#[derive(Default)]
pub struct Likes {
    pub total: u64,
    pub last_flush_at: i64,
    pub by_viewer: HashMap<String, ViewerLikes>,
}

pub struct LiveState {
    pub started_at: i64,
    pub gift_count: u64,
}

// ═══════════════════════════════════════════════════════════════
// 礼物缓存
// ═══════════════════════════════════════════════════════════════

/// 去重用的 event_id 集合（有上限，先进先出）
#[derive(Default)]
pub struct SeenEvents {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl SeenEvents {
    pub fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }

    pub fn insert(&mut self, id: String) {
        if !self.set.insert(id.clone()) {
            return;
        }
        self.order.push_back(id);
        while self.order.len() > SEEN_EVENT_LIMIT {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
    }
}

/// 直播中出现过的礼物 ID → 名称（供礼物说明展示）
#[derive(Default)]
pub struct GiftNameBook {
    order: VecDeque<String>,
    names: HashMap<String, String>,
}

impl GiftNameBook {
    pub fn set(&mut self, gift_id: &str, gift_name: &str) {
        if gift_id.is_empty() || gift_name.is_empty() {
            return;
        }
        if self.names.contains_key(gift_id) {
            self.names.insert(gift_id.to_string(), gift_name.to_string());
            return;
        }
        self.order.push_back(gift_id.to_string());
        self.names.insert(gift_id.to_string(), gift_name.to_string());
        while self.order.len() > GIFT_NAME_LIMIT {
            if let Some(old) = self.order.pop_front() {
                self.names.remove(&old);
            }
        }
    }

    pub fn as_map(&self) -> Map<String, Value> {
        self.order
            .iter()
            .filter_map(|id| self.names.get(id).map(|name| (id.clone(), Value::String(name.clone()))))
            .collect()
    }

    /// 落盘用：保持「先来先留」的顺序
    pub fn dump(&self) -> Vec<(String, String)> {
        self.order
            .iter()
            .filter_map(|id| self.names.get(id).map(|name| (id.clone(), name.clone())))
            .collect()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenGift {
    pub gift_id: String,
    pub gift_name: String,
    pub count: u64,
    pub sample_viewer: String,
    pub last_at: i64,
}

// ═══════════════════════════════════════════════════════════════
// AppState
// ═══════════════════════════════════════════════════════════════

pub struct AppState {
    pub version: &'static str,
    pub connected: AtomicBool,
    pub config: Mutex<Config>,
    pub events: Mutex<Vec<FmsEvent>>,
    pub app_handle: Mutex<Option<AppHandle>>,
    pub game: GameService,
    pub config_path: Option<PathBuf>,
    /// 观众 → 势力归属（持久化）
    pub membership: Mutex<MembershipStore>,
    pub likes: Mutex<Likes>,
    pub live: Mutex<LiveState>,
    pub changes: Mutex<VecDeque<Change>>,
    pub change_seq: AtomicU64,
    pub gift_names: Mutex<GiftNameBook>,
    /// 直播中出现过的礼物（含已配置的），重启后要还在，所以落盘
    pub seen_gifts: Mutex<Vec<SeenGift>>,
    /// 礼物台账文件：data/gifts.json（记住 ID→名字、每个礼物出现次数）
    pub gift_ledger: Option<PathBuf>,
    /// 已处理的礼物 event_id
    pub seen_event_ids: Mutex<SeenEvents>,
    /// 串行执行游戏写入
    pub queue: SerialQueue,
    /// 世界代号（generationToken），用于判断是否换了地图
    pub generation: Mutex<Option<Value>>,
    /// 正在运行的抖音监听任务
    pub douyin: Mutex<Option<crate::link::douyin::Running>>,
    /// 防止重复拉取进程状态的开销
    pub game_running_cache: Mutex<(i64, bool)>,
    /// 解说运行时（已播列表、去重集合、播报节奏）
    pub narrator: Mutex<crate::show::narrator::NarratorRuntime>,
    /// 语音运行时（系统 SAPI 的开关与状态）
    pub tts: Mutex<crate::show::tts::TtsRuntime>,
    /// 势力盘（带 2 秒缓存，叠加层每帧都要读）
    pub board: crate::world::board::Board,
    /// 观众互动配额
    pub rules: crate::live::rules::Rules,
    /// 抖音在线人数（RoomUserSeq 推送，断开归零）
    pub online: AtomicU64,
    /// 上次「开播口播」的时间戳（毫秒），用于去抖：断线重连不该反复喊开播
    pub last_open_announce: AtomicI64,
    /// 上次「收播口播」的时间戳（毫秒），同上
    pub last_close_announce: AtomicI64,
    /// 本场推送过的事件总数（只增不减）。事件表本身会被裁剪到 400 条，
    /// 界面上「事件 N」得看这个，否则数字会卡在 120 不动。
    pub event_seq: AtomicU64,
}

impl AppState {
    pub fn new(config_path: Option<PathBuf>) -> Arc<Self> {
        let data_dir = config_path
            .as_ref()
            .and_then(|p| p.parent().map(|parent| parent.join("data")))
            .unwrap_or_else(|| PathBuf::from("data"));
        let config = config_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|text| serde_json::from_str::<Config>(&text).ok())
            .unwrap_or_default();
        // 首次运行：落一份默认配置，便于用户编辑（尤其是 gameExe）
        if let Some(p) = &config_path {
            if !p.exists() {
                if let Ok(text) = serde_json::to_string_pretty(&config) {
                    if let Some(dir) = p.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = std::fs::write(p, format!("{text}\n"));
                }
            }
        }
        let _ = std::fs::create_dir_all(&data_dir);
        let membership = MembershipStore::load(data_dir.join("membership.json"));

        // 礼物台账：ID→名字、每个礼物在直播里出现过几次。
        // 以前这两样只在内存里，重启就空，「直播中出现」永远不全。
        let gift_ledger = Some(data_dir.join("gifts.json"));
        let mut gift_names = GiftNameBook::default();
        let mut seen_gifts: Vec<SeenGift> = Vec::new();
        if let Some(path) = &gift_ledger {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(saved) = serde_json::from_str::<Value>(&text) {
                    if let Some(pairs) = saved.get("names").and_then(|v| v.as_array()) {
                        for pair in pairs {
                            let id = pair.get(0).and_then(|v| v.as_str()).unwrap_or("");
                            let name = pair.get(1).and_then(|v| v.as_str()).unwrap_or("");
                            gift_names.set(id, name);
                        }
                    }
                    if let Some(items) = saved.get("seen").and_then(|v| v.as_array()) {
                        for item in items {
                            if let Ok(gift) = serde_json::from_value::<SeenGift>(item.clone()) {
                                seen_gifts.push(gift);
                            }
                        }
                    }
                }
            }
            seen_gifts.sort_by_key(|item| item.last_at);
            if seen_gifts.len() > SEEN_GIFT_LIMIT {
                let excess = seen_gifts.len() - SEEN_GIFT_LIMIT;
                seen_gifts.drain(0..excess);
            }
        }
        let service = GameService::new(config.debug_port);
        // 配额表：先铺默认档，再用 config.json 里存的那份盖上去（没存过就全是默认）
        let rules = {
            let rules = crate::live::rules::Rules::with_defaults();
            for (action, limit) in &config.rules {
                rules.set(action, limit.clone());
            }
            rules
        };
        let state = Arc::new(Self {
            version: env!("CARGO_PKG_VERSION"),
            connected: AtomicBool::new(false),
            config: Mutex::new(config),
            events: Mutex::new(Vec::new()),
            app_handle: Mutex::new(None),
            game: service,
            config_path,
            membership: Mutex::new(membership),
            likes: Mutex::new(Likes::default()),
            // 开播时刻由抖音连接成功时写入（0 = 未开播），不再拿进程启动时间冒充
            live: Mutex::new(LiveState { started_at: 0, gift_count: 0 }),
            changes: Mutex::new(VecDeque::new()),
            change_seq: AtomicU64::new(0),
            gift_names: Mutex::new(gift_names),
            seen_gifts: Mutex::new(seen_gifts),
            gift_ledger,
            seen_event_ids: Mutex::new(SeenEvents::default()),
            queue: SerialQueue::new(QUEUE_LIMIT),
            generation: Mutex::new(None),
            douyin: Mutex::new(None),
            game_running_cache: Mutex::new((0, false)),
            narrator: Mutex::new(crate::show::narrator::NarratorRuntime::default()),
            tts: Mutex::new(crate::show::tts::TtsRuntime::default()),
            board: crate::world::board::Board::new(),
            rules,
            online: AtomicU64::new(0),
            last_open_announce: AtomicI64::new(0),
            last_close_announce: AtomicI64::new(0),
            event_seq: AtomicU64::new(0),
        });
        state.push_event(FmsEvent::new("system", "FMS 互动台已就绪"));
        state
    }

    pub fn inject_app_handle(&self, handle: AppHandle) {
        *self.app_handle.lock().unwrap() = Some(handle);
    }

    pub fn config_snapshot(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    pub fn save_config(&self, snapshot: &Config) {
        if let Some(path) = &self.config_path {
            if let Ok(text) = serde_json::to_string_pretty(snapshot) {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(path, format!("{text}\n"));
            }
        }
    }

    /// 点赞奖励的视图对象（阈值最少 1，冷却非负）
    pub fn like_reward_view(&self) -> Value {
        let (threshold, cooldown_seconds) = self.like_reward_cfg();
        let ladder: Vec<Value> = self
            .like_ladder()
            .into_iter()
            .map(|(at, army)| json!({ "at": at, "army": army }))
            .collect();
        json!({
            "threshold": threshold,
            "cooldownSeconds": cooldown_seconds,
            "cooldownMs": cooldown_seconds * 1000,
            "ladder": ladder,
        })
    }

    pub fn like_reward_cfg(&self) -> (u64, i64) {
        let cfg = self.config.lock().unwrap().like_reward.clone();
        let threshold = if cfg.threshold > 0 { cfg.threshold as u64 } else { 100 };
        let cooldown_seconds = if cfg.cooldown_seconds >= 0 { cfg.cooldown_seconds } else { 60 };
        (threshold, cooldown_seconds)
    }

    /// 点赞跳档表：(累计点赞数, 该档奖励兵力)，按 `at` 升序。
    /// `ladder` 未配置时回落到旧版单档 `threshold`。
    pub fn like_ladder(&self) -> Vec<(u64, f64)> {
        let cfg = self.config.lock().unwrap().like_reward.clone();
        let mut tiers: Vec<(u64, f64)> = cfg
            .ladder
            .iter()
            .filter(|t| t.at > 0)
            .map(|t| (t.at, if t.army > 0.0 { t.army } else { 1.0 }))
            .collect();
        if tiers.is_empty() {
            let (threshold, _) = self.like_reward_cfg();
            tiers.push((threshold, 1.0));
        }
        tiers.sort_by_key(|(at, _)| *at);
        tiers
    }

    pub fn push_event(&self, event: FmsEvent) {
        self.event_seq.fetch_add(1, Ordering::SeqCst);
        {
            let mut events = self.events.lock().unwrap();
            events.push(event.clone());
            trim_events(&mut events);
        }
        if let Some(handle) = self.app_handle.lock().unwrap().as_ref() {
            let _ = handle.emit("fms-event", &event);
        }
    }

    /// 开播口播去抖：距上次播报不足 `gap_ms` 就不播（断线重连常在一两秒内回来）
    pub fn claim_open_announce(&self, gap_ms: i64) -> bool {
        let now = now_ms();
        let last = self.last_open_announce.load(Ordering::SeqCst);
        if last != 0 && now - last < gap_ms {
            return false;
        }
        self.last_open_announce.store(now, Ordering::SeqCst);
        true
    }

    /// 收播口播去抖：同上，另外手动断开后 30 秒内重连不该再来一遍抱怨
    pub fn claim_close_announce(&self, gap_ms: i64) -> bool {
        let now = now_ms();
        let last = self.last_close_announce.load(Ordering::SeqCst);
        if last != 0 && now - last < gap_ms {
            return false;
        }
        self.last_close_announce.store(now, Ordering::SeqCst);
        true
    }

    /// 广播自定义事件（如解说气泡 `fms-narrate`）
    pub fn emit_custom<S: Serialize + Clone>(&self, name: &str, payload: S) {
        if let Some(handle) = self.app_handle.lock().unwrap().as_ref() {
            let _ = handle.emit(name, &payload);
        }
    }

    pub fn record_change(&self, viewer: &str, nation_name: &str, action: &str, change: &str) -> Change {
        let item = Change {
            id: self.change_seq.fetch_add(1, Ordering::SeqCst) + 1,
            time: now_ms(),
            viewer: viewer.to_string(),
            nation_name: nation_name.to_string(),
            action: action.to_string(),
            change: change.to_string(),
        };
        {
            let mut changes = self.changes.lock().unwrap();
            changes.push_back(item.clone());
            while changes.len() > CHANGE_LIMIT {
                changes.pop_front();
            }
        }
        self.push_event(
            FmsEvent::new("change", format!("{viewer}：{nation_name} {change}"))
                .with_viewer(viewer)
                .with_ok(true)
                .with_change(item.clone()),
        );
        item
    }

    /// 抖音弹幕连接成功 = 本场开播。重复调用不刷新开播时刻。
    pub fn mark_live_started(&self) {
        let mut live = self.live.lock().unwrap();
        if live.started_at == 0 {
            live.started_at = now_ms();
        }
        live.gift_count = 0;
        self.online.store(0, Ordering::SeqCst);
    }

    /// 断开 / 网关彻底连不上 = 本场收播，时长与礼物数归零，等下一场重新计时。
    pub fn mark_live_stopped(&self) {
        let mut live = self.live.lock().unwrap();
        live.started_at = 0;
        live.gift_count = 0;
        self.online.store(0, Ordering::SeqCst);
    }

    /// 在线人数：抖音每隔几秒推一次，断开时不作数
    pub fn set_online(&self, count: u64) {
        self.online.store(count, Ordering::SeqCst);
    }

    pub fn online_count(&self) -> u64 {
        self.online.load(Ordering::SeqCst)
    }

    /// 按势力聚合观众数，数量多的排前面
    pub fn viewer_stats(&self) -> Vec<Value> {
        let memberships = self.membership.lock().unwrap().list();
        let mut groups: Vec<(u64, String, u64)> = Vec::new();
        for item in memberships {
            match groups.iter_mut().find(|(id, _, _)| *id == item.nation_id) {
                Some(entry) => entry.2 += 1,
                None => groups.push((item.nation_id, item.nation_name, 1)),
            }
        }
        groups.sort_by_key(|item| Reverse(item.2));
        groups
            .into_iter()
            .map(|(nation_id, nation_name, viewers)| {
                json!({ "nationId": nation_id, "nationName": nation_name, "viewers": viewers })
            })
            .collect()
    }

    /// 是否首次见到该 event_id（不插入，等业务检查通过后再 remember_event）
    pub fn is_new_event(&self, event_id: &str) -> bool {
        !self.seen_event_ids.lock().unwrap().contains(event_id)
    }

    pub fn remember_event(&self, event_id: &str) {
        self.seen_event_ids.lock().unwrap().insert(event_id.to_string());
    }

    pub fn note_gift_name(&self, gift_id: &str, gift_name: &str) {
        self.gift_names.lock().unwrap().set(gift_id, gift_name);
        self.save_gift_ledger();
    }

    /// 礼物台账落盘。礼物事件不密集，直接同步写，省得丢。
    pub fn save_gift_ledger(&self) {
        let Some(path) = &self.gift_ledger else { return };
        let names = self.gift_names.lock().unwrap().dump();
        let seen = self.seen_gifts.lock().unwrap().clone();
        let payload = json!({ "names": names, "seen": seen });
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(&payload) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn note_seen_gift(&self, gift_id: &str, display_name: &str, gift_name: &str) {
        if gift_id.is_empty() {
            return;
        }
        let now = now_ms();
        {
            let mut seen = self.seen_gifts.lock().unwrap();
            match seen.iter_mut().find(|item| item.gift_id == gift_id) {
                Some(item) => {
                    item.count += 1;
                    if !gift_name.is_empty() {
                        item.gift_name = gift_name.to_string();
                    }
                    item.last_at = now;
                }
                None => seen.push(SeenGift {
                    gift_id: gift_id.to_string(),
                    gift_name: gift_name.to_string(),
                    count: 1,
                    sample_viewer: display_name.to_string(),
                    last_at: now,
                }),
            }
            while seen.len() > SEEN_GIFT_LIMIT {
                let oldest = seen
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, item)| item.last_at)
                    .map(|(index, _)| index)
                    .unwrap_or(0);
                seen.remove(oldest);
            }
        }
        self.save_gift_ledger();
    }

    pub fn remove_seen_gift(&self, gift_id: &str) {
        self.seen_gifts.lock().unwrap().retain(|item| item.gift_id != gift_id);
        self.save_gift_ledger();
    }

    /// 直播中出现过的礼物，已配置的也留着——主播要能看出「配的礼物到底有没有人送」。
    /// `configured` 为 false 的才是需要点一下补配置的。
    pub fn seen_gifts_view(&self, rules: &Map<String, Value>) -> Vec<Value> {
        let mut seen = self.seen_gifts.lock().unwrap().clone();
        seen.sort_by_key(|item| Reverse(item.last_at));
        seen.into_iter()
            .map(|item| {
                let action = rules
                    .get(&item.gift_id)
                    .or_else(|| {
                        if item.gift_name.is_empty() {
                            None
                        } else {
                            rules.get(&item.gift_name)
                        }
                    })
                    .map(|value| value.as_str().unwrap_or("").to_string())
                    .filter(|value| !value.is_empty());
                json!({
                    "giftId": item.gift_id,
                    "giftName": item.gift_name,
                    "count": item.count,
                    "sampleViewer": item.sample_viewer,
                    "lastAt": item.last_at,
                    "configured": action.is_some(),
                    "action": action.unwrap_or_default(),
                })
            })
            .collect()
    }

    /// 进程状态做 1.5 秒缓存，避免多个窗口高频调用 tasklist
    pub fn game_running_cached(&self) -> bool {
        let now = now_ms();
        {
            let cache = self.game_running_cache.lock().unwrap();
            if now - cache.0 < 1500 {
                return cache.1;
            }
        }
        let running = crate::link::process::game_running();
        *self.game_running_cache.lock().unwrap() = (now, running);
        running
    }
}

#[cfg(test)]
mod trim_tests {
    use super::*;

    fn ev(kind: &str) -> FmsEvent {
        FmsEvent::new(kind, format!("{kind} 事件"))
    }

    #[test]
    fn battle_lines_survive_enter_flood() {
        let mut events = Vec::new();
        for _ in 0..150 {
            events.push(ev("enter"));
        }
        events.push(ev("fall"));
        trim_events(&mut events);

        assert_eq!(events.iter().filter(|e| e.kind == "enter").count(), 60, "进场只留 60 条");
        assert_eq!(events.iter().filter(|e| e.kind == "fall").count(), 1, "战报不能被挤掉");
    }

    #[test]
    fn battle_lines_survive_comment_flood() {
        // 直播间一开弹幕就刷屏，战报同样不能被挤掉
        let mut events = Vec::new();
        events.push(ev("fall"));
        for _ in 0..200 {
            events.push(ev("comment"));
        }
        trim_events(&mut events);

        assert_eq!(
            events.iter().filter(|e| e.kind == "comment").count(),
            80,
            "弹幕只留 80 条"
        );
        assert_eq!(events.iter().filter(|e| e.kind == "fall").count(), 1, "战报不能被弹幕挤掉");
    }

    #[test]
    fn order_is_kept_after_trim() {
        let mut events = Vec::new();
        events.push(ev("fall"));
        for _ in 0..80 {
            events.push(ev("enter"));
        }
        events.push(ev("fall"));
        trim_events(&mut events);

        let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds.first(), Some(&"fall"), "开头那条战报不能被互动挤掉");
        assert_eq!(kinds.last(), Some(&"fall"), "新来的战报在末尾");
    }

    #[test]
    fn total_limit_still_applies() {
        let mut events = Vec::new();
        for i in 0..500 {
            let mut e = ev("war");
            e.id = format!("w-{i}");
            events.push(e);
        }
        trim_events(&mut events);
        assert_eq!(events.len(), EVENT_LIMIT);
    }
}
