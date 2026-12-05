//! 通用意图通道。
//!
//! 旧版每个动作都在 Rust 里拼一段几十行的 JS（16 个动作 = 16 段模板，加一个动作要改三处）。
//! 这里收敛成一个入口：把 intent 对象交给游戏的 `host.sim.dispatch([intent])`。
//!
//! 实测（2026-12）：`sim.dispatch` 在 worker 模式下转给
//! `SimWorkerBackend.dispatch` → `controller.applyIntents`，返回**结果数组**，
//! 每项形如 `{ok, changed, notice: {k}, action, nationId}`；未知 type / action
//! 不会抛错，而是 `{ok:false, error:'unknown nation action: xxx'}`。

use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use crate::link::cdp::CdpBridge;

/// 单次意图的执行超时。游戏在做月度结算时会拒绝写入，这类失败靠重试解决。
const INTENT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ATTEMPTS: usize = 3;
/// 游戏忙碌时的退避序列（毫秒）
const BACKOFF_MS: [u64; 3] = [80, 200, 450];

/// 游戏明确表示「稍后再试」的错误特征。命中则退避重试，不命中直接返回。
const BUSY_HINTS: [&str; 6] = [
    "请等待当前操作完成",
    "正在生成",
    "尚未完成",
    "请稍后",
    "busy",
    "pending",
];

/// 一次意图执行的结果。前端只需关心 `ok` 与 `notice`/`error` 两个文案。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub ok: bool,
    pub changed: bool,
    pub notice: Option<String>,
    pub error: Option<String>,
    /// 游戏返回的原始 value（不同 intent 结构不同，前端按需取）
    pub value: Value,
    /// 实际尝试次数，用于观察游戏有多忙
    pub attempts: usize,
}

impl Outcome {
    fn fail(error: String, attempts: usize) -> Self {
        Self { ok: false, changed: false, notice: None, error: Some(error), value: Value::Null, attempts }
    }

    /// 给日志/解说用的一句话结论
    pub fn summary(&self) -> String {
        if let Some(n) = &self.notice {
            return n.clone();
        }
        if let Some(e) = &self.error {
            return e.clone();
        }
        if self.changed {
            return "已生效".into();
        }
        "游戏没有接受".into()
    }
}

/// 游戏 notice 键 → 中文。旧版散在 `JS_TARGETED` 模板里，这里集中一份。
pub fn notice_text(key: &str) -> String {
    let k = key.rsplit('.').next().unwrap_or(key);
    let text = match k {
        "Action_AlreadyAtWar" => "已经处于战争状态",
        "Action_AlreadyAllied" => "已经结盟",
        "Action_TargetInvalid" => "目标不符合条件",
        "Action_TargetUnconquerable" => "目标不可征服",
        "Action_TargetAlreadyVassal" => "目标已经是附庸",
        "Action_SystemNotReady" => "游戏尚未就绪",
        "Action_PickLand" => "需要选择陆地省份",
        "Action_PickOtherState" => "需要选择其他势力",
        "Action_NotInAlliance" => "当前没有加入同盟",
        "Action_NotAtWar" => "当前没有交战",
        "Action_TargetNotOwnVassal" => "目标不是自己的附庸",
        "Action_NoProvinces" => "该势力没有可操作的省份",
        "Action_RebellionFailed" => "煽动叛乱失败",
        "Action_CivilWarOngoing" => "内战已在进行",
        "Action_LeaderCandidateInvalid" => "首领候选人无效",
        "Action_AlreadyLeader" => "已经是首领",
        "Action_NotEnoughGold" => "国库不足",
        "Action_Cooldown" => "冷却中，请稍后再试",
        _ => return key.to_string(),
    };
    text.to_string()
}

/// 从游戏返回的 notice 值里取出可读文案。notice 可能是字符串或 `{k}` / `{key}` 对象。
fn notice_of(v: &Value) -> Option<String> {
    let n = v.get("notice")?;
    if n.is_null() {
        return None;
    }
    if let Some(s) = n.as_str() {
        return if s.is_empty() { None } else { Some(notice_text(s)) };
    }
    let key = n.get("k").or_else(|| n.get("key")).and_then(|x| x.as_str())?;
    if key.is_empty() {
        None
    } else {
        Some(notice_text(key))
    }
}

fn is_busy(err: &str) -> bool {
    let low = err.to_lowercase();
    BUSY_HINTS.iter().any(|h| low.contains(&h.to_lowercase()))
}

