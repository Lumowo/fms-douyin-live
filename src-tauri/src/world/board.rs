//! 势力盘：把「地图上能看见的东西」整理成前端可以直接渲染的一行行数据。
//!
//! 设计约束：任何观众互动都必须落到可见物上（国旗颜色、国名、红圈大小、军团图标）。
//! 所以盘面只给这些字段，不给抽象国力数值——数字留在主播面板。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::link::cdp::CdpBridge;
use crate::world::query;

/// 缓存时长：地图变化以「月」为节奏，2 秒足够新。
const BOARD_TTL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NationCard {
    pub id: u64,
    pub name: String,
    pub full_name: String,
    /// 国旗色（十六进制或 rgb 字符串，前端原样用）
    pub color: Value,
    pub province_count: u64,
    pub capital_province_id: Option<u64>,
    /// 首府省名，用来区分同名势力
    #[serde(default)]
    pub capital_name: String,
    /// 是不是当前最大势力——前端用它高亮「霸主」
    pub leader: bool,
    /// 详情（人口/国库/军力），仅对请求的少数 id 填充
    pub detail: Option<Value>,
}

pub struct Board {
    cache: Mutex<(Option<Instant>, Vec<Value>)>,
}

impl Default for Board {
    fn default() -> Self {
        Self { cache: Mutex::new((None, Vec::new())) }
    }
}

impl Board {
    pub fn new() -> Self {
        Self::default()
    }

    /// 原始行（带缓存）。叠加层每帧都会调，避免把 CDP 打满。
    async fn rows(&self, bridge: &CdpBridge) -> Result<Vec<Value>, String> {
        {
            let guard = self.cache.lock().unwrap();
            if let (Some(at), rows) = &*guard {
                if at.elapsed() < BOARD_TTL && !rows.is_empty() {
                    return Ok(rows.clone());
                }
            }
        }
        let rows = query::nation_rows(bridge).await?;
        let mut guard = self.cache.lock().unwrap();
        *guard = (Some(Instant::now()), rows.clone());
        Ok(rows)
    }

    /// 盘面主体：按省份数从多到少，第一名标 `leader`。
    pub async fn cards(&self, bridge: &CdpBridge, limit: usize, detail_ids: &[u64]) -> Result<Vec<NationCard>, String> {
        let rows = self.rows(bridge).await?;
        let limit = if limit == 0 { rows.len() } else { limit.min(rows.len()) };

        let mut out = Vec::with_capacity(limit);
        for (i, row) in rows.iter().take(limit).enumerate() {
            let id = row.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            out.push(NationCard {
                id,
                name: row.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                full_name: row.get("fullName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                color: row.get("color").cloned().unwrap_or(Value::Null),
                province_count: row.get("provinceCount").and_then(|x| x.as_u64()).unwrap_or(0),
                capital_province_id: row.get("capitalProvinceId").and_then(|x| x.as_u64()),
                capital_name: row.get("capitalName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                leader: i == 0,
                detail: None,
            });
        }

        // 详情只查点名的几个（观众选中的、正在打仗的），不做全量
        if !detail_ids.is_empty() {
            let mut map: HashMap<u64, Value> = HashMap::new();
            for id in detail_ids.iter().take(6) {
                if let Some(d) = query::nation_detail(bridge, *id).await {
                    map.insert(*id, d);
                }
            }
            for card in out.iter_mut() {
                if let Some(d) = map.get(&card.id) {
                    card.detail = Some(d.clone());
                }
            }
        }
        Ok(out)
    }

    /// 主播面板用：盘面 + 世界时钟 + 就绪状态一次给全。
    pub async fn snapshot(&self, bridge: &CdpBridge) -> Value {
        let cards = self.cards(bridge, 0, &[]).await.unwrap_or_default();
        let clock = query::sim_clock(bridge).await.unwrap_or(Value::Null);
        let ready = crate::world::intent::readiness(bridge).await;
        serde_json::json!({ "cards": cards, "clock": clock, "ready": ready })
    }

    pub fn invalidate(&self) {
        let mut guard = self.cache.lock().unwrap();
        *guard = (None, Vec::new());
    }
}