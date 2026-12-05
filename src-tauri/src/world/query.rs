//! 读通道：把游戏的只读接口摊平成 Rust 函数。
//!
//! 只读、无副作用，所以不做限流也不排队——叠加层每秒都可能刷新。

use std::time::Duration;

use serde_json::{json, Value};

use crate::link::cdp::CdpBridge;

const READ_TIMEOUT: Duration = Duration::from_secs(8);

fn wrap(call: String) -> String {
    format!(
        r#"(async () => {{
  try {{
    const r = await {call};
    return {{ ok: true, value: r === undefined ? null : r }};
  }} catch (e) {{
    return {{ ok: false, error: String((e && e.message) || e) }};
  }}
}})()"#
    )
}

async fn call(bridge: &CdpBridge, expr: String) -> Result<Value, String> {
    match bridge.eval_timeout(&expr, READ_TIMEOUT).await {
        Ok(v) => {
            if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                Ok(v.get("value").cloned().unwrap_or(Value::Null))
            } else {
                Err(v.get("error").and_then(|x| x.as_str()).unwrap_or("读取失败").to_string())
            }
        }
        Err(e) => Err(e),
    }
}

/// `sim.read(name, params)` —— 轻量快照（国运、人口、金币等单值）
pub async fn read(bridge: &CdpBridge, name: &str, params: Value) -> Result<Value, String> {
    let n = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into());
    let p = params.to_string();
    call(bridge, wrap(format!("window.host.sim.read({n}, {p})"))).await
}

/// `sim.query(name, params)` —— 结构化查询（inspector、nationEditor、军团列表等）
pub async fn query(bridge: &CdpBridge, name: &str, params: Value) -> Result<Value, String> {
    let n = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into());
    let p = params.to_string();
    call(bridge, wrap(format!("window.host.sim.query({n}, {p})"))).await
}

/// 整张地图的显示状态（国家、省份、外交关系）。叠加层的主力数据源。
pub async fn display_state(bridge: &CdpBridge) -> Result<Value, String> {
    call(bridge, wrap("window.host.getDisplayState()".into())).await
}

/// 渲染帧：含 `nationById()`、贸易协定、附庸关系等图结构信息。
pub async fn render_frame(bridge: &CdpBridge) -> Result<Value, String> {
    let script = r#"(() => {
  try {
    const h = window.host;
    const f = typeof h.getRenderFrame === 'function' ? h.getRenderFrame() : null;
    if (!f) return { ok: false, error: '渲染帧不可用' };
    const s = f.nationById ? f.nationById(0) : null;
    return { ok: true, value: {
      nationCount: (f.nations || []).length,
      hasNationById: typeof f.nationById === 'function',
      sample: s ? Object.keys(s).slice(0, 24) : [],
    } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    call(bridge, script.to_string()).await
}

/// 各国一行摘要：名字、颜色、省份数、首都。给势力盘和礼物墙用。
pub async fn nation_rows(bridge: &CdpBridge) -> Result<Vec<Value>, String> {
    let script = r#"(() => {
  try {
    const ds = window.host.getDisplayState();
    const rows = (ds.nations || [])
      .filter((n) => n.active && !n.isWasteland && !n.isBlankState && (n.provinceIds || []).length)
      .map((n) => ({
        id: n.id,
        name: n.name,
        fullName: n.fullName || n.name,
        color: n.color || n.fillColor || null,
        capitalProvinceId: n.capitalProvinceId == null ? null : n.capitalProvinceId,
        provinceCount: (n.provinceIds || []).length,
      }));
    rows.sort((a, b) => b.provinceCount - a.provinceCount);
    return { ok: true, value: rows };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    let v = call(bridge, script.to_string()).await?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

/// 势力详情：人口 / 国库 / 军力。逐个查，失败容忍返回 null。
/// 字段名随版本可能变化，调用方须按 Option 处理。
pub async fn nation_detail(bridge: &CdpBridge, nation_id: u64) -> Option<Value> {
    if let Ok(v) = query(bridge, "nationEditor", json!({ "nationId": nation_id })).await {
        if let Some(fields) = v.get("fields") {
            return Some(fields.clone());
        }
        if !v.is_null() {
            return Some(v);
        }
    }
    None
}

/// 当前世界时间与推演速度，解说用来判断「这一回合讲什么」。
pub async fn sim_clock(bridge: &CdpBridge) -> Result<Value, String> {
    let script = r#"(() => {
  try {
    const h = window.host;
    const s = (typeof h.getSimState === 'function') ? h.getSimState() : (h.sim ? h.sim.getState() : null);
    const out = { year: null, month: null, speed: null, paused: null };
    if (s) {
      out.year = s.year ?? s.currentYear ?? null;
      out.month = s.month ?? s.currentMonth ?? null;
      out.speed = s.speed ?? s.simSpeed ?? null;
      out.paused = s.paused ?? s.isPaused ?? null;
    }
    return { ok: true, value: out };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    call(bridge, script.to_string()).await
}