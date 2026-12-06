//! 游戏动作：通过 CDP 在页面里调用 `host.editor` / `host.sim` 完成真实操作。
//! 结构上用一个统一 `execute` 分派 16 个动作，而不是每个动作各写一套。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use crate::link::cdp::CdpBridge;

const CACHE_TTL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Nation {
    pub id: u64,
    pub name: String,
    pub full_name: String,
    pub capital_province_id: Option<u64>,
    pub province_count: usize,
    pub active: bool,
    pub is_blank_state: bool,
    pub is_wasteland: bool,
}

/// 注资 / 掠夺的默认金额（没收配置时用这个数）
const DEFAULT_GOLD: f64 = 800.0;

/// 动作调用可选项
#[derive(Debug, Clone, Default)]
pub struct ExecOpts {
    pub count: f64,
    pub unit_key: String,
    /// 金额类动作（注资/掠夺）的数量，0 表示用默认值
    pub amount: f64,
}

// ═══════════════════════════════════════════════════════════════
// 页面脚本：读状态
// ═══════════════════════════════════════════════════════════════

// 势力列表优先走 `getDisplayState()`（实测可用），但它的每项不带质心/颜色值，
// 势力盘要镜头定位和国旗色，所以这里改读渲染帧（`nations` 是 Map，不是数组）。
const JS_LIST_NATIONS: &str = r#"(() => {
  try {
    const f = window.host.getRenderFrame && window.host.getRenderFrame();
    if (!f || !f.nations) return { ok: false, error: '渲染帧不可用' };
    const m = f.nations;
    const list = m instanceof Map ? [...m.values()] : Object.values(m);
    const nations = list.map((n) => ({
      id: n.id, name: n.name, fullName: n.fullName || n.name,
      capitalProvinceId: n.capitalProvinceId == null ? null : n.capitalProvinceId,
      provinceCount: (n.provinceIds || []).length,
      active: n.active, isBlankState: n.isBlankState, isWasteland: n.isWasteland,
    })).filter((n) => n.active !== false && !n.isWasteland && !n.isBlankState && n.provinceCount > 0);
    return { ok: true, value: nations };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

// 交战对手：`inspector` 查询需要参数且不保证有 `wars`，
// 改用渲染帧的 `isAtWar(a, b)` 现算，稳且不依赖版本。
const JS_WARS: &str = r#"(() => {
  try {
    const f = window.host.getRenderFrame && window.host.getRenderFrame();
    if (!f || typeof f.isAtWar !== 'function') return { ok: true, value: [] };
    const nationId = __NATION_ID__;
    const m = f.nations;
    const list = m instanceof Map ? [...m.values()] : Object.values(m || {});
    const wars = list
      .filter((n) => n && n.id !== nationId && n.active !== false && f.isAtWar(nationId, n.id))
      .map((n) => ({ warId: null, targetId: n.id, name: n.name, provinceCount: (n.provinceIds || []).length }));
    return { ok: true, value: wars };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

// ═══════════════════════════════════════════════════════════════
// 页面脚本：动作执行
// ═══════════════════════════════════════════════════════════════

/// notice 文案映射（各动作脚本共用一份，避免重复）
const NOTICE_FN: &str = r#"const noticeText = (n) => {
  if (!n) return '';
  if (typeof n === 'string') return n;
  const k = (n && (n.k || n.key)) || '';
  const map = {
    Action_AlreadyAtWar: '已经处于战争状态', Action_AlreadyAllied: '已经结盟',
    Action_TargetInvalid: '目标不符合条件', Action_TargetUnconquerable: '目标不可征服',
    Action_TargetAlreadyVassal: '目标已经是附庸', Action_SystemNotReady: '游戏尚未就绪',
    Action_PickLand: '需要选择陆地省份', Action_PickOtherState: '需要选择其他势力',
    Action_NotInAlliance: '当前没有加入同盟', Action_NotAtWar: '当前没有交战',
    Action_TargetNotOwnVassal: '目标不是自己的附庸', Action_NoProvinces: '该势力没有可操作的省份',
    Action_RebellionFailed: '煽动叛乱失败', Action_CivilWarOngoing: '内战已在进行',
    Action_LeaderCandidateInvalid: '首领候选人无效', Action_AlreadyLeader: '已经是首领',
    NotVassalState: '不是附庸国', CivilWarNoRulingFamily: '没有执政家族',
    CivilWarFamilyNoTerritory: '家族没有领地', CivilWarTwoFamilyConditionsNotMet: '两个家族条件不满足',
    CivilWarNotEnoughNonRulingFamilies: '非执政家族不足', CivilWarTooFewTotalFamilies: '家族数量过少',
    CivilWarNotEnoughFamilies: '可反抗家族不足', Trade_SystemOff: '贸易系统未开启',
    Trade_BlockAtWar: '交战状态无法签订贸易', Trade_BlockAlready: '已签订贸易协定',
    Trade_BlockVassalLink: '附庸关系无法签订贸易', Trade_BlockCooldown: '贸易协定冷却中',
    Trade_BlockUnreachable: '双方不连通，无法贸易', Trade_BlockAllianceOnly: '只有同盟关系',
    Trade_BlockVassalOnly: '只有附庸关系', Trade_BlockNoAgreement: '没有贸易协定',
    VassalNeedIndependence: '附庸需先独立', StateInvalidOrDead: '目标势力无效或已灭亡',
  };
  return map[k] || k || '操作被游戏拒绝';
};"#;

const JS_LOWER_CORRUPTION: &str = r#"(async () => {
  try {
    const host = window.host; const nationId = __NATION_ID__;
    const thresholds = [89, 69, 49, 29];
    const names = ['政治清明', '轻度腐败', '中度腐败', '严重腐败'];
    const read = async () => { const d = await host.sim.query('nationEditor', { nationId }); return d && d.fields ? d.fields : null; };
    const fields = await read();
    if (!fields) return { ok: false, error: '该势力无效或已灭亡' };
    const before = Number(fields.destiny);
    if (!Number.isFinite(before)) return { ok: false, error: '无法读取国运值' };
    const tier = before >= 89 ? 0 : before >= 69 ? 1 : before >= 49 ? 2 : 3;
    if (tier === 0) return { ok: true, value: { skipped: true, before, after: before, tierName: names[0], message: '已是最高档「政治清明」，无法再降低' } };
    const target = tier - 1;
    const res = await host.editor.editNationMetadata(nationId, { destiny: thresholds[target] }, { destiny: fields.destiny });
    if (res && res.ok === false) return { ok: false, error: res.error || '腐化修改失败' };
    const af = await read().catch(() => null);
    const raw = af ? Number(af.destiny) : NaN;
    const r1 = (v) => Math.round(v * 10) / 10;
    return { ok: true, value: { before: r1(before), after: r1(Number.isFinite(raw) ? raw : thresholds[target]), tierName: names[target] } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

const JS_PLACE_ARMY: &str = r#"(async () => {
  try {
    const host = window.host; const nationId = __NATION_ID__;
    const ds = host.getDisplayState();
    const nation = (ds.nations || []).find((n) => n.id === nationId);
    if (!nation) return { ok: false, error: '找不到该势力' };
    const provinceIds = nation.provinceIds || [];
    if (!provinceIds.length) return { ok: false, error: '该势力没有可放置军队的省份' };
    const provinceId = nation.capitalProvinceId != null && provinceIds.includes(nation.capitalProvinceId) ? nation.capitalProvinceId : provinceIds[0];
    const unitsRes = await host.sim.query('nationMilitaryUnits', { nationId });
    const keys = ((unitsRes && unitsRes.units) || []).map((u) => u.unitKey).filter(Boolean);
    const configured = __UNIT_KEY__;
    const unitKey = configured || (keys.length ? keys[Math.floor(Math.random() * keys.length)] : '');
    const p = await host.sim.query('provinceEditor', { provinceId });
    const intent = { type: 'nation_action', action: 'place-army', nationId, provinceId, count: __COUNT__ };
    if (unitKey) intent.unitKey = unitKey;
    if (p && Array.isArray(p.center)) { intent.x = p.center[0]; intent.y = p.center[1]; }
    const r = await host.editor.editObject(intent);
    return { ok: true, value: { provinceId, unitKey: unitKey || null, count: (r && r.count != null) ? r.count : __COUNT__, changed: !!(r && r.changed), notice: (r && r.notice) ? r.notice : null } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

const JS_CEASEFIRE: &str = r#"(async () => {
  try {
    const r = await window.host.editor.editObject({ type: 'nation_action', action: 'ceasefire', nationId: __NATION_ID__, targetId: __TARGET_ID__ });
    return { ok: true, value: { changed: !!(r && r.changed), notice: (r && r.notice) ? r.notice : null } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 对目标国动作：从其他国家池按策略挑选，最多试 3 个
const JS_TARGETED: &str = r#"(async () => {
  try {
    __NOTICE_FN__
    const host = window.host; const nationId = __NATION_ID__;
    const shuffle = (l) => { const a = [...l]; for (let i = a.length - 1; i > 0; i -= 1) { const j = Math.floor(Math.random() * (i + 1)); [a[i], a[j]] = [a[j], a[i]]; } return a; };
    const ds = host.getDisplayState();
    const others = (ds.nations || []).filter((n) => n.id !== nationId && n.active && !n.isWasteland && !n.isBlankState && (n.provinceIds || []).length);
    const insp = await host.sim.query('inspector', {});
    const atWar = new Set();
    for (const w of (insp.wars || [])) {
      if (w.isInternalWar) continue;
      if ((w.attackerIds || []).includes(nationId)) for (const id of (w.defenderIds || [])) atWar.add(id);
      if ((w.defenderIds || []).includes(nationId)) for (const id of (w.attackerIds || [])) atWar.add(id);
    }
    let pool = others.filter((n) => __FILTER__);
    if (!pool.length) return { ok: false, error: '__EMPTY__' };
    pool = __ORDER__;
    let notice = '';
    for (const target of pool.slice(0, 3)) {
      const r = await host.editor.editObject({ type: 'nation_action', action: '__ACTION__', nationId, targetId: target.id });
      if (r && r.changed) return { ok: true, value: { targetId: target.id, targetName: target.name, provinceCount: (target.provinceIds || []).length } };
      notice = noticeText(r && r.notice) || notice;
    }
    return { ok: false, error: notice || '__REJECT__' };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 指定目标宣战：投票结算用——目标是票数定的，不能像 targeted 那样随机挑。
const JS_WAR_ON: &str = r#"(async () => {
  try {
    __NOTICE_FN__
    const host = window.host; const nationId = __NATION_ID__; const targetId = __TARGET_ID__;
    const r = await host.editor.editObject({ type: 'nation_action', action: 'declare-war', nationId, targetId });
    if (r && r.changed) {
      const ds = host.getDisplayState();
      const t = (ds.nations || []).find((n) => n.id === targetId);
      return { ok: true, value: { targetId, targetName: (t && t.name) || '' } };
    }
    return { ok: false, error: noticeText(r && r.notice) || '游戏没有接受这次宣战' };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 目标来自渲染帧（附庸/贸易关系）
const JS_FRAME_TARGETED: &str = r#"(async () => {
  try {
    __NOTICE_FN__
    const host = window.host; const nationId = __NATION_ID__;
    const frame = host.getRenderFrame ? host.getRenderFrame() : null;
    if (!frame || typeof frame.nationById !== 'function') return { ok: false, error: '无法读取附庸或贸易关系' };
    const self = frame.nationById(nationId);
    if (!self) return { ok: false, error: '找不到该势力' };
    const shuffle = (l) => { const a = [...l]; for (let i = a.length - 1; i > 0; i -= 1) { const j = Math.floor(Math.random() * (i + 1)); [a[i], a[j]] = [a[j], a[i]]; } return a; };
    const agreements = (frame.trade && frame.trade.agreements) || [];
    const ids = __POOL__;
    const pool = [...new Set(ids)].filter((id) => id !== nationId && frame.nationById(id));
    if (!pool.length) return { ok: false, error: '__EMPTY__' };
    let notice = '';
    for (const targetId of shuffle(pool).slice(0, 3)) {
      const target = frame.nationById(targetId);
      const r = await host.editor.editObject({ type: 'nation_action', action: '__ACTION__', nationId, targetId });
      if (r && r.changed) return { ok: true, value: { targetId, targetName: (target && target.name) || '' } };
      notice = noticeText(r && r.notice) || notice;
    }
    return { ok: false, error: notice || '__REJECT__' };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

const JS_SELF: &str = r#"(async () => {
  try {
    __NOTICE_FN__
    const host = window.host;
    const r = await host.editor.editObject({ type: 'nation_action', action: '__ACTION__', nationId: __NATION_ID__ });
    if (!r || r.changed !== true) return { ok: false, error: noticeText(r && r.notice) || '__REJECT__' };
    return { ok: true, value: { changed: true, provinceId: r.provinceId != null ? r.provinceId : null, rebelNationId: r.rebelNationId != null ? r.rebelNationId : null } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 作用于邻国最强势力
const JS_NEIGHBOR_SELF: &str = r#"(async () => {
  try {
    __NOTICE_FN__
    const host = window.host; const nationId = __NATION_ID__;
    const ds = host.getDisplayState();
    const byId = new Map((ds.nations || []).map((n) => [n.id, n]));
    const self = byId.get(nationId);
    if (!self) return { ok: false, error: '找不到该势力' };
    const provinces = (host.map && host.map.provinces) || [];
    const neighborIds = new Set();
    for (const pid of self.provinceIds || []) {
      const province = provinces[pid];
      for (const nb of (province && province.neighbors) || []) {
        const other = provinces[nb];
        if (!other || other.type === 'sea') continue;
        if (other.owner == null || other.owner === nationId) continue;
        neighborIds.add(other.owner);
      }
    }
    const candidates = [...neighborIds].filter((id) => { const n = byId.get(id); return !!n && n.active && !n.isWasteland && !n.isBlankState && (n.provinceIds || []).length > 0; });
    if (!candidates.length) return { ok: false, error: '__EMPTY__' };
    const strengths = new Map();
    try { const insp = await host.sim.query('inspector', {}); for (const row of insp.nations || []) strengths.set(row.id, Number(row.strength) || 0); } catch (e) {}
    const score = (id) => strengths.has(id) ? strengths.get(id) : (((byId.get(id) && byId.get(id).provinceIds) || []).length * 1000);
    candidates.sort((a, b) => score(b) - score(a) || a - b);
    const targetId = candidates[0]; const target = byId.get(targetId);
    const r = await host.editor.editObject({ type: 'nation_action', action: '__ACTION__', nationId: targetId });
    if (!r || r.changed !== true) return { ok: false, error: noticeText(r && r.notice) || '__REJECT__' };
    return { ok: true, value: { targetId, targetName: (target && target.name) || '', provinceId: r.provinceId != null ? r.provinceId : null, rebelNationId: r.rebelNationId != null ? r.rebelNationId : null } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

const JS_EXPAND: &str = r#"(async () => {
  try {
    __NOTICE_FN__
    const host = window.host; const nationId = __NATION_ID__;
    const shuffle = (l) => { const a = [...l]; for (let i = a.length - 1; i > 0; i -= 1) { const j = Math.floor(Math.random() * (i + 1)); [a[i], a[j]] = [a[j], a[i]]; } return a; };
    const ds = host.getDisplayState();
    const nation = (ds.nations || []).find((n) => n.id === nationId);
    if (!nation) return { ok: false, error: '找不到该势力' };
    const own = new Set(nation.provinceIds || []);
    const provinces = ds.provinces || [];
    const byId = new Map(provinces.map((p) => [p.id, p]));
    const isLand = (p) => !!p && p.type !== 'sea' && p.isValid !== false;
    let pool = provinces.filter((p) => isLand(p) && p.owner == null && !own.has(p.id));
    if (!pool.length) {
      const mapProvinces = host.map && host.map.provinces ? host.map.provinces : null;
      if (!mapProvinces) return { ok: false, error: '无法读取地图省份' };
      const neighborIds = new Set();
      for (const pid of own) { const mp = mapProvinces[pid]; if (!mp || !mp.neighbors) continue; for (const n of mp.neighbors) neighborIds.add(n); }
      pool = [...neighborIds].map((id) => byId.get(id)).filter((p) => isLand(p) && p.owner != null && p.owner !== nationId);
    }
    if (!pool.length) return { ok: false, error: '周围没有可扩张的省份' };
    let notice = '';
    for (const p of shuffle(pool).slice(0, 3)) {
      const r = await host.editor.editObject({ type: 'nation_action', action: 'expand', nationId, provinceId: p.id });
      if (r && r.changed) return { ok: true, value: { provinceId: p.id } };
      notice = noticeText(r && r.notice) || notice;
    }
    return { ok: false, error: notice || '游戏没有接受这次扩张' };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

// ═══════════════════════════════════════════════════════════════
// 服务
// ═══════════════════════════════════════════════════════════════

/// 换首领：读候选人，按四维总分挑最高的一个任命。
/// `appoint-leader` 要求传 `characterId`，游戏只接受候选列表里的人，所以必须先查。
const JS_APPOINT_LEADER: &str = r#"(async () => {
  try {
    __NOTICE_FN__
    const host = window.host; const nationId = __NATION_ID__;
    const q = await host.sim.query('leaderCandidates', { nationId });
    if (!q || !q.families) return { ok: false, error: '找不到该势力' };
    const all = [];
    for (const fam of q.families) for (const c of (fam.candidates || [])) all.push(c);
    const pool = all.filter((c) => !c.isLeader && Number.isInteger(c.id));
    if (!pool.length) return { ok: false, error: '没有可以接任的人选（只剩现任首领）' };
    const score = (c) => (c.charisma || 0) + (c.military || 0) + (c.diplomacy || 0) + (c.administration || 0);
    pool.sort((a, b) => score(b) - score(a));
    let notice = '';
    for (const c of pool.slice(0, 3)) {
      const r = await host.editor.editObject({ type: 'nation_action', action: 'appoint-leader', nationId, characterId: c.id });
      if (r && r.changed) return { ok: true, value: { leaderId: c.id, leaderName: c.name, age: c.age, score: score(c) } };
      notice = noticeText(r && r.notice) || notice;
    }
    return { ok: false, error: notice || '游戏没有接受这次任命' };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 注资：直接走 `nation_gold_delta`，不等月结算。
///
/// 注意通道：金库类 intent **不在** `editor.editObject` 的白名单里（会报
/// 「当前宿主没有对象编辑命令通路」），必须走 `sim.dispatch`。
/// dispatch 对这类 intent 返回 `[null]`，所以效果要用 `inspector.gold` 前后对比确认。
const JS_NATION_GOLD: &str = r#"(async () => {
  try {
    const host = window.host; const nationId = __NATION_ID__; const amount = __AMOUNT__;
    const goldOf = async () => {
      try {
        const insp = await host.sim.query('inspector', {});
        const row = ((insp && insp.nations) || []).find((n) => n.id === nationId);
        return row ? Number(row.gold) : null;
      } catch (e) { return null; }
    };
    const before = await goldOf();
    await host.sim.dispatch([{ type: 'nation_gold_delta', nationId, amount }]);
    const after = await goldOf();
    return { ok: true, value: { amount, before, after, gained: before != null && after != null ? after - before : null } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 掠夺：从对手国库转账过来。优先打正在交战的，没有交战就挑版图最大的。
const JS_GOLD_RAID: &str = r#"(async () => {
  try {
    const host = window.host; const nationId = __NATION_ID__; const amount = __AMOUNT__;
    const frame = host.getRenderFrame ? host.getRenderFrame() : null;
    if (!frame || !frame.nations) return { ok: false, error: '渲染帧不可用' };
    const list = frame.nations instanceof Map ? [...frame.nations.values()] : Object.values(frame.nations);
    const others = list.filter((n) => n && n.id !== nationId && n.active !== false && !n.isBlankState && !n.isWasteland && (n.provinceIds || []).length > 0);
    if (!others.length) return { ok: false, error: '没有可以掠夺的对手' };
    const atWar = typeof frame.isAtWar === 'function' ? others.filter((n) => frame.isAtWar(nationId, n.id)) : [];
    const pool = atWar.length ? atWar : others.slice().sort((a, b) => (b.provinceIds || []).length - (a.provinceIds || []).length);
    const target = pool[0];
    const goldOf = async () => {
      try {
        const insp = await host.sim.query('inspector', {});
        const rows = (insp && insp.nations) || [];
        const mine = rows.find((n) => n.id === nationId);
        const theirs = rows.find((n) => n.id === target.id);
        return { mine: mine ? Number(mine.gold) : null, theirs: theirs ? Number(theirs.gold) : null };
      } catch (e) { return { mine: null, theirs: null }; }
    };
    const before = await goldOf();
    await host.sim.dispatch([{ type: 'nation_gold_transfer', fromNationId: target.id, toNationId: nationId, amount, reason: 'live-gold-raid' }]);
    const after = await goldOf();
    const gained = before.mine != null && after.mine != null ? after.mine - before.mine : null;
    return { ok: true, value: { fromId: target.id, fromName: target.name || '', amount, atWar: atWar.length > 0, gained, theirBefore: before.theirs, theirAfter: after.theirs } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 挥师进攻：挑本国一支军团，`ARMY_ATTACK_ORDER` 打向交战对手里最弱的一国。
///
/// 军队类 intent 和金币一样**不走** `editor.editObject`（那条通路只认编辑器作用域的
/// 17 个 nation_action），必须走 `sim.dispatch`；dispatch 对军队 intent 返回的也是
/// 无意义的结果数组，所以实际效果要回读 `sim.query('army', {id})` 的 order 字段确认。
const JS_ARMY_ASSAULT: &str = r#"(async () => {
  try {
    const host = window.host; const nationId = __NATION_ID__;
    const frame = host.getRenderFrame ? host.getRenderFrame() : null;
    if (!frame || !frame.armies) return { ok: false, error: '渲染帧不可用' };
    const nations = frame.nations instanceof Map ? [...frame.nations.values()] : Object.values(frame.nations);
    const mine = (frame.armies || []).filter((a) => a && a.nationId === nationId && a.state !== 'dead');
    if (!mine.length) return { ok: false, error: '本国现在没有可调动的军团' };
    const others = nations.filter((n) => n && n.id !== nationId && n.active !== false && !n.isBlankState && !n.isWasteland && (n.provinceIds || []).length > 0);
    const atWar = typeof frame.isAtWar === 'function' ? others.filter((n) => frame.isAtWar(nationId, n.id)) : [];
    if (!atWar.length) return { ok: false, error: '本国当前没有交战对手，无从挥师' };
    const mp = (host.map && host.map.provinces) || null;
    const self = nations.find((n) => n.id === nationId);
    const own = new Set(((self && self.provinceIds) || []).slice());
    for (const a of mine) if (a.provinceId != null) own.add(a.provinceId);
    const adjacent = (n) => {
      if (!mp) return null;
      for (const pid of (n.provinceIds || [])) {
        const p = mp[pid];
        if (!p || !p.neighbors) continue;
        const ns = p.neighbors instanceof Set ? p.neighbors : new Set(p.neighbors);
        for (const nb of ns) if (own.has(nb)) return pid;
      }
      return null;
    };
    const target = atWar.slice().sort((a, b) => (a.provinceIds || []).length - (b.provinceIds || []).length)[0];
    let targetPid = adjacent(target);
    if (targetPid == null) targetPid = target.capitalProvinceId != null ? target.capitalProvinceId : (target.provinceIds || [])[0];
    if (targetPid == null) return { ok: false, error: '找不到可以进攻的敌国省份' };
    const ready = mine.filter((a) => a.state !== 'reorganizing');
    const pick = ready.filter((a) => own.has(a.provinceId))[0] || ready[0] || mine[0];
    let before = null;
    try { const q = await host.sim.query('army', { id: pick.id }); before = q ? { order: q.order, provinceId: q.provinceId, troops: q.troops } : null; } catch (e) {}
    await host.sim.dispatch([{ type: 'army_attack_order', armyId: pick.id, targetPid }]);
    let after = null;
    try { const q2 = await host.sim.query('army', { id: pick.id }); after = q2 ? { order: q2.order, attackProvinceId: q2.attackProvinceId, targetProvinceId: q2.destinationProvinceId, troops: q2.troops } : null; } catch (e) {}
    const pname = mp && mp[targetPid] ? mp[targetPid].name : '';
    const accepted = !!after && (after.order !== (before && before.order) || after.attackProvinceId === targetPid || after.targetProvinceId === targetPid);
    return { ok: true, value: { armyId: pick.id, targetId: target.id, targetName: target.name || '', targetPid, targetProvince: pname, before, after, accepted } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

/// 斩军：把交战对手兵力最多的一支军团砍掉 `__PCT__` 比例（默认 0.35）。
///
/// `damage_army` 的 `amount` **不是人头数，是十人单位**：实测 1000 兵的军团
/// amount=5 → 掉 50 人、10 → 100、25 → 250、50 → 500，即 `人头 = amount × 10`。
/// 所以先用 `sim.query('army')` 读 troops，再按 `troops / 10 × 比例` 换算；
/// 换算错的后果很直接：按人头写 1500 打 3000 兵的军团会直接把它打没。
const JS_ARMY_ROUT: &str = r#"(async () => {
  try {
    const host = window.host; const nationId = __NATION_ID__; const pct = __PCT__;
    const frame = host.getRenderFrame ? host.getRenderFrame() : null;
    if (!frame || !frame.armies) return { ok: false, error: '渲染帧不可用' };
    const nations = frame.nations instanceof Map ? [...frame.nations.values()] : Object.values(frame.nations);
    const others = nations.filter((n) => n && n.id !== nationId && n.active !== false && !n.isBlankState && !n.isWasteland && (n.provinceIds || []).length > 0);
    const atWar = typeof frame.isAtWar === 'function' ? others.filter((n) => frame.isAtWar(nationId, n.id)) : [];
    if (!atWar.length) return { ok: false, error: '本国当前没有交战对手，斩不到敌军' };
    const warIds = new Set(atWar.map((n) => n.id));
    const pool = (frame.armies || []).filter((a) => a && warIds.has(a.nationId) && a.state !== 'dead');
    if (!pool.length) return { ok: false, error: '交战对手现在没有在编军团' };
    let best = null;
    for (const a of pool.slice(0, 40)) {
      try {
        const q = await host.sim.query('army', { id: a.id });
        if (!q || q.state === 'dead') continue;
        const troops = Number(q.troops) || 0;
        if (troops > 0 && (!best || troops > best.troops)) best = { id: a.id, troops, nationId: a.nationId, name: q.nationName || '', provinceName: q.provinceName || '', army: q };
      } catch (e) {}
    }
    if (!best) return { ok: false, error: '没有读到可打击的敌军' };
    const amount = Math.max(1, Math.floor(best.troops / 10 * pct));
    await host.sim.dispatch([{ type: 'damage_army', armyId: best.id, amount, statAmount: amount }]);
    let afterTroops = null;
    try { const q2 = await host.sim.query('army', { id: best.id }); afterTroops = q2 ? Number(q2.troops) : null; } catch (e) {}
    return { ok: true, value: { armyId: best.id, targetId: best.nationId, targetName: best.name, provinceName: best.provinceName, amount, before: best.troops, after: afterTroops, lost: afterTroops != null ? best.troops - afterTroops : null } };
  } catch (e) { return { ok: false, error: String((e && e.message) || e) }; }
})()"#;

fn ok(extra: Value) -> Value {
    let mut map = Map::new();
    map.insert("ok".into(), Value::Bool(true));
    if let Value::Object(inner) = extra {
        map.extend(inner);
    }
    Value::Object(map)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn num(v: f64) -> String {
    let r = round1(v);
    if r.fract() == 0.0 && r.abs() < 9e15 { format!("{}", r as i64) } else { format!("{r}") }
}

fn notice_text(notice: &Value) -> String {
    if notice.is_null() {
        return String::new();
    }
    if let Some(s) = notice.as_str() {
        return s.to_string();
    }
    let key = notice.get("k").or_else(|| notice.get("key")).and_then(|v| v.as_str()).unwrap_or("");
    let mapped = match key {
        "Action_NotAtWar" => "当前没有交战",
        "Trade_BlockNoAgreement" => "没有贸易协定",
        "Action_TargetNotOwnVassal" => "目标不是自己的附庸",
        _ => key,
    };
    if mapped.is_empty() { "操作被游戏拒绝".to_string() } else { mapped.to_string() }
}

pub struct GameService {
    pub bridge: CdpBridge,
    cache: Mutex<(Option<Instant>, Vec<Nation>)>,
    ceasefire_turn: Mutex<HashMap<u64, usize>>,
}

impl GameService {
    pub fn new(port: u16) -> Self {
        Self {
            bridge: CdpBridge::new(port),
            cache: Mutex::new((None, Vec::new())),
            ceasefire_turn: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) async fn run(&self, expression: String) -> Result<Value, String> {
        self.run_timeout(expression, Duration::from_secs(8)).await
    }

    pub(crate) async fn run_timeout(
        &self,
        expression: String,
        timeout: Duration,
    ) -> Result<Value, String> {
        let raw = self.bridge.eval_timeout(&expression, timeout).await?;
        if raw.get("ok") != Some(&Value::Bool(true)) {
            return Err(raw
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("页面脚本异常")
                .to_string());
        }
        Ok(raw.get("value").cloned().unwrap_or(Value::Null))
    }

    pub async fn list_nations(&self, force: bool) -> Result<Vec<Nation>, String> {
        if !force {
            let cache = self.cache.lock().await;
            if let Some(at) = cache.0 {
                if at.elapsed() < CACHE_TTL {
                    return Ok(cache.1.clone());
                }
            }
        }
        let value = self.run(JS_LIST_NATIONS.to_string()).await?;
        let nations: Vec<Nation> = serde_json::from_value(value).map_err(|e| format!("解析势力列表失败：{e}"))?;
        *self.cache.lock().await = (Some(Instant::now()), nations.clone());
        Ok(nations)
    }

    pub async fn nation_label(&self, id: u64) -> String {
        let cache = self.cache.lock().await;
        cache.1.iter().find(|n| n.id == id).map(|n| n.name.clone()).unwrap_or_else(|| format!("#{id}"))
    }

    pub async fn is_nation_alive(&self, id: u64, force: bool) -> Option<bool> {
        Some(self.list_nations(force).await.ok()?.iter().any(|n| n.id == id))
    }

    /// 该势力的宗主国 id；不是附庸返回 `None`。
    ///
    /// 游戏对附庸卡得很死：`VassalNeedIndependence` 会挡掉宣战/结盟/收附庸/吞并/停战/内战/
    /// 退出同盟，只留贸易、废贸易、放附庸。所以触发前先问一句，别让礼物白打水漂。
    pub async fn overlord_of(&self, id: u64) -> Option<u64> {
        let script = format!(
            r#"(() => {{
  try {{
    const f = window.host.getRenderFrame && window.host.getRenderFrame();
    if (!f || !f.nations) return {{ ok: true, value: null }};
    const n = f.nations instanceof Map ? f.nations.get({id}) : f.nations[{id}];
    return {{ ok: true, value: n && n.overlordId != null ? n.overlordId : null }};
  }} catch (e) {{ return {{ ok: false, error: String((e && e.message) || e) }}; }}
}})()"#
        );
        match self.run_timeout(script, Duration::from_secs(4)).await {
            Ok(v) => v.as_u64(),
            Err(_) => None,
        }
    }

    pub async fn wars_for(&self, id: u64) -> Vec<Value> {
        match self.run(JS_WARS.replace("__NATION_ID__", &id.to_string())).await {
            Ok(Value::Array(wars)) => wars,
            _ => Vec::new(),
        }
    }

    /// 统一动作入口。`action` 为目录 key（如 `placeArmy`）。
    pub async fn execute(&self, action: &str, nation_id: u64, opts: &ExecOpts) -> Value {
        let nid = nation_id.to_string();
        match action {
            "lowerCorruption" => self.wrap(
                JS_LOWER_CORRUPTION.replace("__NATION_ID__", &nid),
                "腐化修改失败",
            ).await,
            "placeArmy" => {
                let unit = if opts.unit_key.is_empty() { "null".to_string() } else { serde_json::to_string(&opts.unit_key).unwrap_or_else(|_| "null".into()) };
                let expr = JS_PLACE_ARMY
                    .replace("__NATION_ID__", &nid)
                    .replace("__COUNT__", &num(if opts.count > 0.0 { opts.count } else { 1.0 }))
                    .replace("__UNIT_KEY__", &unit);
                self.wrap(expr, "放置军队失败").await
            }
            "ceasefire" => self.do_ceasefire(nation_id).await,
            "declareWar" => self.targeted(nation_id, "declare-war", "shuffle(pool)", "!atWar.has(n.id)", "没有可以宣战的势力", "游戏没有接受这次宣战", "宣战失败").await,
            "alliance" => self.targeted(nation_id, "alliance", "shuffle(pool)", "!atWar.has(n.id)", "没有可以结盟的势力", "游戏没有接受这次结盟", "结盟失败").await,
            "vassalize" => self.targeted(nation_id, "vassalize", "pool.sort((a, b) => (a.provinceIds || []).length - (b.provinceIds || []).length)", "!atWar.has(n.id)", "没有可以收为附庸的势力", "游戏没有接受这次收附庸", "收附庸失败").await,
            "annex" => self.targeted(nation_id, "annex", "pool.sort((a, b) => (a.provinceIds || []).length - (b.provinceIds || []).length)", "true", "没有可以吞并的势力", "游戏没有接受这次吞并", "吞并失败").await,
            "tradeAgreement" => self.targeted(nation_id, "trade-agreement", "shuffle(pool)", "!atWar.has(n.id)", "没有可以签订贸易协定的势力", "游戏没有接受这次贸易协定", "签订贸易协定失败").await,
            "cancelTrade" => {
                let pool = r#"(function () {
                  const out = [];
                  const ag = (frame.trade && frame.trade.agreements) || [];
                  for (let i = 0; i + 1 < ag.length; i += 2) { if (ag[i] === nationId) out.push(ag[i + 1]); else if (ag[i + 1] === nationId) out.push(ag[i]); }
                  return out;
                })()"#;
                self.frame_targeted(nation_id, "cancel-trade", pool, "没有可废除的贸易协定", "游戏没有接受这次废除贸易", "废除贸易协定失败").await
            }
            "releaseVassal" => self.frame_targeted(nation_id, "release-vassal", "(self.vassalIds || [])", "该势力没有附庸", "游戏没有接受这次解除附庸", "解除附庸失败").await,
            "exitAlliance" => self.self_action(nation_id, "exit-alliance", "退出同盟失败").await,
            "dissolveAlliance" => self.self_action(nation_id, "dissolve-alliance", "解散同盟失败").await,
            "independence" => self.self_action(nation_id, "independence", "宣布独立失败").await,
            "inciteRebellion" => self.neighbor_self(nation_id, "incite-rebellion", "煽动邻国叛乱失败").await,
            "civilWar" => self.neighbor_self(nation_id, "civil-war", "让邻国爆发内战失败").await,
            "expand" => self.wrap(JS_EXPAND.replace("__NATION_ID__", &nid).replace("__NOTICE_FN__", NOTICE_FN), "扩张失败").await,
            "appointLeader" => self
                .wrap(JS_APPOINT_LEADER.replace("__NATION_ID__", &nid).replace("__NOTICE_FN__", NOTICE_FN), "任命首领失败")
                .await,
            "nationGold" => {
                let amount = if opts.amount > 0.0 { opts.amount } else { DEFAULT_GOLD };
                let expr = JS_NATION_GOLD.replace("__NATION_ID__", &nid).replace("__AMOUNT__", &num(amount));
                self.wrap(expr, "注资失败").await
            }
            "goldRaid" => {
                let amount = if opts.amount > 0.0 { opts.amount } else { DEFAULT_GOLD };
                let expr = JS_GOLD_RAID.replace("__NATION_ID__", &nid).replace("__AMOUNT__", &num(amount));
                self.wrap(expr, "掠夺失败").await
            }
            "armyAssault" => {
                self.wrap(JS_ARMY_ASSAULT.replace("__NATION_ID__", &nid), "挥师失败").await
            }
            "armyRout" => {
                let pct = if opts.amount > 0.0 { (opts.amount / 100.0).clamp(0.1, 0.8) } else { 0.35 };
                let expr = JS_ARMY_ROUT
                    .replace("__NATION_ID__", &nid)
                    .replace("__PCT__", &format!("{pct}"));
                self.wrap(expr, "斩军失败").await
            }
            other => json!({ "ok": false, "error": format!("未知动作：{other}") }),
        }
    }

    async fn wrap(&self, expr: String, fail_prefix: &str) -> Value {
        match self.run(expr).await {
            Ok(v) => ok(v),
            Err(err) => json!({ "ok": false, "error": format!("{fail_prefix}：{err}") }),
        }
    }

    async fn do_ceasefire(&self, nation_id: u64) -> Value {
        let wars = self.wars_for(nation_id).await;
        if wars.is_empty() {
            return json!({ "ok": false, "error": "该势力当前没有正在进行的战争" });
        }
        let turn = {
            let mut m = self.ceasefire_turn.lock().await;
            let cur = *m.get(&nation_id).unwrap_or(&0);
            m.insert(nation_id, cur + 1);
            cur
        };
        let Some(target_id) = wars[turn % wars.len()].get("targetId").and_then(|v| v.as_u64()) else {
            return json!({ "ok": false, "error": "该势力当前没有正在进行的战争" });
        };
        let expr = JS_CEASEFIRE
            .replace("__NATION_ID__", &nation_id.to_string())
            .replace("__TARGET_ID__", &target_id.to_string());
        match self.run(expr).await {
            Ok(v) => {
                if v.get("changed") == Some(&Value::Bool(true)) {
                    json!({ "ok": true, "targetId": target_id, "warCount": wars.len(), "changed": true })
                } else {
                    let reason = notice_text(&v.get("notice").cloned().unwrap_or(Value::Null));
                    json!({ "ok": false, "targetId": target_id, "error": format!("停战失败：{}", if reason.is_empty() { "游戏没有接受这次停战".to_string() } else { reason }) })
                }
            }
            Err(err) => json!({ "ok": false, "targetId": target_id, "error": format!("停战失败：{err}") }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn targeted(&self, nation_id: u64, action_key: &str, order: &str, filter: &str, empty: &str, reject: &str, fail: &str) -> Value {
        let expr = JS_TARGETED
            .replace("__NOTICE_FN__", NOTICE_FN)
            .replace("__NATION_ID__", &nation_id.to_string())
            .replace("__ACTION__", action_key)
            .replace("__ORDER__", order)
            .replace("__FILTER__", filter)
            .replace("__EMPTY__", empty)
            .replace("__REJECT__", reject);
        self.wrap(expr, fail).await
    }

    /// 指定目标宣战（开战公投结算用）。
    pub async fn declare_war_on(&self, nation_id: u64, target_id: u64) -> Value {
        let expr = JS_WAR_ON
            .replace("__NOTICE_FN__", NOTICE_FN)
            .replace("__NATION_ID__", &nation_id.to_string())
            .replace("__TARGET_ID__", &target_id.to_string());
        self.wrap(expr, "宣战失败").await
    }

    async fn frame_targeted(&self, nation_id: u64, action_key: &str, pool: &str, empty: &str, reject: &str, fail: &str) -> Value {
        let expr = JS_FRAME_TARGETED
            .replace("__NOTICE_FN__", NOTICE_FN)
            .replace("__NATION_ID__", &nation_id.to_string())
            .replace("__ACTION__", action_key)
            .replace("__POOL__", pool)
            .replace("__EMPTY__", empty)
            .replace("__REJECT__", reject);
        self.wrap(expr, fail).await
    }

    async fn self_action(&self, nation_id: u64, action_key: &str, fail: &str) -> Value {
        let reject = format!("游戏没有接受这次{}", fail.trim_end_matches("失败"));
        let expr = JS_SELF
            .replace("__NOTICE_FN__", NOTICE_FN)
            .replace("__NATION_ID__", &nation_id.to_string())
            .replace("__ACTION__", action_key)
            .replace("__REJECT__", &reject);
        self.wrap(expr, fail).await
    }

    async fn neighbor_self(&self, nation_id: u64, action_key: &str, fail: &str) -> Value {
        let reject = format!("游戏没有接受这次{}", fail.trim_end_matches("失败"));
        let expr = JS_NEIGHBOR_SELF
            .replace("__NOTICE_FN__", NOTICE_FN)
            .replace("__NATION_ID__", &nation_id.to_string())
            .replace("__ACTION__", action_key)
            .replace("__EMPTY__", "周边没有可作用的势力")
            .replace("__REJECT__", &reject);
        self.wrap(expr, fail).await
    }
}
