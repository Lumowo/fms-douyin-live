//! 镜头控制：把观众的眼睛带到正在发生事情的地方。
//!
//! 本文件的每个方法都已在运行中的游戏里实测过（2026-12，游戏 2026.11.18 版）。
//! 实测结论：
//!
//! - 只有 `host.getCamera()` / `host.setCamera({x,y,scale})` 是稳定可用的；
//! - **`setCamera` 的 x/y 是屏幕平移量，不是世界坐标**（详见 `pan_to` 的注释，这是
//!   「点了定位地图却一片空白」的根因）；
//! - `host.setCameraFollow(target)` **只认 `kind: 'army' | 'navy'`**，其他 kind 会被
//!   `_tickCameraFollow` 直接当成「取消跟随」，所以势力/省份不能走跟随；
//! - 势力质心在渲染帧里：`getRenderFrame().nations`（Map）每项的 `center: [x, y]`；
//! - 省份质心在标注布局的上下文里：`host._nationLabelLayout.ctx.provinces[id].center`。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use crate::link::cdp::CdpBridge;

/// 每次自动切镜头领一张票，只有最新一张票才能把镜头拉回全景。
static FOCUS_TICKET: AtomicU64 = AtomicU64::new(0);
/// 自动切镜头后停留多久再回全景（毫秒）。太短看不清，太长会把直播卡在一个角落。
pub const AUTO_RETURN_MS: u64 = 25_000;

pub fn new_ticket() -> u64 {
    FOCUS_TICKET.fetch_add(1, Ordering::SeqCst) + 1
}

pub fn ticket_is_current(ticket: u64) -> bool {
    FOCUS_TICKET.load(Ordering::SeqCst) == ticket
}

const CAMERA_TIMEOUT: Duration = Duration::from_secs(5);
/// 跟随军队时用的缩放。太近看不到战局，太远看不出是哪支。
const ARMY_SCALE: f64 = 1.6;
/// 定位势力时用的缩放。
const NATION_SCALE: f64 = 1.05;
/// 定位省份时用的缩放（比势力再近一档）。
const PROVINCE_SCALE: f64 = 1.6;

async fn eval(bridge: &CdpBridge, script: String) -> Result<Value, String> {
    match bridge.eval_timeout(&script, CAMERA_TIMEOUT).await {
        Ok(v) => {
            if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                Ok(v.get("value").cloned().unwrap_or(Value::Null))
            } else {
                Err(v.get("error").and_then(|x| x.as_str()).unwrap_or("镜头调用失败").to_string())
            }
        }
        Err(e) => Err(e),
    }
}

