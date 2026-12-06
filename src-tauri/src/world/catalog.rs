//! 礼物动作目录：key → 简短标签 / 详细说明。
//! 供前端规则表下拉与「测试动作」按钮共用。

/// 16 个可用动作：(key, 简短标签)
///
/// 这就是旧版（fms-douyin-live v0.3.0）沿用的那套动作，一行没改。
/// 新版试验过的五个（换首领 / 注资 / 掠夺 / 挥师 / 斩军）已经撤掉：
/// 它们要么在画面上看不出来，要么目标选择不可解释，直播里反而让人困惑。
pub const ACTIONS: [(&str, &str); 16] = [
    ("placeArmy", "增兵：本国首都放置 1 支随机军队"),
    ("lowerCorruption", "反腐：本国腐化降低一档"),
    ("ceasefire", "停战：与一个交战方停战"),
    ("declareWar", "宣战：向随机他国开战"),
    ("alliance", "结盟：与随机他国结盟"),
    ("vassalize", "收附庸：将最弱国家收为附庸"),
    ("expand", "扩张：本国扩张 1 个省份"),
    ("annex", "吞并：吞并最弱国家"),
    ("tradeAgreement", "签贸易：与随机他国签订贸易协定"),
    ("cancelTrade", "废贸易：废除一项贸易协定"),
    ("releaseVassal", "解除附庸：释放自己的一个附庸"),
    ("exitAlliance", "退出同盟：本国退出当前同盟"),
    ("dissolveAlliance", "解散同盟：本国解散当前同盟"),
    ("independence", "独立：脱离宗主国（仅附庸可用）"),
    ("inciteRebellion", "煽动叛乱：让周边最强国家 1 省叛乱"),
    ("civilWar", "内战：让周边最强国家爆发内战"),
];

/// 观众白名单：旧版就是 16 个全开，这里保留同名函数方便以后收窄。
pub fn audience_allowed(action: &str) -> bool {
    is_valid(action)
}

/// 主播专用动作（旧版没有收窄，恒为空）。
pub fn host_only(action: &str) -> bool {
    !audience_allowed(action)
}

/// 主播专用动作列表（前端给规则表已有行打「仅主播」后缀用）
pub fn host_only_list() -> Vec<&'static str> {
    ACTIONS
        .iter()
        .map(|(key, _)| *key)
        .filter(|key| host_only(key))
        .collect()
}

/// 动作详细说明（规则悬浮提示与新增规则说明共用）
pub const ACTION_DETAILS: [(&str, &str); 16] = [
    ("placeArmy", "在该势力首都放置 1 支随机兵种；若配置里指定了固定兵种则使用该兵种。每次触发 1 支。"),
    ("lowerCorruption", "把该势力国运值下调一档：政治清明 → 轻度腐败 → 中度腐败 → 严重腐败；已是最高档时提示无法再降。"),
    ("ceasefire", "从该势力当前交战对手中依次尝试，与第一个接受的对象停战；没有交战时不生效。"),
    ("declareWar", "排除当前交战方后随机挑选其他势力，最多尝试 3 个，向第一个接受的目标宣战。"),
    ("alliance", "排除当前交战方后随机挑选其他势力，最多尝试 3 个，与第一个接受的目标结盟。"),
    ("vassalize", "排除当前交战方，按省份数从少到多挑选其他势力，最多尝试 3 个，将第一个接受的最弱势力收为附庸。"),
    ("expand", "优先扩张无主陆地省份；没有无主地时改为夺取相邻其他势力的一省，随机尝试最多 3 个。"),
    ("annex", "不排除交战方，按省份数从少到多挑选其他势力，最多尝试 3 个，直接吞并第一个接受的最弱国家。"),
    ("tradeAgreement", "排除交战方后随机挑选其他势力，最多尝试 3 个，与第一个满足连通与关系条件的国家签订贸易协定。"),
    ("cancelTrade", "从该势力当前的贸易伙伴中随机挑选，最多尝试 3 个，废除一项贸易协定。"),
    ("releaseVassal", "从该势力自己的附庸中随机挑选，最多尝试 3 个，解除其中一个附庸关系。"),
    ("exitAlliance", "让该势力退出当前同盟；未加入同盟时提示“当前没有加入同盟”。"),
    ("dissolveAlliance", "让该势力解散当前同盟；未加入同盟时提示“当前没有加入同盟”。"),
    ("independence", "仅附庸国可用：脱离宗主国独立；非附庸时提示“不是附庸国”。"),
    ("inciteRebellion", "先找与该势力省份相邻的其他势力，按国力（inspector.strength，读取失败时按省份数）选最强的一个，在其随机一个省份煽动叛乱。"),
    ("civilWar", "先找与该势力省份相邻的其他势力，按国力（inspector.strength，读取失败时按省份数）选最强的一个，让该国爆发内战（需满足家族条件）。"),
];

