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

势力 / 省份没有跟随能力，坐标要自己取，**但不能把质心直接当 `x/y` 传**：

```js
// ⚠️ 错误写法：地图会被推到屏幕外，画面变成一片空白米色，而 getCamera() 还会原样回读
host.setCamera({ x: n.center[0], y: n.center[1], scale: 1.05 });

// ✅ 正确写法：x/y 是「地图容器在屏幕上的平移量」，不是世界坐标
const size = host.driver.getScreenSize();          // {width: 1920, height: 1079}
const inset = host.viewInset || {};                // {top:0, right:0, bottom:48.62, left:0}（底部菜单栏）
const vw = size.width - (inset.left||0) - (inset.right||0);
const vh = size.height - (inset.top||0) - (inset.bottom||0);
const cx = (inset.left||0) + vw / 2, cy = (inset.top||0) + vh / 2;
const f = host.getRenderFrame();
const n = f.nations.get(nationId);                 // 势力质心：nations 是 Map，每项自带 center
host.setCamera({ x: cx - n.center[0] * s, y: cy - n.center[1] * s, scale: s });

// 省份质心：只在标注布局的上下文里
const p = host._nationLabelLayout.ctx.provinces[provinceId];
host.setCamera({ x: cx - p.center[0] * s, y: cy - p.center[1] * s, scale: s });
```

依据是游戏自己的 `Inspector._focusPoint()`（`index-*.js` 223953 行）就是这么换算的。缩放也别乱取：
游戏用 `fit = min(vw/4800, vh/2698) * 0.9`（≈0.343）再 `× 3`，约等于 **1.03**，所以势力 1.05、
省份 1.6 是对的，错的一直是 `x/y`。

`nationLabelCenter(nationId)` 也能给势力坐标，但要求 `mapViewId === 'political'` 且标注已排好，
所以只当兜底。

**排查记录**：这个错很隐蔽——`getCamera()` 会精确回读你传的任何值，看起来"链路全通"；
真正的判据是截图，画面整片米色（= 只剩羊皮纸底图）就说明地图被平移出屏了。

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

---

## 9. 动作层：19 个动作与两道闸门（2026-12-06 补测）

### 9.1 新接的三个动作

| 动作 key | 用到的通道 | 实测结果 |
|---|---|---|
| `appointLeader` | `sim.query('leaderCandidates',{nationId})` → `editor.editObject({type:'nation_action', action:'appoint-leader', characterId})` | 成功：莱奥斯首领「维托里奥 卡鲁索」→「维尔纳 贝克」，`changed:true`，`leaderCandidates.leaderId` 同步变成 3464 |
| `nationGold` | `sim.dispatch([{type:'nation_gold_delta', nationId, amount}])` | 成功：国库 −21736 → −20936（+800） |
| `goldRaid` | `sim.dispatch([{type:'nation_gold_transfer', fromNationId, toNationId, amount, reason}])` | 成功：松德高 54929 → 54129，本国 +800 |

**关键坑：金库类 intent 不能用 `editor.editObject`。** 直接调会抛
`当前宿主没有对象编辑命令通路`——`editObject` 只放行编辑器作用域内的 intent，
`nation_gold_delta` / `nation_gold_transfer` 必须走 `sim.dispatch`。

**另一个坑：`sim.dispatch` 对金库 intent 返回 `[null]`**（handler 没有返回值），
所以「成功与否」不能看返回值，得用 `sim.query('inspector', {})` 读
`nations[].gold` 做前后对比。`inspector` 每行形如
`{id, name, color, provinces, population, gold, destiny, armies, strength, blank}`。

### 9.2 附庸的真实限制（`VassalNeedIndependence`）

源码 `executeNationAction` 里：带目标的动作只有 `trade-agreement` / `cancel-trade` /
`release-vassal` 对附庸放行，另外 `exit-alliance` 单独拦。落到我们的动作 key 上，
附庸国**打不动**的是这 7 个：

`declareWar`、`alliance`、`vassalize`、`annex`、`ceasefire`、`civilWar`、`exitAlliance`

其余（增兵、扩张、反腐、煽动叛乱、换首领、注资、掠夺、贸易、废贸易、放附庸、解散同盟）
不受附庸身份影响。当前存档实测有 4 个附庸：卡恩堡→莱奥斯、伊夫雷亚→莱奥斯、
菲尼克西亚→莱奥斯、斯科皮奥斯→42。

礼物链路上已经在执行前查 `overlordId`（渲染帧字段），是附庸就当场拒绝并说明，
不再让它打到游戏里失败。