/// 军团/舰队跟随。这是游戏原生支持的两种跟随目标。
async fn follow_moving(bridge: &CdpBridge, kind: &str, id: u64) -> Result<Value, String> {
    let k = serde_json::to_string(kind).unwrap_or_else(|_| "\"army\"".into());
    let script = format!(
        r#"(() => {{
  try {{
    const h = window.host;
    if (typeof h.setCameraFollow !== 'function') return {{ ok: false, error: '没有 setCameraFollow' }};
    h.setCameraFollow({{ kind: {k}, id: {id} }});
    const cam = h.getCamera ? h.getCamera() : null;
    return {{ ok: true, value: {{ how: 'follow', kind: {k}, id: {id}, scale: {ARMY_SCALE}, camera: cam }} }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
    );
    eval(bridge, script).await
}

/// 把镜头挪到某个世界坐标（`setCamera` 是平移，不是跟随）。
///
/// **坑（2026-12 实测）**：`setCamera({x, y})` 里的 `x/y` 是「地图容器在屏幕上的平移量」，
/// 不是世界坐标。直接把质心塞进去，等于把整张地图推到屏幕外 —— 画面变成一片空白米色底，
/// 而 `getCamera()` 还会精确回读你传的值，极具迷惑性。
///
/// 正确换算（抄自游戏自己的 `_focusPoint`）：
/// `camX = 视口中心X − 世界X × scale`，其中视口要扣掉 `host.viewInset`（底部菜单栏等遮挡）。
async fn pan_to(bridge: &CdpBridge, x: f64, y: f64, scale: f64, label: &str) -> Result<Value, String> {
    let script = format!(
        r#"(() => {{
  try {{
    const h = window.host;
    if (typeof h.setCamera !== 'function') return {{ ok: false, error: '没有 setCamera' }};
    if (typeof h.setCameraFollow === 'function') h.setCameraFollow(null);
    const size = (h.driver && h.driver.getScreenSize && h.driver.getScreenSize()) || null;
    const inset = h.viewInset || {{}};
    const left = Math.max(0, inset.left || 0), right = Math.max(0, inset.right || 0);
    const top = Math.max(0, inset.top || 0), bottom = Math.max(0, inset.bottom || 0);
    const sw = (size && size.width) || 1920, sh = (size && size.height) || 1080;
    const vw = Math.max(1, sw - left - right), vh = Math.max(1, sh - top - bottom);
    const cx = left + vw / 2, cy = top + vh / 2;
    const s = {scale};
    h.setCamera({{ x: cx - ({x}) * s, y: cy - ({y}) * s, scale: s }});
    const cam = h.getCamera ? h.getCamera() : null;
    return {{ ok: true, value: {{ how: 'pan', label: "{label}", world: [{x}, {y}], screen: [sw, sh], viewport: [vw, vh], scale: s, camera: cam }} }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
    );
    eval(bridge, script).await
}

/// 势力质心（渲染帧 `nations` Map 里的 `center`），读不到再退 `nationLabelCenter`。
async fn nation_center(bridge: &CdpBridge, id: u64) -> Result<(f64, f64), String> {
    let script = format!(
        r#"(() => {{
  try {{
    const h = window.host;
    const f = h.getRenderFrame && h.getRenderFrame();
    const m = f && f.nations;
    if (m) {{
      const n = m instanceof Map ? m.get({id}) : m[{id}];
      if (n && Array.isArray(n.center)) return {{ ok: true, value: {{ x: n.center[0], y: n.center[1] }} }};
    }}
    if (typeof h.nationLabelCenter === 'function') {{
      const c = h.nationLabelCenter({id});
      if (c && Number.isFinite(c.x)) return {{ ok: true, value: {{ x: c.x, y: c.y }} }};
    }}
    return {{ ok: false, error: '读不到势力质心' }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
    );
    let v = eval(bridge, script).await?;
    let x = v.get("x").and_then(|x| x.as_f64()).ok_or("势力质心缺 x")?;
    let y = v.get("y").and_then(|y| y.as_f64()).ok_or("势力质心缺 y")?;
    Ok((x, y))
}

/// 省份质心：`host._nationLabelLayout.ctx.provinces[id].center`。
async fn province_center(bridge: &CdpBridge, id: u64) -> Result<(f64, f64), String> {
    let script = format!(
        r#"(() => {{
  try {{
    const h = window.host;
    const L = h._nationLabelLayout;
    const provs = L && L.ctx && L.ctx.provinces;
    const p = Array.isArray(provs) ? provs[{id}] : null;
    if (p && Array.isArray(p.center)) return {{ ok: true, value: {{ x: p.center[0], y: p.center[1], name: p.name }} }};
    return {{ ok: false, error: '读不到省份质心' }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
    );
    let v = eval(bridge, script).await?;
    let x = v.get("x").and_then(|x| x.as_f64()).ok_or("省份质心缺 x")?;
    let y = v.get("y").and_then(|y| y.as_f64()).ok_or("省份质心缺 y")?;
    Ok((x, y))
}

/// 跟随/定位某个对象。`kind` 取 `"nation"` | `"province"` | `"army"` | `"navy"`。
pub async fn follow(bridge: &CdpBridge, kind: &str, id: u64) -> Result<Value, String> {
    match kind {
        "army" | "navy" => follow_moving(bridge, kind, id).await,
        "province" => {
            let (x, y) = province_center(bridge, id).await?;
            pan_to(bridge, x, y, PROVINCE_SCALE, "province").await
        }
        _ => {
            let (x, y) = nation_center(bridge, id).await?;
            pan_to(bridge, x, y, NATION_SCALE, "nation").await
        }
    }
}

/// 释放跟随，回到自由视角。
pub async fn release(bridge: &CdpBridge) -> Result<Value, String> {
    let script = r#"(() => {
  const h = window.host;
  if (typeof h.setCameraFollow !== 'function') return { ok: false, error: '没有 setCameraFollow' };
  h.setCameraFollow(null);
  return { ok: true, value: { how: 'release', camera: h.getCamera ? h.getCamera() : null } };
})()"#;
    eval(bridge, script.to_string()).await
}

/// 把镜头挪到某个省份中心。
pub async fn center_province(bridge: &CdpBridge, province_id: u64) -> Result<Value, String> {
    let (x, y) = province_center(bridge, province_id).await?;
    pan_to(bridge, x, y, PROVINCE_SCALE, "province").await
}

/// 整图居中（推演开始前、或观众投票结束后的复位）。
pub async fn center(bridge: &CdpBridge) -> Result<Value, String> {
    let script = r#"(() => {
  try {
    const h = window.host;
    if (typeof h.setCameraFollow === 'function') h.setCameraFollow(null);
    if (typeof h.centerCamera !== 'function') return { ok: false, error: '没有 centerCamera' };
    h.centerCamera();
    return { ok: true, value: { how: 'center', camera: h.getCamera ? h.getCamera() : null } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;
    eval(bridge, script.to_string()).await
}

/// 事件 → 镜头的一步到位入口。返回 `{ok, how, kind, id}`，`how` 用于日志与前端提示。
pub async fn focus(bridge: &CdpBridge, kind: &str, id: u64) -> Value {
    match follow(bridge, kind, id).await {
        Ok(v) => {
            let how = v.get("how").cloned().unwrap_or(Value::Null);
            json!({ "ok": true, "how": how, "kind": kind, "id": id, "camera": v.get("camera").cloned().unwrap_or(Value::Null) })
        }
        Err(e) => json!({ "ok": false, "how": Value::Null, "kind": kind, "id": id, "error": e }),
    }
}