pub fn is_valid(action: &str) -> bool {
    ACTIONS.iter().any(|(key, _)| *key == action)
}

pub fn label(action: &str) -> Option<&'static str> {
    ACTIONS.iter().find(|(key, _)| *key == action).map(|(_, label)| *label)
}

/// 转成前端使用的 { key: 文本 } 映射
pub fn actions_map() -> serde_json::Map<String, serde_json::Value> {
    ACTIONS
        .iter()
        .map(|(key, label)| (key.to_string(), serde_json::Value::String(label.to_string())))
        .collect()
}

pub fn details_map() -> serde_json::Map<String, serde_json::Value> {
    ACTION_DETAILS
        .iter()
        .map(|(key, detail)| (key.to_string(), serde_json::Value::String(detail.to_string())))
        .collect()
}

/// 观众能用的动作表：旧版 16 个全开，礼物下拉与规则表都用它。
pub fn audience_map() -> serde_json::Map<String, serde_json::Value> {
    ACTIONS
        .iter()
        .filter(|(key, _)| audience_allowed(key))
        .map(|(key, label)| (key.to_string(), serde_json::Value::String(label.to_string())))
        .collect()
}

/// 失败提示里的“想做什么”
pub fn intent(action: &str) -> String {
    match action {
        "placeArmy" => "增兵",
        "lowerCorruption" => "降低腐化",
        "ceasefire" => "请求停战",
        "declareWar" => "发动战争",
        "alliance" => "缔结盟约",
        "vassalize" => "收附庸",
        "expand" => "扩张领土",
        "annex" => "吞并目标势力",
        "tradeAgreement" => "签订贸易协定",
        "cancelTrade" => "废除贸易协定",
        "releaseVassal" => "解除附庸",
        "exitAlliance" => "退出同盟",
        "dissolveAlliance" => "解散同盟",
        "independence" => "宣布独立",
        "inciteRebellion" => "煽动邻国叛乱",
        "civilWar" => "让邻国爆发内战",
        other => other,
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_match_old_version() {
        // 旧版 16 个，一字不多一字不少
        assert_eq!(ACTIONS.len(), 16);
        for k in [
            "placeArmy", "lowerCorruption", "ceasefire", "declareWar", "alliance", "vassalize", "expand",
            "annex", "tradeAgreement", "cancelTrade", "releaseVassal", "exitAlliance", "dissolveAlliance",
            "independence", "inciteRebellion", "civilWar",
        ] {
            assert!(is_valid(k), "{k} 应该在旧版动作表里");
        }
        // 新版试验过的五个已经撤掉
        for k in ["appointLeader", "nationGold", "goldRaid", "armyAssault", "armyRout"] {
            assert!(!is_valid(k), "{k} 已撤回，不该再出现");
        }
    }

    #[test]
    fn details_cover_every_action() {
        assert_eq!(details_map().len(), ACTIONS.len());
        assert_eq!(audience_map().len(), ACTIONS.len());
        assert!(host_only_list().is_empty());
    }
}
