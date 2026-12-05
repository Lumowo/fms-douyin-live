//! 开战公投：主播开一场投票，观众弹幕「投 北狄」/「投 2」计票，
//! 到点由当前霸主对票数最高的势力宣战。
//!
//! 设计取舍：
//! - 一人一票，先投为准，不让人刷票翻盘。
//! - 选项在开票时定死（国家 id + 名字快照），中途亡国也不换表，避免观众看到的和最后打的对不上。
//! - 结算不在这里执行，这里只算出「谁赢、多少票」，宣战由 cmd 层调 service 完成——
//!   这样才能走配额、发事件、联动镜头，也让失败原因能回传。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Value};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 一个选项：开票那一刻的势力快照。
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub nation_id: u64,
    pub name: String,
}

pub struct Session {
    pub id: u64,
    pub question: String,
    pub opened_at: i64,
    pub ends_at: i64,
    pub attacker_id: u64,
    pub attacker_name: String,
    pub choices: Vec<Choice>,
    ballots: HashMap<String, usize>,
    /// 结算结果（关闭后留着，叠加层要显示「上一场结果」）
    pub settled: Option<Value>,
    pub closed_at: Option<i64>,
}

pub enum Cast {
    Accepted { index: usize, name: String, votes: usize },
    Duplicate { index: usize, name: String },
    Unknown,
    Closed,
}

#[derive(Default)]
pub struct Vote {
    inner: Mutex<Option<Session>>,
    seq: AtomicU64,
}

impl Vote {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active(&self) -> bool {
        self.inner.lock().map(|g| g.as_ref().map(|s| s.settled.is_none()).unwrap_or(false)).unwrap_or(false)
    }

    /// 开票。`seconds` 太短会被夹到 15 秒，太长夹到 600 秒。
    pub fn open(
        &self,
        question: String,
        attacker_id: u64,
        attacker_name: String,
        choices: Vec<Choice>,
        seconds: i64,
    ) -> Result<Value, String> {
        if choices.len() < 2 {
            return Err("可选势力少于 2 个，开不了票".to_string());
        }
        let seconds = seconds.clamp(15, 600);
        let id = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let opened_at = now_ms();
        let session = Session {
            id,
            question,
            opened_at,
            ends_at: opened_at + seconds * 1000,
            attacker_id,
            attacker_name,
            choices,
            ballots: HashMap::new(),
            settled: None,
            closed_at: None,
        };
        let snapshot = session_snapshot(&session);
        let mut guard = self.inner.lock().map_err(|_| "投票状态锁失败".to_string())?;
        *guard = Some(session);
        Ok(snapshot)
    }

    /// 计票。`arg` 可以是序号（1 起）或势力名（全等优先，其次前缀）。
    pub fn cast(&self, viewer: &str, arg: &str) -> Cast {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return Cast::Unknown,
        };
        let Some(session) = guard.as_mut() else { return Cast::Closed };
        if session.settled.is_some() {
            return Cast::Closed;
        }
        if now_ms() > session.ends_at {
            return Cast::Closed;
        }
        let Some(index) = match_choice(&session.choices, arg) else { return Cast::Unknown };
        let name = session.choices[index].name.clone();

        if let Some(existing) = session.ballots.get(viewer) {
            let first = *existing;
            return Cast::Duplicate { index: first, name: session.choices[first].name.clone() };
        }
        session.ballots.insert(viewer.to_string(), index);
        let votes = session.ballots.values().filter(|i| **i == index).count();
        Cast::Accepted { index, name, votes }
    }

    /// 结算：算出票数最高的选项。没人投票返回 Ok(None)。
    pub fn close(&self) -> Result<Option<Value>, String> {
        let mut guard = self.inner.lock().map_err(|_| "投票状态锁失败".to_string())?;
        let Some(session) = guard.as_mut() else { return Ok(None) };
        if session.settled.is_some() {
            return Ok(session.settled.clone());
        }

        let mut tally = vec![0usize; session.choices.len()];
        for index in session.ballots.values() {
            if let Some(slot) = tally.get_mut(*index) {
                *slot += 1;
            }
        }
        let total: usize = tally.iter().sum();
        session.closed_at = Some(now_ms());

        let winner = tally
            .iter()
            .enumerate()
            .filter(|(_, v)| **v > 0)
            .max_by_key(|(i, v)| (**v, std::cmp::Reverse(*i)))
            .map(|(i, _)| i);

        let result = match winner {
            Some(index) => {
                let choice = session.choices[index].clone();
                let plan = json!({
                    "voteId": session.id,
                    "question": session.question,
                    "attackerId": session.attacker_id,
                    "attackerName": session.attacker_name,
                    "winner": { "nationId": choice.nation_id, "name": choice.name, "votes": tally[index] },
                    "totalVotes": total,
                    "tally": session.choices.iter().enumerate()
                        .map(|(i, c)| json!({ "nationId": c.nation_id, "name": c.name, "votes": tally[i] }))
                        .collect::<Vec<_>>(),
                });
                session.settled = Some(plan.clone());
                Some(plan)
            }
            None => {
                let plan = json!({
                    "voteId": session.id,
                    "question": session.question,
                    "attackerId": session.attacker_id,
                    "attackerName": session.attacker_name,
                    "winner": Value::Null,
                    "totalVotes": 0,
                    "tally": [],
                });
                session.settled = Some(plan.clone());
                Some(plan)
            }
        };
        Ok(result)
    }

    /// 结算后补一笔「打成了没有」，让叠加层能显示结果。
    pub fn annotate(&self, applied: bool, note: &str) {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if let Some(session) = guard.as_mut() {
            if let Some(settled) = session.settled.as_mut() {
                if let Some(obj) = settled.as_object_mut() {
                    obj.insert("applied".into(), Value::Bool(applied));
                    obj.insert("note".into(), Value::String(note.to_string()));
                }
            }
        }
    }

    pub fn snapshot(&self) -> Value {
        let guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return json!({ "active": false }),
        };
        match guard.as_ref() {
            Some(session) => session_snapshot(session),
            None => json!({ "active": false }),
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = None;
        }
    }
}

