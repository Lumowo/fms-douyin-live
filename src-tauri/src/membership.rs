//! 观众归属：只映射到游戏内已有势力，不创建；持久化到 data/membership.json。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::state::now_ms;

/// NFKC + 去空白 + 小写，保证「大 魏」「ＡＢＣ」这类输入能匹配到同一个势力名。
pub fn normalize_name(raw: &str) -> String {
    raw.nfkc()
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Membership {
    pub viewer_id: String,
    pub display_name: String,
    pub nation_id: u64,
    pub nation_name: String,
    #[serde(default)]
    pub generation: Option<Value>,
    pub joined_at: i64,
}

pub enum JoinOutcome {
    Joined(Membership),
    Duplicate(Membership),
    Conflict { error: String, membership: Membership },
}

pub struct MembershipStore {
    path: PathBuf,
    items: Vec<Membership>,
}

impl MembershipStore {
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let items = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|json| json.get("viewers").cloned())
            .and_then(|value| serde_json::from_value::<Vec<Membership>>(value).ok())
            .unwrap_or_default();
        Self { path, items }
    }

    pub fn list(&self) -> Vec<Membership> {
        self.items.clone()
    }

    pub fn get(&self, viewer_id: &str) -> Option<Membership> {
        self.items.iter().find(|m| m.viewer_id == viewer_id).cloned()
    }

    pub fn join(
        &mut self,
        viewer_id: &str,
        display_name: &str,
        nation_id: u64,
        nation_name: &str,
        generation: Option<Value>,
    ) -> JoinOutcome {
        if let Some(existing) = self.get(viewer_id) {
            if existing.nation_id == nation_id {
                return JoinOutcome::Duplicate(existing);
            }
            return JoinOutcome::Conflict {
                error: format!("已加入「{}」，不能重复加入其他势力", existing.nation_name),
                membership: existing,
            };
        }
        let item = Membership {
            viewer_id: viewer_id.to_string(),
            display_name: display_name.to_string(),
            nation_id,
            nation_name: nation_name.to_string(),
            generation,
            joined_at: now_ms(),
        };
        self.items.push(item.clone());
        self.save();
        JoinOutcome::Joined(item)
    }

    /// 势力灭亡后允许改投：先移除旧归属再重新加入。
    pub fn leave(&mut self, viewer_id: &str) -> Option<Membership> {
        let index = self.items.iter().position(|m| m.viewer_id == viewer_id)?;
        let removed = self.items.remove(index);
        self.save();
        Some(removed)
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.save();
    }

    fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let data = serde_json::json!({ "viewers": self.items });
        if let Ok(text) = serde_json::to_string_pretty(&data) {
            let _ = std::fs::write(&self.path, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_folds_width_and_space() {
        assert_eq!(normalize_name("  大 魏 "), "大魏");
        assert_eq!(normalize_name("ＡＢＣ"), "abc");
    }

    #[test]
    fn join_then_conflict_then_leave() {
        let dir = std::env::temp_dir().join(format!("fms-new-membership-{}", std::process::id()));
        let file = dir.join("membership.json");
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = MembershipStore::load(&file);
        assert!(matches!(store.join("u1", "观众", 1, "魏", None), JoinOutcome::Joined(_)));
        assert!(matches!(store.join("u1", "观众", 1, "魏", None), JoinOutcome::Duplicate(_)));
        assert!(matches!(store.join("u1", "观众", 2, "蜀", None), JoinOutcome::Conflict { .. }));
        store.leave("u1");
        assert!(store.get("u1").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
