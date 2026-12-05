# 游戏接口实测校准（2026-12）

这份文档只记一件事：**哪些接口是真跑通的，哪些是旧文档写错了**。
所有结论都来自在运行中的游戏上直接用 CDP 求值，不是读代码猜的。

- 环境：FantasyMapSimulator v2（2026-11-18 版） / Electron 44.2.0 / Chrome 152
- 接入：`FantasyMapSimulator.exe --remote-debugging-address=127.0.0.1 --remote-debugging-port=9222`
- 页面：`fms-app://game/index.html`，求值目标是 `type=page` 那一项
- 世界状态：70 个势力 / 325 支军队 / 18 个存活势力 / 1064 个省份

---

## 1. 四问四答

| 问题 | 结论 | 证据 |
|---|---|---|
| 镜头跟随怎么调 | **只能跟军队/舰队**。势力、省份要自己算坐标再 `setCamera` | `_tickCameraFollow` 只处理 `kind==='army'｜'navy'`，其他 kind 直接取消跟随 |
| `sim.query('nationEditor')` 字段 | **恒返回 `null`**，这条路是死的 | 三种参数（无参 / `{nationId}` / `{}`）全部 `null` |
| 战事对手字段 | 用渲染帧 `enemyPairs`（`Set<"a:b">`）或 `frame.isAtWar(a,b)` | `enemyPairs` 实样 `["29:63","63:29","30:63"]`，双向都存 |
| `declare-war` 指定目标 | **可用**，但正确形状是 `from` / `to` | 实测 wars 10→11，`isAtWar(A,B)` 由 false 变 true |

### 宣战的最小可用写法

```js
await host.sim.dispatch([{ type: 'diplomacy_declare_war', from: 20, to: 72 }])
```

`_declareWar(from, to, attackers, defenders, sourceWarId, silent)`：只给 `from/to` 时走
`diplomacy.declareWar(from, to, at)`；给了 `attackers/defenders` 两个数组则走
`declareWarSides`（多国联军）。停战同理：

```js
await host.sim.dispatch([{ type: 'diplomacy_sign_truce', a: 20, b: 72 }])   // isAtWar → false
```

> 但直播场景别直接用底层 intent，用下面的 `nation_action`——它会顺带生成
> 战争理由、战争目标（吞并全境）、解散同盟，事件链才是完整的。

---

## 2. 旧文档里写错的三处

1. **`host.getDisplayState()` 存在**，返回 `{revision, nations[], provinces, districts, views, nationsById, catalogs, ...}`。
   之前以为没有，是因为 `Object.getOwnPropertyNames(host)` 有 160 个键、取样时被截断到 140。
2. **`host.getSimState()` 也存在**，与 `sim.getState()` 同结构：
   `{paused, speedIndex, speed, stepCount, time, date:{year,month,day,dayNumber}, calendarOffsetDays, lastError}`。
3. **`setCameraFollow` 的 `kind` 只有 army / navy 两种**，文档里写的 `nation` 是错的。

---

## 3. 镜头：真相与正确写法

```js
host.getCamera()                     // → {x, y, scale}  当前视口
host.setCamera({x, y, scale})        // 平移，缺省的字段保持不变
host.centerCamera()                  // 整图居中
host.setCameraFollow({kind:'army', id})   // 只认 army / navy
host.setCameraFollow(null)                // 解除跟随
```

势力 / 省份没有跟随能力，坐标要自己取：

```js
// 势力质心：渲染帧的 nations 是 Map，每项自带 center
const f = host.getRenderFrame();
const n = f.nations.get(nationId);          // {id, name, color, center:[x,y], provinceIds, allyIds, vassalIds, overlordId, cultureName}
host.setCamera({ x: n.center[0], y: n.center[1], scale: 1.05 });

// 省份质心：只在标注布局的上下文里
const p = host._nationLabelLayout.ctx.provinces[provinceId];
host.setCamera({ x: p.center[0], y: p.center[1], scale: 1.6 });
```

`nationLabelCenter(nationId)` 也能给势力坐标，但要求 `mapViewId === 'political'` 且标注已排好，
所以只当兜底。

**实测对齐**：设 `{x:2615.95, y:1691.80, scale:1.05}` 后 `getCamera()` 原值返回；
省份 168「索利科夫」同理，`{x:2990.93, y:1617.93, scale:1.6}` 精确命中。

---

## 4. 指令通道：`sim.dispatch`

```js
const r = await host.sim.dispatch([{ type: 'nation_action', action: 'declare-war', nationId: 12, targetId: 11 }]);
// → [{ ok:true, changed:true, action:'declare-war', nationId:12, targetId:11, warId:... }]
```

- worker 模式下链路是 `sim.dispatch → SimWorkerBackend.dispatch → controller.applyIntents`
- 返回**数组**，一条 intent 一个结果
- 未知 type 会被静默跳过（没有 handler）；未知 action 返回 `{ok:false, error:'unknown nation action: xxx'}`
- 校验失败不抛异常，返回 `{ok:true, changed:false, notice:{k:'Action_PickOtherState'}}`

`host.editor.editObject(intent)` 也在（Promise），但直播链路统一走 `dispatch` 更稳。

### `nation_action` 的 17 个动作

带目标的（需要 `targetId`）：
`declare-war`、`ceasefire`、`alliance`、`vassalize`、`release-vassal`、`annex`、`trade-agreement`、`cancel-trade`

不带的：
`exit-alliance`、`dissolve-alliance`、`independence`、`incite-rebellion`、`civil-war`、
`regenerate-families`、`expand`、`place-army`、`appoint-leader`

