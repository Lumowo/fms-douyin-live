//! 规则引擎：谁、花了多少钱、能干什么、还剩多少额度。
//!
//! 旧版把限流写死在每个 handler 里（点赞 100 次 / 冷却 60 秒），加动作就要加分支。
//! 这里把所有配额集中成一张表：动作 → 每人每分钟次数、目标冷却、单次上限。
//! 目标是「观众踩不出事故，主播不用盯屏幕」。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const VIEWER_WINDOW: Duration = Duration::from_secs(60);

/// 动作（catalog 里的驼峰键）→ 规则表里的短键。
/// 规则表用短键，是为了配置好读；未知动作原样返回，`check` 会放行。
pub fn key_of(action: &str) -> &'static str {
    match action {
        "placeArmy" => "army",
        "lowerCorruption" => "corruption",
        "inciteRebellion" => "rebellion",
        "declareWar" => "war",
        "ceasefire" => "ceasefire",
        "alliance" => "alliance",
        "vassalize" => "vassalize",
        "annex" => "annex",
        "civilWar" => "civilWar",
        "expand" => "expand",
        "tradeAgreement" => "tradeAgreement",
        "cancelTrade" => "cancelTrade",
        "exitAlliance" => "exitAlliance",
        "dissolveAlliance" => "dissolveAlliance",
        "releaseVassal" => "releaseVassal",
        "independence" => "independence",
        "appointLeader" => "appointLeader",
        "nationGold" => "gold",
        "goldRaid" => "goldRaid",
        "armyAssault" => "armyAssault",
        "armyRout" => "armyRout",
        "join" => "join",
        "likeBonus" => "likeBonus",
        _ => "misc",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionLimit {
    pub enabled: bool,
    /// 同一观众 60 秒内最多触发几次
    pub per_viewer_min: u32,
    /// 同一目标（国家/省份）全局冷却，秒
    pub target_cooldown_s: u64,
    /// 单次数量上限（军队数、金币数等）
    pub max_amount: u32,
}

impl ActionLimit {
    fn new(per_viewer_min: u32, target_cooldown_s: u64, max_amount: u32) -> Self {
        Self { enabled: true, per_viewer_min, target_cooldown_s, max_amount }
    }
}

#[derive(Debug, Clone)]
pub enum Verdict {
    Allow,
    Deny(String),
}

impl Verdict {
    pub fn allowed(&self) -> bool {
        matches!(self, Verdict::Allow)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Verdict::Allow => None,
            Verdict::Deny(r) => Some(r.as_str()),
        }
    }
}

pub struct Rules {
    limits: Mutex<HashMap<String, ActionLimit>>,
    /// (观众, 动作) → 最近 60 秒内的触发时间
    viewer_hits: Mutex<HashMap<(String, String), Vec<Instant>>>,
    /// (动作, 目标) → 上次成功时间
    target_hits: Mutex<HashMap<(String, u64), Instant>>,
}

impl Default for Rules {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl Rules {
    /// 默认档位。原则：花钱的动作宽松、免费的动作收紧；破坏性动作给目标加冷却。
    pub fn with_defaults() -> Self {
        let mut limits = HashMap::new();

        // 免费类：弹幕就能触发，必须收紧，否则一个刷屏号能玩死一场直播
        limits.insert("join".to_string(), ActionLimit::new(3, 0, 1));
        limits.insert("expand".to_string(), ActionLimit::new(1, 20, 1));

        // 花钱类：礼物驱动，按金额换算次数，主要防脚本刷
        limits.insert("army".to_string(), ActionLimit::new(6, 5, 20));
        limits.insert("corruption".to_string(), ActionLimit::new(2, 60, 1));
        limits.insert("rebellion".to_string(), ActionLimit::new(1, 120, 1));

        // 战争类：观众最想看，但一局打崩就没节目了
        limits.insert("war".to_string(), ActionLimit::new(1, 90, 1));
        limits.insert("ceasefire".to_string(), ActionLimit::new(2, 60, 1));
        limits.insert("alliance".to_string(), ActionLimit::new(1, 90, 1));
        limits.insert("vassalize".to_string(), ActionLimit::new(1, 180, 1));
        limits.insert("annex".to_string(), ActionLimit::new(1, 300, 1));
        limits.insert("civilWar".to_string(), ActionLimit::new(1, 300, 1));

        // 换人：一次直播别把家族换散架
        limits.insert("appointLeader".to_string(), ActionLimit::new(1, 120, 1));

        // 钱：单次上限压住，防止一笔把一局的经济搞崩
        limits.insert("gold".to_string(), ActionLimit::new(8, 0, 5));
        limits.insert("goldRaid".to_string(), ActionLimit::new(1, 180, 1));

        // 军事：一场仗会被改命，所以每人次数少、间隔长
        limits.insert("armyAssault".to_string(), ActionLimit::new(1, 120, 1));
        limits.insert("armyRout".to_string(), ActionLimit::new(1, 180, 1));

        Self {
            limits: Mutex::new(limits),
            viewer_hits: Mutex::new(HashMap::new()),
            target_hits: Mutex::new(HashMap::new()),
        }
    }