### 9.3 观众可见范围（白名单：只开 6 个）

21 个动作里，**观众席只留 6 个**，改成白名单实现（`catalog::AUDIENCE`），
不在名单里的一律拦，而不是像早期那样"排除三个"：

| 白名单动作 | key | 观众看得见的变化 |
|---|---|---|
| 增兵 | `placeArmy` | 首都多一支军团，地图上多一面军旗 |
| 反腐 | `lowerCorruption` | 国运档位降一档（靠战报文字播报） |
| 宣战 | `declareWar` | 地图出现交战标记、边界压力 |
| 掠夺 | `goldRaid` | 对手国库数字当场变少 |
| 挥师 | `armyAssault` | 军旗开始行军，目标省份出现进攻状态 |
| 斩军 | `armyRout` | 敌军团的兵力数字掉三成多 |

其余 15 个（`ceasefire` / `alliance` / `vassalize` / `expand` / `annex` / `tradeAgreement` /
`cancelTrade` / `releaseVassal` / `exitAlliance` / `dissolveAlliance` / `independence` /
`inciteRebellion` / `civilWar` / `appointLeader` / `nationGold`）是**主播专用**：
礼物链路在 `handle_gift` 里直接拦，前端礼物下拉只列这 6 个，
`api_gifts.hostOnly` 返回全部 15 个 key，规则表里已有行会加「仅主播，观众不触发」后缀，
主播的测试按钮仍可全量调用 21 个。

取舍理由：观众点下去 30 秒内要能看见"地图变了 / 有人吃亏 / 结果不可预测"。
外交慢变量（贸易、同盟、放附庸）和换首领都过不了这一关——观众花了钱却看不出发生了什么，
不如收进主播面板，在剧情节点手动放。

`lowerCorruption` 的配额默认 2 次 / 60 秒 / 单次 1 档，与其它动作一样走 `rules::guard`。
### 9.4 军事层：挥师与斩军（21 个动作）

军事动作全部是 **intent 通道**，和金币一样不能走 `editor.editObject`，必须 `sim.dispatch`。
返回同样是 `[null]`，效果要靠回读确认：军队用 `sim.query('army', { id })`。

`sim.query('army', { id })` 的关键字段：
`{id, ordinal, nationId, nationName, state, type, order, provinceId, provinceName,
destinationProvinceId, attackProvinceId, status:{kind,provinceId,provinceName}, troops,
maxTroops, power, units:[{type,count,max,morale}], enemiesDestroyed, campaigns}`。
注意参数键是 **`id`**（`{armyId}` 返回 `null`）。

渲染帧 `armies[]` 每项只有
`{id, nationId, x, y, state, provinceId, targetProvinceId, attackTargetPid, unitTypeId,
unitKey, isEmergencyCall, atSea, isAttacking, playerOrderPid, playerOrderHold}`——
**没有 troops**，要兵力必须逐个 query。

**挥师 `armyAssault`**：挑本国一支军团 → `{type:'army_attack_order', armyId, targetPid}`，
目标取当前交战对手里省份最少的一国，优先它和本国接壤的省份，否则打首府。
实测（莱奥斯 id=29 → 卡恩堡 id=10 首府 190 多库姆斯克）：
军团 3256 从 `state:idle` 变成 `state:moving`，
`destinationProvinceId` / `attackProvinceId` 都变成 190，
`status.kind` 变成 `goingToAttack`。
**注意 `order` 字段不会变**（本来就是 `attack_enemy_province`），
不能用它判断命令是否生效，要看 `attackProvinceId`。

**斩军 `armyRout`**：`{type:'damage_army', armyId, amount, statAmount}`，
打在交战对手兵力最多的一支军团上。

**关键坑：`amount` 不是人头数，是「十人单位」，实际掉兵 = amount × 10。**
实测同一支 1000 兵的军团：amount 5 → 剩 950、10 → 剩 900、25 → 剩 750、50 → 剩 500。
所以按人头写会夸张 10 倍：拿 1500 打 3000 兵的军团会把它整支打没（实测 7225 号直接消失）。
正确换算：`amount = troops / 10 * 比例`；默认 35%，
实测 3000 兵 → amount 105 → 剩 1950，误差为 0。

两道副作用：被打残的军团会进入 `state:reorganizing`（回城补员）；
`damage_army` 在交战状态下可能同时触发同回合的交战结算，所以报文里的
「掉多少兵」一律用**前后回读的真实差值**，不用计划值。