附庸只能做 `trade-agreement` / `cancel-trade` / `release-vassal`，其余带目标动作会被
`VassalNeedIndependence` 挡掉——**这条对观众菜单很关键：附庸势力不能宣战**。

### 高频动作的实测要点

- `declare-war` 会检查 `Action_AlreadyAtWar`、`Action_TargetUnconquerable`、`Action_PickOtherState`
- `ceasefire` 需要 `time.yearUnit > 0`，否则 `Action_SystemNotReady`
- `expand` / `place-army` 走的是同一套 `nation_action`，不用再拼旧模板

---

## 5. 势力资料：用 `mapSelection`

`nationEditor` 死了，但游戏自己的情报面板数据是活的：

```js
const sel = await host.sim.query('mapSelection', { provinceId: 168 });
// {
//   viewId:'political', kind:'nation', kindLabel:'State', key:0,
//   title:'迪特马申', color:'#ff9faf', empty:false,
//   selectedProvinceId:168, provinceIds:[...55], provinceNames:[...],
//   provinceCount:55, nationIds:[12], nationNames:['迪特马申'],
//   population:1779656, rasterArea:...,
//   details:[['Edit_PoliticalSystem','Federation'], ['Culture','Ciestundu'], ['NationCard_StateReligion','Buddhism'], ['Dossier_Provinces',55], ['Population',1779656]]
// }
```

要点：

- 只认 `provinceId`（传 `nationId` / `id` / `key` 都返回空壳）
- 传势力任一省份就会解析成「势力」条目，所以用 `capitalProvinceId` 最稳
- `details` 里是**本地化 key + 值**，中文名要靠游戏语言包，别硬编码翻译
- `empty:true` 时所有数值都是 0，要先判空

---

## 6. 读接口清单（实测存在）

同步 `sim.read(name, params)`：
`viewContext`、`nation`、`nationName`、`province`、`cultureCatalog`、`religionCatalog`、
`cultureMilitaryProfile`、`mapDefaultMilitaryProfile`、`builtInMilitaryProfile`、
`nationMilitaryBinding`、`atheismId`、`holyProvinceByReligion`

异步 `sim.query(name, params)`：
`familyDeletion`、`climateEditor`、`biomeEditor`、`waterwayEditor`、`riverLifecycle`、`riverEditor`、
`calendarEditor`、`statisticsHistory`、`historyTimePoints`、`historyOwnerSnapshot`、`polityLineage`、
`polityLineageSnapshot`、`globalEditor`、`globalCommand`、`characterEditTarget`、`characterEditor`、
`familyRebellion`、`familySpouseCandidates`、`familyEditor`、`nationEditor`、`nationMilitaryUnits`、
`leaderCandidates`、`cultureWeightOptions`、`nationCreateOptions`、`governmentOffices`、`officeCandidates`、
`nationOfficialTitles`、`provinceEditor`、`nameTranslationSources`、`districtEditor`、`catalogDeletion`、
`catalogLibrary`、`randomTemplateName`、`randomTemplateNames`、`personalCatalogTemplate`、
`distributionEditor`、`districtRegeneration`、`wastelandEditor`、`districtStatsEditor`、
`provinceStatsEditor`、`districtStatsPreview`、`inspector`、`mapSelection`、`composition`、`familyTree`、
`historyTimeline`、`familyChronicle`、`nationChronicle`、`army`、`navy`、`tradePair`、`tradeRoutes`、
`provincePopulations`、`character`、`family`、`families`、`allianceEditor`、`allianceGroups`、
`worldPulse`、`catalogState`

直播真正用得上的就四个：`worldPulse`（`{nations, wars}` 两个数）、`historyTimeline`
（`{limit}` 取事件流，每条带 `type/text/important/marks`）、`mapSelection`（势力资料）、
`inspector`（综合态势）。其余都是编辑器用的，观众侧用不到。

---

## 7. 代码里改了哪几处

| 文件 | 改了什么 | 原因 |
|---|---|---|
| `world/camera.rs` | 整个重写 | 原来按候选方法名瞎试，现在势力/省份算质心 `setCamera`，军队/舰队 `setCameraFollow` |
| `world/query.rs` | `nation_rows` / `nation_detail` / `sim_clock` / `display_state` / 新增 `wars_for` | 详情原来查 `nationEditor`（恒 null），盘面原来假设 `nations` 是数组 |
| `world/intent.rs` | 传输层换 `sim.dispatch`，识别内层 `ok:false` | 旧版走 `editor.editObject` 且不检查内层错误，失败会当成功 |
| `world/service.rs` | `JS_LIST_NATIONS` 改读渲染帧，`JS_WARS` 改 `isAtWar` | 拿到质心/颜色，交战关系不再依赖 `inspector` 形状 |
| `cmd/mod.rs` | `api_camera` 支持 `kind='world'` 整图居中 | 投票结束要复位 |

---

## 8. 还没验证的

- `navy` 跟随：`setCameraFollow({kind:'navy'})` 代码上走 `navalView.positionOf`，但这个存档里没舰队，没实测
- `inspector` 的正确参数形状：现在绕开了，如果以后要看战争进度条得补测
- 军队跟随的实际平滑度：设了 follow 后镜头会动，但 `cameraFollow` 是私有字段，读不到跟随状态，只能看画面
- `mapSelection` 的 `province` 条目（传 `provinceId` 且被视为省份而非势力时）字段没逐个核对