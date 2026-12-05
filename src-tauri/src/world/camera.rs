//! 镜头控制：把观众的眼睛带到正在发生事情的地方。
//!
//! ⚠️ 待实测：游戏暴露的镜头 API 名称尚未在运行中的游戏里逐个验证，
//! 因此这里按「候选列表逐个试」实现，成功即返回命中的方法名。
//! 实测确认后应把这层削成一条固定调用。

use std::time::Duration;

use serde_json::{json, Value};

use crate::link::cdp::CdpBridge;

const CAMERA_TIMEOUT: Duration = Duration::from_secs(5);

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

/// 跟随某个对象（国家 / 省份 / 军团）。
/// `kind` 取 `"nation"` | `"province"` | `"army"`（写入 game 的 type 字段）。
pub async fn follow(bridge: &CdpBridge, kind: &str, id: u64) -> Result<Value, String> {
    let k = serde_json::to_string(kind).unwrap_or_else(|_| "\"nation\"".into());
    let script = format!(
        r#"(async () => {{
  const target = {{ type: {k}, id: {id} }};
  const h = window.host;
  const attempts = [
    ['host.setCameraFollow', () => h.setCameraFollow(target)],
    ['host.camera.follow', () => h.camera && h.camera.follow && h.camera.follow(target)],
    ['host.camera.setFollow', () => h.camera && h.camera.setFollow && h.camera.setFollow(target)],
    ['host.focusOn', () => h.focusOn && h.focusOn(target)],
    ['host.editor.focusOn', () => h.editor && h.editor.focusOn && h.editor.focusOn(target)],
  ];
  for (const [name, fn] of attempts) {{
    try {{
      const r = fn();
      return {{ ok: true, value: {{ method: name, result: r === undefined ? null : r }} }};
    }} catch (e) {{ /* 接口不存在或签名不符，试下一个 */ }}
  }}
  return {{ ok: false, error: '没有可用的镜头跟随接口' }};
}})()"#
    );
    eval(bridge, script).await
}

/// 释放跟随，回到自由视角。
pub async fn release(bridge: &CdpBridge) -> Result<Value, String> {
    let script = r#"(() => {
  const h = window.host;
  const attempts = [
    ['host.setCameraFollow(null)', () => h.setCameraFollow(null)],
    ['host.camera.follow(null)', () => h.camera && h.camera.follow && h.camera.follow(null)],
    ['host.camera.release', () => h.camera && h.camera.release && h.camera.release()],
  ];
  for (const [name, fn] of attempts) {
    try { const r = fn(); return { ok: true, value: { method: name, result: r === undefined ? null : r } }; } catch (e) {}
  }
  return { ok: false, error: '没有可用的解除跟随接口' };
})()"#;
    eval(bridge, script.to_string()).await
}

/// 把镜头挪到某个省份中心（跟随接口不可用时的兜底）。
pub async fn center_province(bridge: &CdpBridge, province_id: u64) -> Result<Value, String> {
    let script = format!(
        r#"(async () => {{
  try {{
    const h = window.host;
    const p = await h.sim.query('provinceEditor', {{ provinceId: {province_id} }});
    const c = p && Array.isArray(p.center) ? p.center : null;
    if (!c) return {{ ok: false, error: '无法读取省份坐标' }};
    const attempts = [
      ['host.centerCamera', () => h.centerCamera(c[0], c[1])],
      ['host.camera.centerOn', () => h.camera && h.camera.centerOn && h.camera.centerOn(c[0], c[1])],
      ['host.setCamera', () => h.setCamera && h.setCamera({{ x: c[0], y: c[1] }})],
    ];
    for (const [name, fn] of attempts) {{
      try {{ const r = fn(); return {{ ok: true, value: {{ method: name, x: c[0], y: c[1] }} }}; }} catch (e) {{}}
    }}
    return {{ ok: false, error: '没有可用的镜头定位接口' }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
    );
    eval(bridge, script).await
}

/// 事件 → 镜头的一步到位入口：先试跟随，失败再试定位。
/// 返回 `{ok, how}`，`how` 用于日志与前端提示。
pub async fn focus(bridge: &CdpBridge, kind: &str, id: u64) -> Value {
    if let Ok(v) = follow(bridge, kind, id).await {
        return json!({ "ok": true, "how": v.get("method").cloned().unwrap_or(Value::Null), "kind": kind, "id": id });
    }
    if kind == "province" {
        if let Ok(v) = center_province(bridge, id).await {
            return json!({ "ok": true, "how": v.get("method").cloned().unwrap_or(Value::Null), "kind": kind, "id": id });
        }
    }
    json!({ "ok": false, "how": Value::Null, "kind": kind, "id": id, "error": "镜头接口均不可用" })
}