    pub fn limits(&self) -> HashMap<String, ActionLimit> {
        self.limits.lock().unwrap().clone()
    }

    pub fn set(&self, action: &str, limit: ActionLimit) {
        self.limits.lock().unwrap().insert(action.to_string(), limit);
    }

    /// 只检查，不记账。用于前端预告「你还能用几次」。
    pub fn check(&self, viewer: &str, action: &str, target: Option<u64>, amount: u32) -> Verdict {
        let limit = match self.limits.lock().unwrap().get(action).cloned() {
            Some(l) => l,
            None => return Verdict::Allow,
        };
        if !limit.enabled {
            return Verdict::Deny("该操作已关闭".into());
        }
        if limit.max_amount > 0 && amount > limit.max_amount {
            return Verdict::Deny(format!("单次最多 {} 次", limit.max_amount));
        }

        let key = (viewer.to_string(), action.to_string());
        let hits = self.viewer_hits.lock().unwrap();
        if let Some(list) = hits.get(&key) {
            let recent = list.iter().filter(|t| t.elapsed() < VIEWER_WINDOW).count() as u32;
            if limit.per_viewer_min > 0 && recent >= limit.per_viewer_min {
                return Verdict::Deny(format!("每分钟最多 {} 次，喝口水再来", limit.per_viewer_min));
            }
        }
        drop(hits);

        if limit.target_cooldown_s > 0 {
            if let Some(tid) = target {
                let key = (action.to_string(), tid);
                let t = self.target_hits.lock().unwrap();
                if let Some(last) = t.get(&key) {
                    let left = limit.target_cooldown_s.saturating_sub(last.elapsed().as_secs());
                    if left > 0 {
                        return Verdict::Deny(format!("这个目标还要等 {} 秒", left));
                    }
                }
            }
        }
        Verdict::Allow
    }

    /// 记一次成功触发。
    pub fn commit(&self, viewer: &str, action: &str, target: Option<u64>) {
        {
            let mut hits = self.viewer_hits.lock().unwrap();
            let list = hits.entry((viewer.to_string(), action.to_string())).or_default();
            list.retain(|t| t.elapsed() < VIEWER_WINDOW);
            list.push(Instant::now());
        }
        if let Some(tid) = target {
            self.target_hits.lock().unwrap().insert((action.to_string(), tid), Instant::now());
        }
    }

    /// 检查 + 记账。拒绝时不记账，所以「点太快」不会把额度吃掉。
    pub fn guard(&self, viewer: &str, action: &str, target: Option<u64>, amount: u32) -> Verdict {
        let verdict = self.check(viewer, action, target, amount);
        if verdict.allowed() {
            self.commit(viewer, action, target);
        }
        verdict
    }

    /// 给主播面板看的实时配额快照。
    pub fn snapshot(&self) -> Value {
        let limits = self.limits();
        let mut rows: Vec<Value> = limits
            .iter()
            .map(|(k, v)| {
                json!({
                    "action": k,
                    "enabled": v.enabled,
                    "perViewerMin": v.per_viewer_min,
                    "targetCooldownS": v.target_cooldown_s,
                    "maxAmount": v.max_amount,
                })
            })
            .collect();
        rows.sort_by(|a, b| a["action"].as_str().cmp(&b["action"].as_str()));
        let watchers = self.viewer_hits.lock().unwrap().len();
        json!({ "limits": rows, "trackedViewers": watchers })
    }
}