fn session_snapshot(session: &Session) -> Value {
    let mut tally = vec![0usize; session.choices.len()];
    for index in session.ballots.values() {
        if let Some(slot) = tally.get_mut(*index) {
            *slot += 1;
        }
    }
    let total: usize = tally.iter().sum();
    let now = now_ms();
    json!({
        "active": session.settled.is_none(),
        "voteId": session.id,
        "question": session.question,
        "openedAt": session.opened_at,
        "endsAt": session.ends_at,
        "remainingMs": (session.ends_at - now).max(0),
        "attackerId": session.attacker_id,
        "attackerName": session.attacker_name,
        "totalVotes": total,
        "choices": session.choices.iter().enumerate()
            .map(|(i, c)| json!({ "nationId": c.nation_id, "name": c.name, "votes": tally[i] }))
            .collect::<Vec<_>>(),
        "settled": session.settled,
    })
}

/// 把「投 北狄」「投 2」里的后半截对到选项上。
fn match_choice(choices: &[Choice], arg: &str) -> Option<usize> {
    let arg = arg.trim();
    if arg.is_empty() {
        return None;
    }
    if let Ok(n) = arg.parse::<usize>() {
        if n >= 1 && n <= choices.len() {
            return Some(n - 1);
        }
        return None;
    }
    if let Some(i) = choices.iter().position(|c| c.name == arg) {
        return Some(i);
    }
    let lower = arg.to_lowercase();
    choices
        .iter()
        .position(|c| c.name.to_lowercase().starts_with(&lower) || c.name.contains(arg))
}

/// 从弹幕里剥出投票目标：「投 北狄」「投票北狄」「打北狄」都行。
pub fn parse_vote(text: &str) -> Option<String> {
    let text = text.trim();
    for prefix in ["投票", "投给", "投", "打", "砍", "灭"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            let rest = rest.trim().trim_start_matches([':', '：', ' ', '　']).trim();
            if !rest.is_empty() && rest.len() <= 24 {
                return Some(rest.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Vec<Choice> {
        vec![
            Choice { nation_id: 1, name: "大梁".into() },
            Choice { nation_id: 2, name: "北狄".into() },
            Choice { nation_id: 3, name: "西凉".into() },
        ]
    }

    #[test]
    fn parse_vote_strips_prefix() {
        assert_eq!(parse_vote("投 北狄").as_deref(), Some("北狄"));
        assert_eq!(parse_vote("投票北狄").as_deref(), Some("北狄"));
        assert_eq!(parse_vote("打：西凉").as_deref(), Some("西凉"));
        assert_eq!(parse_vote("大家好"), None);
        assert_eq!(parse_vote("投"), None);
    }

    #[test]
    fn cast_and_settle() {
        let vote = Vote::new();
        vote.open("打谁".into(), 1, "大梁".into(), choices(), 60).unwrap();
        assert!(vote.active());
        match vote.cast("u1", "北狄") {
            Cast::Accepted { index, .. } => assert_eq!(index, 1),
            _ => panic!("should accept"),
        }
        match vote.cast("u1", "西凉") {
            Cast::Duplicate { index, .. } => assert_eq!(index, 1),
            _ => panic!("should be duplicate"),
        }
        assert!(matches!(vote.cast("u2", "3"), Cast::Accepted { index: 2, .. }));
        assert!(matches!(vote.cast("u3", "9"), Cast::Unknown));

        let plan = vote.close().unwrap().unwrap();
        assert_eq!(plan["winner"]["name"], "北狄"); // 1 票 vs 1 票，序号靠前者赢
        assert_eq!(plan["totalVotes"], 2);
        assert!(!vote.active());
    }
}