/// 执行一条 intent。`intent` 形如 `{"type":"nation_action","action":"declare-war","nationId":1,"targetId":2}`。
pub async fn run(bridge: &CdpBridge, intent: &Value) -> Outcome {
    let payload = serde_json::to_string(intent).unwrap_or_else(|_| "null".to_string());
    let script = format!(
        r#"(async () => {{
  try {{
    const h = window.host;
    if (!h.sim || typeof h.sim.dispatch !== 'function') return {{ ok: false, error: '游戏没有 dispatch 接口' }};
    const r = await h.sim.dispatch([{payload}]);
    const one = Array.isArray(r) ? r[0] : r;
    return {{ ok: true, value: one === undefined ? null : one }};
  }} catch (e) {{
    return {{ ok: false, error: String((e && e.message) || e) }};
  }}
}})()"#
    );

    let mut attempts = 0;
    loop {
        attempts += 1;
        match bridge.eval_timeout(&script, INTENT_TIMEOUT).await {
            Ok(v) => {
                if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                    let inner = v.get("value").cloned().unwrap_or(Value::Null);
                    // 两个层面都可能报错：外层没有 ok 字段，内层带 ok:false + error
                    let inner_ok = inner.get("ok").and_then(|x| x.as_bool()).unwrap_or(true);
                    if !inner_ok {
                        let raw = inner.get("error").and_then(|x| x.as_str()).unwrap_or("意图执行失败").to_string();
                        let err = notice_text(&raw);
                        if is_busy(&err) && attempts < MAX_ATTEMPTS {
                            Wait::ms(BACKOFF_MS[(attempts - 1).min(BACKOFF_MS.len() - 1)]).await;
                            continue;
                        }
                        return Outcome::fail(err, attempts);
                    }
                    return Outcome {
                        ok: true,
                        changed: inner.get("changed").and_then(|x| x.as_bool()).unwrap_or(false),
                        notice: notice_of(&inner),
                        error: None,
                        value: inner,
                        attempts,
                    };
                }
                let err = v.get("error").and_then(|x| x.as_str()).unwrap_or("意图执行失败").to_string();
                let err = notice_text(&err);
                if is_busy(&err) && attempts < MAX_ATTEMPTS {
                    Wait::ms(BACKOFF_MS[(attempts - 1).min(BACKOFF_MS.len() - 1)]).await;
                    continue;
                }
                return Outcome::fail(err, attempts);
            }
            Err(err) => {
                if is_busy(&err) && attempts < MAX_ATTEMPTS {
                    Wait::ms(BACKOFF_MS[(attempts - 1).min(BACKOFF_MS.len() - 1)]).await;
                    continue;
                }
                return Outcome::fail(err, attempts);
            }
        }
    }
}

/// 便捷构造：`nation_action`
pub fn nation_action(action: &str, nation_id: u64) -> Value {
    json!({ "type": "nation_action", "action": action, "nationId": nation_id })
}

/// 便捷构造：带目标的 `nation_action`（宣战 / 停战 / 结盟 / 收附庸 / 吞并 / 贸易）
pub fn nation_action_on(action: &str, nation_id: u64, target_id: u64) -> Value {
    json!({ "type": "nation_action", "action": action, "nationId": nation_id, "targetId": target_id })
}

struct Wait;

impl Wait {
    async fn ms(ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// 游戏当前是否可以安全写入（前端可禁用按钮、解说可先播垫场词）。
///
/// 判据用实测存在的东西：`sim.getState()` 有世界、`sim.dispatch` 能下令、
/// 渲染帧里有势力。旧版依赖的 `host.__simPerf` / `host.metadata` 没有验证过，已去掉。
pub async fn readiness(bridge: &CdpBridge) -> Value {
    let script = r#"(() => {
  try {
    const h = window.host;
    const s = h.sim && typeof h.sim.getState === 'function' ? h.sim.getState() : null;
    const f = typeof h.getRenderFrame === 'function' ? h.getRenderFrame() : null;
    const nations = f && f.nations ? (f.nations instanceof Map ? f.nations.size : Object.keys(f.nations).length) : 0;
    return {
      ok: true,
      value: {
        ready: !!(h.sim && typeof h.sim.dispatch === 'function' && s && nations > 0),
        nationCount: nations,
        paused: s ? s.paused : null,
        speed: s ? s.speed : null,
        speedIndex: s ? s.speedIndex : null,
        date: s ? s.date : null,
      },
    };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    match bridge.eval_timeout(script, Duration::from_secs(4)).await {
        Ok(v) if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) => {
            v.get("value").cloned().unwrap_or(Value::Null)
        }
        Ok(v) => json!({ "ready": false, "error": v.get("error").cloned().unwrap_or(Value::Null) }),
        Err(e) => json!({ "ready": false, "error": e }),
    }
}