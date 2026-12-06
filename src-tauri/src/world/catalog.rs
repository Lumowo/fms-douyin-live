//! 礼物动作目录：key → 简短标签 / 详细说明。
//! 供前端规则表下拉与「测试动作」按钮共用。

/// 21 个可用动作：(key, 简短标签)
pub const ACTIONS: [(&str, &str); 21] = [
    ("placeArmy", "增兵：本国首都放置 1 支随机军队"),
    ("lowerCorruption", "反腐：本国腐化降低一档"),
    ("ceasefire", "停战：与一个交战方停战"),
    ("declareWar", "宣战：向随机他国开战"),
    ("alliance", "结盟：与随机他国结盟"),
    ("vassalize", "收附庸：将最弱国家收为附庸"),
    ("expand", "扩张：本国扩张 1 个省份"),
    ("annex", "吞并：吞并最弱国家（仅主播）"),
    ("tradeAgreement", "签贸易：与随机他国签订贸易协定"),
    ("cancelTrade", "废贸易：废除一项贸易协定"),
    ("releaseVassal", "解除附庸：释放自己的一个附庸"),
    ("exitAlliance", "退出同盟：本国退出当前同盟"),
    ("dissolveAlliance", "解散同盟：本国解散当前同盟"),
    ("independence", "独立：脱离宗主国（仅主播）"),
    ("inciteRebellion", "煽动叛乱：让周边最强国家 1 省叛乱"),
    ("civilWar", "内战：让周边最强国家爆发内战（仅主播）"),
    ("appointLeader", "换首领：任命一位能力更强的继承人当家"),
    ("nationGold", "注资：往本国国库打一笔金币"),
    ("goldRaid", "掠夺：从最富的对手国库抢一笔钱"),
    ("armyAssault", "挥师：调本国一支军团进攻敌国省份"),
    ("armyRout", "斩军：重创一支敌国军团，砍掉半数兵力"),
];

/// 观众席只留 6 个动作：礼物与弹幕链路一律按这个白名单放行。
///
/// 取舍标准是「观众点下去 30 秒内，地图上看得见、有人吃亏、结果不可预测」：
/// 增兵会加一面军旗、挥师会让军旗动起来、斩军直接掉兵、宣战会出交战标记、
/// 掠夺会让对方国库数字变少、反腐改的是国运档位（配合战报文字播报）。
///
/// 其余 15 个（外交慢变量、改地图结构、换首领、注资、放附庸等）只留在
/// 主播面板手动调，观众看不到下拉项，礼物链路会直接拦。
pub const AUDIENCE: [&str; 6] = [
    "placeArmy",
    "lowerCorruption",
    "declareWar",
    "goldRaid",
    "armyAssault",
    "armyRout",
];

/// 只给主播手动用、不对观众开放的动作。
pub fn host_only(action: &str) -> bool {
    !audience_allowed(action)
}

/// 观众能不能触发这个动作（白名单，不在名单里的一律拦）。
pub fn audience_allowed(action: &str) -> bool {
    AUDIENCE.contains(&action)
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
pub const ACTION_DETAILS: [(&str, &str); 21] = [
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
    ("appointLeader", "读该势力的首领候选人，按魅力+军事+外交+行政的总分排序，取最高的一位任命为新首领；现任首领本人不计入候选。"),
    ("nationGold", "直接给该势力国库加一笔金币（默认 800），国库数字会立刻变化，不经过月结算。"),
    ("goldRaid", "从对手国库划走一笔金币（默认 800）转入该势力：优先挑正在交战的对手，没有交战则挑版图最大的；对方余额不足时按实际余额转移。"),
    ("armyAssault", "挑本国一支现役军团，下令进攻当前交战对手里最弱的一国：优先该敌国与本国接壤的省份，不接壤时直接打它的首府。没有交战对手或本国无兵时不生效。"),
    ("armyRout", "从当前交战对手的军团里挑兵力最多的一支，砍掉约 35% 兵力（按十人单位换算，至少 1 个单位）。没有交战或对手无兵时不生效。"),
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

/// 只给观众看的动作表：礼物下拉用它，只列白名单里的 6 个。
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
        "appointLeader" => "换掉当家人",
        "nationGold" => "给国库注资",
        "goldRaid" => "掠夺对手国库",
        "armyAssault" => "挥师进攻",
        "armyRout" => "重创敌军",
        other => other,
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audience_is_exactly_six() {
        assert_eq!(AUDIENCE.len(), 6);
        for k in ["placeArmy", "lowerCorruption", "declareWar", "goldRaid", "armyAssault", "armyRout"] {
            assert!(audience_allowed(k), "{k} 应该在观众白名单里");
            assert!(is_valid(k), "{k} 不在 ACTIONS 里");
        }
        for k in ["appointLeader", "nationGold", "annex", "civilWar", "ceasefire", "expand"] {
            assert!(!audience_allowed(k), "{k} 不该对观众开放");
        }
    }

    #[test]
    fn audience_and_host_only_cover_all_actions() {
        assert_eq!(host_only_list().len() + AUDIENCE.len(), ACTIONS.len());
        assert_eq!(audience_map().len(), AUDIENCE.len());
    }
}
