//! 读通道：把游戏的只读接口摊平成 Rust 函数。
//!
//! 只读、无副作用，所以不做限流也不排队——叠加层每秒都可能刷新。

use std::time::Duration;

use serde_json::Value;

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

/// `sim.query(name, params)` —— 结构化查询（`mapSelection`、`worldPulse`、`historyTimeline` 等）
///
/// ⚠️ 已实测：`nationEditor` 在本版本恒返回 `null`，势力资料要走 `mapSelection`。
pub async fn query(bridge: &CdpBridge, name: &str, params: Value) -> Result<Value, String> {
    let n = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into());
    let p = params.to_string();
    call(bridge, wrap(format!("window.host.sim.query({n}, {p})"))).await
}

/// 整张地图的显示状态（国家、省份、视图）。
///
/// 实测 `host.getDisplayState()` 存在且好用，返回
/// `{revision, nations[], provinces, views, nationsById, catalogs, ...}`。
/// 这里在它基础上补一帧 `enemyPairs` / `date`，省得调用方再取一次渲染帧。
pub async fn display_state(bridge: &CdpBridge) -> Result<Value, String> {
    let script = r#"(() => {
  try {
    const h = window.host;
    if (typeof h.getDisplayState !== 'function') return { ok: false, error: '没有 getDisplayState' };
    const ds = h.getDisplayState() || {};
    const f = h.getRenderFrame && h.getRenderFrame();
    return { ok: true, value: {
      ...ds,
      enemyPairs: f && f.enemyPairs instanceof Set ? [...f.enemyPairs] : [],
      date: f ? f.date || null : null,
    } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    call(bridge, script.to_string()).await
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

/// 各国一行摘要：名字、颜色、省份数、首都、质心。给势力盘和礼物墙用。
///
/// 数据源是渲染帧的 `nations`——注意它是 **Map**（`get(id)`），不是数组，
/// 每项还带 `center: [x, y]`（世界坐标，镜头定位直接用）。
pub async fn nation_rows(bridge: &CdpBridge) -> Result<Vec<Value>, String> {
    let script = r#"(() => {
  try {
    const h = window.host;
    const f = h.getRenderFrame && h.getRenderFrame();
    if (!f || !f.nations) return { ok: false, error: '渲染帧不可用' };
    const m = f.nations;
    const list = m instanceof Map ? [...m.values()] : Object.values(m);
    const hex = (c) => {
      if (typeof c === 'string') return c;
      if (!Number.isFinite(c)) return null;
      return '#' + (c >>> 0 & 0xffffff).toString(16).padStart(6, '0');
    };
    const ds = h.getDisplayState && h.getDisplayState();
    const provName = new Map(((ds && ds.provinces) || []).map((p) => [p.id, p.name || '']));
    const rows = list
      .filter((n) => n && n.active !== false && !n.isWasteland && !n.isBlankState && (n.provinceIds || []).length)
      .map((n) => ({
        id: n.id,
        name: n.name,
        fullName: n.fullName || n.name,
        color: hex(n.color),
        capitalProvinceId: n.capitalProvinceId == null ? null : n.capitalProvinceId,
        capitalName: n.capitalProvinceId == null ? '' : (provName.get(n.capitalProvinceId) || ''),
        provinceCount: (n.provinceIds || []).length,
        center: Array.isArray(n.center) ? n.center : null,
        cultureName: n.cultureName || null,
        allyIds: n.allyIds || [],
        vassalIds: n.vassalIds || [],
        overlordId: n.overlordId == null ? null : n.overlordId,
      }));
    rows.sort((a, b) => b.provinceCount - a.provinceCount || a.id - b.id);
    return { ok: true, value: rows };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    let v = call(bridge, script.to_string()).await?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

/// 势力详情：人口 / 政体 / 文化 / 省份列表 + 附庸外交关系。
///
/// 走游戏自己的情报面板查询 `sim.query('mapSelection', {provinceId})`：
/// 传入该势力任一省份会解析成「势力」条目，`details` 就是面板上那几行。
/// 兜底再退到 `sim.read('nation', {id})`（只有基础字段）。
pub async fn nation_detail(bridge: &CdpBridge, nation_id: u64) -> Option<Value> {
    let script = format!(
        r#"(async () => {{
  try {{
    const h = window.host;
    const id = {nation_id};
    const f = h.getRenderFrame && h.getRenderFrame();
    const m = f && f.nations;
    const list = m instanceof Map ? [...m.values()] : Object.values(m || {{}});
    const n = list.find((x) => x && x.id === id) || null;
    const base = n ? {{
      center: Array.isArray(n.center) ? n.center : null,
      cultureName: n.cultureName || null,
      allyIds: n.allyIds || [],
      vassalIds: n.vassalIds || [],
      overlordId: n.overlordId == null ? null : n.overlordId,
      capitalProvinceId: n.capitalProvinceId == null ? null : n.capitalProvinceId,
    }} : {{}};

    const pid = n ? (n.capitalProvinceId ?? (n.provinceIds || [])[0]) : null;
    if (pid != null) {{
      const sel = await h.sim.query('mapSelection', {{ provinceId: pid }});
      if (sel && sel.empty === false) {{
        return {{ ok: true, value: {{
          source: 'mapSelection',
          title: sel.title || null,
          color: sel.color || null,
          population: sel.population ?? null,
          provinceCount: sel.provinceCount ?? null,
          provinceNames: sel.provinceNames || [],
          details: sel.details || [],
          nationNames: sel.nationNames || [],
          ...base,
        }} }};
      }}
    }}

    const r = await h.sim.read('nation', {{ id }});
    if (r) return {{ ok: true, value: {{ source: 'read', title: r.fullName || r.name || null, population: null, provinceCount: (r.provinceIds || []).length, provinceNames: [], details: [], ...base }} }};
    return {{ ok: false, error: '读不到势力详情' }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
    );
    call(bridge, script).await.ok()
}

/// 当前世界时间与推演速度，解说用来判断「这一回合讲什么」。
///
/// 实测：`host.getSimState()` 与 `host.sim.getState()` 返回同一份结构
/// （`{paused, speedIndex, speed, stepCount, time, date:{year,month,day}}`），
/// 这里优先走 `sim.getState()`，与指令通道同源。
pub async fn sim_clock(bridge: &CdpBridge) -> Result<Value, String> {
    let script = r#"(() => {
  try {
    const h = window.host;
    const s = (h.sim && typeof h.sim.getState === 'function')
      ? h.sim.getState()
      : (typeof h.getSimState === 'function' ? h.getSimState() : null);
    if (!s) return { ok: true, value: { year: null, month: null, speed: null, paused: null } };
    const d = s.date || {};
    return { ok: true, value: {
      year: d.year ?? null,
      month: d.month ?? null,
      day: d.day ?? null,
      speed: s.speed ?? null,
      speedIndex: s.speedIndex ?? null,
      paused: s.paused ?? null,
      time: s.time ?? null,
    } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    call(bridge, script.to_string()).await
}

/// 某势力的交战对手：用渲染帧的 `isAtWar(a,b)` / `enemyPairs` 现算。
/// 返回 `[{targetId, name}]`（游戏不在这里给 warId）。
pub async fn wars_for(bridge: &CdpBridge, nation_id: u64) -> Vec<Value> {
    let script = format!(
        r#"(() => {{
  try {{
    const h = window.host;
    const f = h.getRenderFrame && h.getRenderFrame();
    if (!f || !f.isAtWar) return {{ ok: true, value: [] }};
    const id = {nation_id};
    const m = f.nations;
    const list = m instanceof Map ? [...m.values()] : Object.values(m || {{}});
    const out = [];
    for (const n of list) {{
      if (!n || n.id === id || n.active === false) continue;
      if (f.isAtWar(id, n.id)) out.push({{ targetId: n.id, name: n.name, provinceCount: (n.provinceIds || []).length }});
    }}
    return {{ ok: true, value: out }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
    );
    match call(bridge, script).await {
        Ok(Value::Array(v)) => v,
        _ => Vec::new(),
    }
}