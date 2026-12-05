//! 地图切换：通过 CDP 调用游戏的存档库（`window.fmsPlatform.saves`）列出与加载本机存档。
//!
//! 加载后游戏的 `generationToken` 会变化，控制台已有的换图检测（`handlers::sync_generation`）
//! 会自动清空观众归属并提示重新加入，无需在此额外处理。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::world::service::GameService;

/// 加载存档时给游戏的最长等待时间（大地图加载可能较慢）。
const LOAD_TIMEOUT: Duration = Duration::from_secs(90);

/// 一条本机存档
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveEntry {
    pub name: String,
    pub saved_at: Option<String>,
    pub byte_length: u64,
    pub game_date: Option<String>,
}

/// 列出游戏「本机存档」库中的存档。
const JS_LIST_MAPS: &str = r#"(async () => {
  try {
    const lib = window.fmsPlatform && window.fmsPlatform.saves;
    if (!lib || typeof lib.list !== 'function') return { ok: false, error: '游戏未暴露存档接口' };
    const entries = await lib.list();
    const fmtDate = (m) => {
      if (!m || !m.gameDate) return null;
      const d = m.gameDate;
      return d.year + '-' + String(d.month).padStart(2, '0') + '-' + String(d.day).padStart(2, '0');
    };
    const items = (entries || []).map((s) => ({
      name: s.name,
      savedAt: s.savedAt || null,
      byteLength: Number(s.byteLength) || 0,
      gameDate: fmtDate(s.meta),
    }));
    return { ok: true, value: items };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 按存档名读取字节并交给 `host.loadSaveFile` / `host.loadFmsFromFile` 加载。
const JS_LOAD_MAP: &str = r#"(async () => {
  try {
    if (window.host && window.host._mapJobRunning) return { ok: false, error: '地图任务进行中，请稍候再试' };
    const lib = window.fmsPlatform && window.fmsPlatform.saves;
    if (!lib || typeof lib.read !== 'function') return { ok: false, error: '游戏未暴露存档接口' };
    const name = __NAME_JSON__;
    const r = await lib.read(name);
    if (!r) return { ok: false, error: '读取存档失败' };
    const fileName = r.name || name;
    const file = new File([r.bytes], fileName);
    if (/\.save$/i.test(fileName)) {
      await window.host.loadSaveFile(file);
    } else {
      await window.host.loadFmsFromFile(file);
    }
    return { ok: true, value: { name: fileName } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

impl GameService {
    /// 列出游戏本机存档（`.save`）。
    pub async fn list_maps(&self) -> Result<Vec<SaveEntry>, String> {
        let value = self.run(JS_LIST_MAPS.to_string()).await?;
        serde_json::from_value(value).map_err(|e| format!("解析存档列表失败：{e}"))
    }

    /// 加载指定存档，返回 `{ ok, name }` 或 `{ ok:false, error }`。
    pub async fn load_map(&self, name: &str) -> Value {
        let expr = JS_LOAD_MAP.replace(
            "__NAME_JSON__",
            &serde_json::to_string(name).unwrap_or_else(|_| "null".into()),
        );
        match self.run_timeout(expr, LOAD_TIMEOUT).await {
            Ok(v) => {
                let loaded = v
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(name)
                    .to_string();
                json!({ "ok": true, "name": loaded })
            }
            Err(err) => json!({ "ok": false, "error": err }),
        }
    }
}
