# FantasyMapSimulator v2 接口总清单

本文件记录《架空地图模拟器》（FantasyMapSimulator v2）页面暴露的**全部接口**：只读查询 + 可控制（写入）接口，供「FMS 互动台」做解说、数据展示、弹幕/礼物驱动操作。

- **来源**：逆向 `app.asar`（`electron/preload.cjs`、`dist/assets/index-*.js`、`dist/assets/sim-worker-*.js`）静态分析
- **访问方式**：互动台用 `--remote-debugging-port=9222` 启动游戏，经 CDP `Runtime.evaluate` 在页面上下文执行脚本
- **访问入口**：`window.host`（主控对象）、`window.fmsPlatform`（本机原生能力）
- **稳定性**：全部为游戏内部实现，**没有版本契约**。升级后可能改名或改结构，建议收敛在一个适配层，出问题只改一处

---

## 0. 能力总览

| 能力 | 入口 | 同步/异步 | 典型用途 |
|---|---|---|---|
| 仿真状态 | `host.getSimState()` | 同步 | 日期、暂停、倍速 |
| 渲染帧 | `host.getRenderFrame()` | 同步 | 国家、军队、海军、商队、交战关系 |
| 显示镜像 | `host.getDisplayState()` | 同步 | 国家/行省的 UI 展示数据 |
| 同步查询 | `host.sim.read(name, params)` | 同步 | 单个国家 / 行省 / 目录 |
| 异步查询 | `host.sim.query(name, params)` | Promise | 历史、统计、检查器、各类编辑器数据 |
| 批量写入 | `host.sim.dispatch(intents)` | 同步返回 | 一次提交多条指令 |
| **单条写入** | `host.editor.editObject(intent)` | Promise | 全部可控制操作（115 种 intent） |
| 语义化写入 | `host.editor.editNationMetadata(...)` 等 | Promise | 常用元数据编辑的快捷封装 |
| 仿真控制 | `host.startSim()` / `pauseSim()` / `setSimSpeedIndex(i)` | 同步 | 播放、暂停、倍速 |
| 存档 | `host.saveToSlot()` / `loadFromSlot()` / `saveMapToFile()` | 混合 | 快速存档、地图文件 |
| 地图生成 | `host.regenerate()` / `newBlankMap()` / `clearMap()` | Promise | 重新生成世界 |
| 相机/样式 | `host.setCamera()` / `setMapView()` / `setOceanColor()` | 同步 | 视角与画面 |
| 事件订阅 | `host.frameEvents.on(name, fn)` | 回调 | 实时快讯触发 |
| 本机能力 | `window.fmsPlatform.*` | Promise | 存档文件、Mod、工坊、壁纸、系统 |

> ⚠️ 默认运行在 **worker 模式**（`host.simWorkerEnabled === true`），此时 `host.world`、`host.kernel` 均为 `null`，**不能**直接读 `host.world.nations`。必须走 `host.sim` / `host.data` / `getRenderFrame()`。

---

## 1. 仿真状态 `host.getSimState()`

```js
const s = host.getSimState();
// {
//   date: { year, month, day, dayNumber },   // 游戏内日期
//   time,                                    // 内部时间
//   paused: boolean,
//   speedIndex: number,
//   speed: number,
//   calendarOffsetDays: number,
//   lastError: string | null
// }
```

---

## 2. 渲染帧 `host.getRenderFrame()`

每帧由 worker 推送并水合，含当前画面所需的全部实体。

```js
const f = host.getRenderFrame();
// {
//   key, revision, time,
//   date: { year, month, day },
//   nations: Map<id, Nation>,
//   armies: Army[],
//   naval:   { ... },
//   trade:   { count, data, agreements, goods },
//   enemyPairs, hostility,
//   nationById(id) -> Nation | null,
//   isAtWar(a, b) -> boolean
// }
```

**Nation**

```js
{
  id, name, color,
  active, isBlankState,
  capitalProvinceId,
  center: [x, y],
  provinceIds: number[],
  allyIds: number[],
  overlordId: number | null,
  vassalIds: number[],
  cultureName
}
```

**Army**

```js
{
  id, nationId,
  x, y,
  state,                 // 如 'moving' / 'idle' ...
  provinceId, targetProvinceId, attackTargetPid,
  unitTypeId, unitKey,
  isEmergencyCall,
  atSea,
  isAttacking,
  playerOrderPid, playerOrderHold
}
```

**坐标**：行省中心点取 `host.map.provinces[pid].center`（`[x, y]`），或 `host.sim.query('provinceEditor', { provinceId })` 返回的 `center`。

---

## 3. 显示镜像 `host.getDisplayState()`

```js
{
  revision,
  nations:   NationRow[],
  provinces: ProvinceRow[],
  districts: DistrictRow[],
  nationsById: Map<id, NationRow>,
  districtsById: Map<id, DistrictRow>,
  views: { ... },
  catalogs,
  language
}
```

由 worker 增量推送（`baseRevision` / `revision` 连续性校验），比渲染帧更贴近 UI 展示，**可能落后一帧**，对解说无影响。

`host.getDisplayCatalogs()` 返回目录数据：`{ cultureCatalog, religionCatalog, catalogs: { militaryProfiles, mapDefaultMilitaryProfile, builtInMilitaryProfile, militaryBindings, atheismId, holyProvinceByReligion } }`。

---

## 4. 同步查询 `host.sim.read(name, params)`

在当前线程直接求值，返回结果本身（不是 Promise）。共 11 个：

| name | 参数 | 返回 |
|---|---|---|
| `nation` | `{ id }` | `NationRow \| null`（来自 `getDisplayState().nationsById`） |
| `nationName` | `{ id }` | `string \| null` |
| `province` | `{ id }` | `ProvinceRow \| null` |
| `viewContext` | `{ viewId }` | 视图上下文 |
| `cultureCatalog` | — | 文化目录 |
| `religionCatalog` | — | 宗教目录 |
| `cultureMilitaryProfile` | `{ cultureId }` | 军力配置 |
| `mapDefaultMilitaryProfile` | — | 默认军力配置 |
| `builtInMilitaryProfile` | — | 内置军力配置 |
| `nationMilitaryBinding` | `{ nationId }` | 国家军力绑定 |
| `atheismId` | — | 无神论 ID |
| `holyProvinceByReligion` | — | 宗教圣地映射 |

> 若查询名只存在于异步表，`read()` 会抛错：`"查询 xxx 在世界所在线程求值，只能经 query() 异步读取"`。

---

## 5. 异步查询 `host.sim.query(name, params)`

走 worker RPC，返回 `Promise`。下表为全部已注册查询（共 57 个）。

### 5.1 历史 / 统计 / 局势

| name | 参数 | 说明 |
|---|---|---|
| `historyTimeline` | `{ nationId?, familyId?, eventTypes?, excludeTypes?, fromDay?, toDay?, limit? }` | 历史事件流（核心），默认 `limit: 800` |
| `historyTimePoints` | — | 历史时间轴采样点 |
| `historyOwnerSnapshot` | `{ index, translations? }` | 某时点领土归属快照 |
| `statisticsHistory` | — | `{ records, nations }` 统计历史 |
| `worldPulse` | — | `{ nations: 活跃国数, wars: 进行中战争数 }` |
| `nationChronicle` | `{ nationId }` | 单国编年史 |
| `familyChronicle` | `{ familyId }` | 家族编年史 |
| `polityLineage` | `{ translations? }` | 政权世系 |
| `polityLineageSnapshot` | `{ column }` | 世系某一列快照 |
| `allianceGroups` | — | 当前同盟分组 |
| `tradeRoutes` | `{ nationId }` | 贸易路线 |
| `tradePair` | `{ a, b }` | 双边贸易详情 |
| `provincePopulations` | — | 各行省人口 |

### 5.2 实体详情

| name | 参数 | 说明 |
|---|---|---|
| `inspector` | `{ viewId?, nationId?, provinceId?, fallbackViewId? }` | 检查器面板模型（`model.nation` 为国家详情） |
| `mapSelection` | `{ viewId?, provinceId? }` | 地图选中上下文 |
| `composition` | `{ provinceIds, nationId? }` | 行省构成（文化/宗教占比） |
| `army` | `{ id }` | 军队详情 |
| `navy` | `{ id }` | 海军详情 |
| `character` | `{ id }` | 人物 |
| `family` | `{ id, includeMembers? }` | 家族 |
| `families` | — | 家族全量 |
| `familyTree` | `params` | 家族树 |
| `catalogState` | — | 文化 / 宗教 / 军力目录状态 |

### 5.3 编辑器数据（读，用于写前取 `fields` / `expected`）

| name | 参数 | 对应写入 |
|---|---|---|
| `nationEditor` | `{ nationId }` | `nation_metadata_edit` |
| `wastelandEditor` | `{ nationId }` | `wasteland_metadata_edit` |
| `provinceEditor` | `{ provinceId }` | `province_metadata_edit` |
| `districtEditor` | `{ districtId }` | `district_metadata_edit` |
| `districtStatsEditor` | `{ districtId }` | `district_stats_edit` |
| `provinceStatsEditor` | `{ provinceId }` | `district_stats_edit`（单省） |
| `districtStatsPreview` | `{ districtId, provinceId, kind, values, expected }` | 批量数值预览 |
| `nationMilitaryUnits` | `{ nationId }` | 可放置兵种 `units[].unitKey` |
| `leaderCandidates` | `{ nationId }` | `appoint-leader` 的 `characterId` |
| `characterEditor` | `params` | `character_metadata_edit` |
| `characterEditTarget` | `params` | 人物编辑目标 |
| `familyEditor` | `params` | `family_metadata_edit` |
| `familyRebellion` | `params` | `family_rebellion_edit` |
| `familySpouseCandidates` | `params` | 联姻候选 |
| `allianceEditor` | `params` | `alliance_metadata_edit` |
| `governmentOffices` | `params` | `government_office_edit` |
| `officeCandidates` | `params` | 官职候选人 |
| `nationOfficialTitles` | `params` | 国家官衔 |
| `catalogLibrary` | — | 目录库（模板/个人） |
| `catalogDeletion` | `params` | 目录删除依赖检查 |
| `randomTemplateName` / `randomTemplateNames` | `params` | 随机名 |
| `personalCatalogTemplate` | `params` | 个人模板 |
| `distributionEditor` | `params` | `distribution_paint_edit` |
| `nameTranslationSources` | `params` | `name_translations_edit` |
| `climateEditor` | — | `climate_regenerate` |
| `biomeEditor` | — | `biome_regenerate` / `biome_cells_edit` |
| `waterwayEditor` | — | `waterways_regenerate` |
| `riverEditor` | — | `river_edit` |
| `riverLifecycle` | — | `river_lifecycle` |
| `calendarEditor` | — | `calendar_edit` |
| `globalEditor` | — | `global_options_edit` |
| `globalCommand` | `{ action }` | `global_command_execute` 的 `expected` 快照 |
| `districtRegeneration` | — | `district_regenerate_edit` |
| `nationCreateOptions` | — | `nation_create_edit` 可选政体/民族 |
| `cultureWeightOptions` | — | 文化权重选项 |

### 5.4 批量写入 `host.sim.dispatch(intents)`

```js
host.sim.dispatch([
  { type: 'nation_action', action: 'ceasefire', nationId: 3, targetId: 7 },
  { type: 'nation_gold_delta', nationId: 3, amount: 500 },
]);
```

等价于一次性 `controller.applyIntents()`，比逐条 `editObject` 快；但**没有校验、没有 `ok/changed/notice` 返回**，也不做编辑锁检查。适合"确定要发生"的批量调整。

---

## 6. 高层数据模型 `host.data.*`

语义化封装，**推荐优先使用**，比直接拼 query 稳定。

| 组 | 方法 | 返回 |
|---|---|---|
| `Nation` | `GetName(id)` / `GetColor(id)` / `IsActive(id)` | 基础字段 |
| | `GetProvinceIds(id)` / `GetCapitalProvinceId(id)` | 领土信息 |
| | `GetDetail(id)` | `inspector` 中的国家详情 |
| `Province` | `GetName(id)` / `GetOwner(id)` / `IsLand(id)` | 基础字段 |
| | `GetSelection(id, viewId?)` | 选中信息 |
| `Clock` | `GetDate()` | 游戏内日期 |
| `Sim` | `IsPaused()` / `GetSpeed()` | 仿真控制状态 |
| `World` | `GetPulse()` | `{ nations, wars }` |
| `Family` | `Get(id)` / `GetAll()` / `GetTree(params)` | 家族 |
| `Character` | `Get(id)` | 人物 |
| `History` | `GetTimeline(params)` | 同 `historyTimeline` |
| `Alliance` | `GetGroups()` | 同盟分组 |

---

## 7. 历史事件

### 7.1 读取

```js
const model = await host.sim.query('historyTimeline', {
  limit: 50,                                  // 取最近 50 条
  eventTypes: ['war_declared', 'province_captured'],   // 可选：只保留这些类型
  excludeTypes: ['province_captured'],        // 可选：排除这些类型
  fromDay: 100, toDay: 200,                   // 可选：按 dayNumber 区间
  nationId: 3,                                // 可选：只看某国
});
// model.events 按 dayNumber 升序，末尾 limit 条
```

> 内部固定排序：先按 `dayNumber` 升序、再按插入序；`limit` 取**最后 N 条**（即最新）。

### 7.2 事件结构

```js
{
  id: "dayNumber:index:type",
  type: "war_declared",
  nfwType,
  year, dayNumber,
  icon,
  text:  "魏国向蜀国宣战",     // ★ 已本地化的完整中文句子，可直接播报
  key, args, parts,
  important: true,             // 是否「大事」，可直接作为播报门槛
  marks: [...],                // 涉及的国家（含 id / 名称 / 颜色）
  details: [ { key, value } ]  // 明细字段
}
```

**关键点**：`text` 已由游戏按当前语言渲染完毕，无需自己拼「A 对 B 宣战」。

### 7.3 类型全表（`EVENT_TYPE_KEYS`，共 28 种）

| 分组 | type |
|---|---|
| 战争 | `war_declared`、`war_ended`、`peace_settled` |
| 领土 | `province_captured`、`capital_fallen`、`capital_fall_civil_war` |
| 国家 | `nation_founded`、`nation_destroyed`、`nation_restored`、`state_reformed`、`dynasty_changed`、`election_held` |
| 领袖 | `leader_died`、`leader_appointed` |
| 内乱 | `rebellion_started`、`civil_war_started` |
| 附庸 | `vassal_established`、`vassal_tribute_collected`、`vassal_rebellion_started` |
| 同盟 | `alliance_formed`、`alliance_joined`、`alliance_dissolved` |
| 家族 | `family_fate`、`family_founded` |
| 贸易 | `trade_agreement_signed`、`trade_agreement_ended` |
| 其他 | `nfw_imported` |

---

## 8. 帧事件订阅 `host.frameEvents`

### 8.1 机制

- `host.events` 是主线程事件总线；`host.frameEvents` 是带逐帧批次 flush 的包装层
- worker 线程产生的事件会被转发到主线程：`host.events.emit(name, payload)`
- `frameEvents.on(name, fn)` 注册后，事件在**下一次 flush** 时回调（不是同步触发）
- 返回值为取消订阅函数

```js
const off = host.frameEvents.on('war2:declared', (payload) => { /* ... */ });
// off();  // 取消
```

- 历史事件额外走一条通道：`history:record`，同时会推入 `host.notificationCenter`

### 8.2 事件名全表（`EVENTS`，共 91 个）

| 分组 | 事件名 |
|---|---|
| 全局 | `nations:updated`、`global:options_edited`、`global:command_executed`、`map:view_changed` |
| 仿真 | `sim:date_changed`、`sim:pause_changed`、`sim:speed_changed` |
| 地图编辑 | `annotations:images_changed`、`annotations:labels_changed`、`climate:edited`、`biomes:edited`、`sea_routes:edited`、`rivers:edited`、`calendar:edited`、`districts:updated` |
| 行省 | `province:edited`、`province:captured`、`province:retired`、`province:restored`、`province:hp_changed` |
| 陆军 | `army:spawned`、`army:spawn_fx`、`army:moved`、`army:state_changed`、`army:type_changed`、`army:dead`、`army:disbanded` |
| 海军 | `navy:spawned`、`navy:disbanded`、`navy:damaged`、`navy:sunk`、`navy:moved`、`navy:state_changed`、`navy:target_changed` |
| 港口 | `naval:build_queue_changed`、`naval:port_occupation_changed`、`naval:port_control_changed`、`naval:army_damaged` |
| 商船 | `merchant:spawned`、`merchant:disbanded`、`merchant:damaged`、`merchant:sunk`、`merchant:moved`、`merchant:target_changed` |
| 战斗 | `battle:ended` |
| 外交 | `diplomacy:relation_changed`、`diplomacy:treaty_added`、`diplomacy:treaty_removed`、`diplomacy:war_started`、`diplomacy:war_ended` |
| 同盟 | `diplomacy:alliance_formed`、`diplomacy:alliance_joined`、`diplomacy:alliance_dissolved`、`diplomacy:alliance_edited` |
| 贸易 | `trade:agreement_signed`、`trade:agreement_ended` |
| 附庸 | `vassal:established`、`vassal:released`、`vassal:tribute_collected`、`vassal:rebellion_started` |
| 战争 V2 | `war2:declared`、`war2:settled`、`war2:capital_fallen`、`war2:capital_fall_civil_war`、`war2:capital_fall_resolved` |
| 家族 | `family:rebellion_edited`、`family:edited`、`family:lifecycle_edited`、`family:territories_edited`、`family:fate_resolved`、`family:extinct` |
| 人物 | `character:edited` |
| 宗教/文化 | `nation:religion_enforced`、`culture:catalog_changed`、`religion:catalog_changed` |
| 政府 | `government:offices_changed` |

### 8.3 外部采集器注入示例

```js
window.__fmsNarr = window.__fmsNarr || [];
const FE = window.host.frameEvents;
[
  'war2:declared', 'war2:settled', 'war2:capital_fallen',
  'province:captured', 'diplomacy:alliance_formed',
  'vassal:established', 'family:extinct'
].forEach((name) =>
  FE.on(name, (payload) => window.__fmsNarr.push({ name, payload, at: Date.now() }))
);
```

> ⚠️ 采集器挂在页面全局，**换图/刷新后丢失**，需在 `generationToken` 变化后重新注入。

---

## 9. host 顶层控制接口

`host` 是 `WebHost` 实例，公开成员 233 个（全量见附录 A）。下面是可用的控制类方法，按用途分组。

### 9.1 仿真时钟

| 方法 | 说明 |
|---|---|
| `startSim()` | 开始/继续仿真 |
| `pauseSim()` | 暂停 |
| `toggleSimPaused()` | 切换暂停 |
| `setSimSpeedIndex(index)` | 设置倍速档位（对应 UI 的 1×/2×/…） |
| `resumeAfterError()` | 模拟异常自动暂停后的恢复 |
| `pauseWhenEditing` / `setPauseWhenEditing(bool)` | 编辑时是否自动暂停 |
| `setEditToolPauseHold(bool)` / `setEditPanelPauseHold(bool)` | 编辑态暂停保持 |

> `host.sim.setPaused(bool)` / `host.sim.setSpeedIndex(i)` 是同一动作的网关写法。

### 9.2 存档与读档

| 方法 | 签名 | 说明 |
|---|---|---|
| `saveToSlot` | `(slot = "quick", options = {})` | 存到槽位（`saveStore`） |
| `loadFromSlot` | `(slot = "quick")` | 从槽位读取 |
| `saveToLibrary` | `(library, name, { overwrite = false } = {})` | 写入存档库（走 `fmsPlatform.saves`） |
| `saveMapToFile` | `()` | 导出地图文件（触发下载） |
| `loadSaveFile` | `(file, { coldStart = false, initialSave = false } = {})` | 载入 `.save` |
| `loadFmsFromFile` | `(file)` | 载入 `.fms` 地图 |
| `parseSaveInWorker` | `(…)` | 后台解析存档 |
| `collectSaveState` / `prepareSavedMap` / `applySaveState` | 内部管线 | 一般不用直接调 |
| `markUnsaved()` | 编辑后标记未保存 | 修改数据后可调，刷新"未保存"状态 |

### 9.3 地图生成与替换

| 方法 | 签名 | 说明 |
|---|---|---|
| `regenerate` | `(settings = {})` | 按生成设置重做世界 |
| `newBlankMap` | `(request = {})` | 新建空白图 |
| `clearMap` | `()` | 清空 |
| `generateHeightMap` | `()` | 生成高度场 |
| `applyGenerationSettings` | `(settings = {})` | 应用生成参数（种子/尺寸/侵蚀等） |
| `randomizeSeed` | `()` | 换随机种子 |
| `openMapEditor` | `(category = "height")` | 打开地图编辑器（`height` / `biome` / …） |
| `importGrayscaleHeight` | `(file, seaLevelGray)` | 导入灰度高度图 |
| `placeNfwContinentAt` | `(x, y, { height = 45, decay = 0.984 } = {})` | 放置 NFW 大陆 |
| `regenerateRivers` / `regenerateEcosystem` / `regenerateWaterways` | `()` | 单项重生成 |
| `regenerateStatesKeepingProvinces` | `()` | 保留边界、重生成国家 |
| `prepareWorldChange` / `initWorld` / `initializeWorldCandidate` | 内部管线 | — |

### 9.4 相机与视角

| 方法 | 签名 | 说明 |
|---|---|---|
| `getCamera()` | | 当前相机 `{ x, y, scale, … }` |
| `setCamera(partial = {})` | | 局部设置相机 |
| `centerCamera()` | | 回中 |
| `setCameraFollow(target)` | | 跟随目标（军队/国家等） |
| `setMapView(id)` | | 切换地图视图（`political` 等，列表见 `displayState.views`） |
| `setMapCoordinates(bounds)` | | 设置地图经纬范围 |
| `refreshGraticule()` / `setGraticuleVisible(bool)` | | 经纬网 |
| `armyAt(x, y)` / `navyAt(x, y)` / `tradeAt(x, y)` / `tradeRouteAt(x, y)` | | 屏幕/地图坐标拾取 |
| `openArmyAt(x, y)` / `openNavyAt(x, y)` / `openProvinceAt(x, y)` / `openTradeAt(x, y)` | | 打开对应详情面板 |

### 9.5 显示样式（纯画面，不改数据）

| 方法 | 说明 |
|---|---|
| `setOceanColor(color)` | 海洋底色 |
| `setPoliticalOverlay({ visible, opacity })` | 政治图层叠加 |
| `setHideBorders(bool)` / `setHideProvinceBorders(bool)` / `applyBorderVisibility()` | 边框显示 |
| `setMapBorderStyle(style)` / `setBorderShadow(...)` | 边框样式与阴影 |
| `setNationLabelStyle(...)` / `getNationLabelStyle()` / `setNationLabelsUserVisible(bool)` | 国名标注 |
| `setProvinceLabelsUserVisible(bool)` / `setDisplayNationFullNames(bool)` | 行省名 / 全称 |
| `setMapFont(...)` / `setMapFontOverrides(...)` / `setUiFontOverrides(...)` + 对应 `get*` | 字体 |
| `setMapOutline(...)` / `setMapOutlineOverrides(...)` + `get*` | 描边 |
| `setIconDisplayDistance(...)` / `setMapIconScale(...)` / `getIconDisplayState()` | 图标 |
| `setTerrainIconsVisible(bool)` / `setTerrainShade3d(...)` / `setContourLines(...)` | 地形表现 |
| `setShoreParams(...)` / `setRiverParams(...)` / `setLabelCurveStyle(...)` | 海岸/河流/曲线文字 |
| `setSeaRoutesVisible(bool)` / `setSeaRouteParams(...)` | 航线 |
| `setAttackArrowDisplay(bool)` / `setMapPresentationLayerVisible(...)` | 箭头 / 整层显示 |
| `setBaseMode(...)` / `setCoastErosion(...)` / `baseDesat(...)` | 底图模式与配色 |
| `setLanguage(language)` | 切换语言（会重建大部分标签） |

### 9.6 导出与静帧

```js
const canvas = await host.exportMapImage({
  size: 4096,          // 输出边长
  download: false,     // true 则直接触发下载
  filename: null,
  includeFrame: true,  // 是否带外框装饰
  hiddenUiNames: null,
  asCanvas: true,      // true 返回 canvas，否则 blob
});
```

其他：`renderStaticMap()`（重绘静态底图）、`updateStaticFrame()`、`updateStaticStats()`。

### 9.7 编辑器外壳

- `host.editor` → `MapEditor` 实例（写入入口，见第 10 章）
- `host.openMapEditor(category)`、`host.setEditorShowsAllProvinces(bool)`、`host.beginRasterPreview(...)`、`host.previewOwnerEdit(...)`、`host.applyProvinceOwnerEdit(...)`
- `host.assignUnassignedLandProvinces(...)`、`host.getUnassignedLandSummary()`、`host.getUnassignedLandDisplay()`、`host.setUnassignedLandOutlineVisible(bool)`
- `host.setNotificationsEnabled(bool)`（右上角通知）、`host.reportStatus(...)`、`host.showLoading()/hideLoading()`

---

## 10. host.editor 写入网关

**所有会改动世界状态的操作都从这里进**：`host.editor.editObject(intent)`。

### 10.1 方法表

| 方法 | 签名 | 说明 |
|---|---|---|
| `editObject` | `(intent)` | 通用入口，`intent.type` 必填 |
| `editMetadata` | `(intent, patch, expected, historyType)` | 元数据编辑底层实现 |
| `editNationMetadata` | `(nationId, patch, expected)` | 国家资料（快捷） |
| `editProvinceMetadata` | `(provinceId, patch, expected, context)` | 行省资料（快捷） |
| `editDistrict` | `(intent)` | 区划（等同 `editObject`） |
| `editAllianceMetadata` | `(allianceId, memberId, patch, expected)` | 同盟资料 |
| `replayObject` | `(direction)` | 撤销/重放历史条目 |
| `undo()` / `redo()` | | 编辑器撤销栈 |
| `beginEditSession()` / `endEditSession()` | | 进入/退出编辑会话（UI 面板会用，脚本可不调） |
| `setTool(tool)` / `setCategory(id)` | | 选择工具类别（与鼠标交互相关） |
| `setTargetOwnerId` / `setTargetNationId` / `setTargetDistrictId` / `setDistributionTarget(kind, id)` / `setBrushRadius(r)` / `setTargetHeight(v)` / `setTargetBiome(v)` | | 工具目标与笔刷 |
| `applyToolAt(x, y)` / `commitStroke()` / `applyRasterPatch(...)` / `applyHeightChanges(...)` | | 手动笔刷流程 |
| `createProvinceAt(x, y)` / `deleteOwner(type, nationId, expectedProvinceIds)` / `deleteWasteland(nationId, expectedProvinceIds)` / `mergeProvinceInto(...)` | | 行省拓扑 |
| `commitFamilyStroke(stroke)` / `commitDistributionStroke(stroke)` / `commitDistrictStroke(stroke)` | | 批量涂抹 |

### 10.2 调用约束与返回

```js
const r = await host.editor.editObject({ type: 'nation_action', action: 'ceasefire', nationId: 3, targetId: 7 });
// 成功：{ ok: true, changed: true, action, nationId, targetId, notice: null, historyType: '...' }
// 被拒：{ ok: true, changed: false, notice: { k: 'Action_NotAtWar', args: [...] } }
// 失败：{ ok: false, error: '国家不存在、已消亡或不是普通国家，请重新选择' }
```

- **会抛异常**的情况：`host._mapJobRunning === true`（正在生成/加载地图）、`metadataPending` 未清（上一条还在写）、`activeStroke` 未提交。
- **`expected` 乐观锁**：元数据类 intent 的 `expected` 必须是写之前读到的字段快照，不一致会报 `资料已发生变化，请重新载入后再修改`。可以省略，但被外部改动时可能覆盖。
- 写完建议调 `host.markUnsaved()`，并让 UI 走 `host.frameEvents` 刷新。
- `notice` 是拒绝原因键（见 11.3），`notice: null` 表示动作顺利执行。

### 10.3 intent 总表（共 115 种）

#### 国家 / 荒地（11）

| type | 参数 | 说明 |
|---|---|---|
| `nation_metadata_edit` | `{ nationId, patch, expected }` | 改名、颜色、国运（`destiny`）等，字段见 11.1 |
| `wasteland_metadata_edit` | `{ nationId, patch, expected }` | 荒地资料 |
| `nation_create_edit` | `{ name, color, language, provinceIds, capitalProvinceId, politicalSystem, cultureName, stateReligionId, ethnicAttribute }` | 新建国家 |
| `wasteland_create_edit` | `{ name, color, language, provinceIds }` | 新建荒地 |
| `nation_delete_edit` | `args`（含 `nationId`/`expected`） | 删除国家 |
| `wasteland_delete_edit` | `args` | 删除荒地 |
| `nation_action` | `{ action, nationId, targetId?, provinceId?, characterId?, count?, unitKey? }` | **最常用**，见第 11 章 |
| `nation_color_set` | `{ nationId, color }` | 只改配色（不影响存档色） |
| `nation_sim_set` | `{ nationId, patch }` | 直接写国家仿真字段（人口/金币/兵力等） |
| `nation_found` | intent | 内部建国流程 |
| `register_nation` | `{ nation }` | 内部注册，慎用 |

#### 行省（12）

| type | 参数 | 说明 |
|---|---|---|
| `province_metadata_edit` | `{ provinceId, patch, expected, context }` | 名称、城市、首都标记，字段见 11.2 |
| `province_capture` | `{ provinceId, nationId }` | 行省易主（`expand` / 战争内部用） |
| `province_owner_edit` | intent | 地图编辑器涂色 |
| `province_hp_change` | `{ provinceId, delta }` | 城防增减 |
| `province_retire` | `{ provinceId }` | 退役行省 |
| `province_restore` | `{ provinceId }` | 恢复行省 |
| `province_sim_set` | `{ provinceId, patch }` | 直接写仿真字段（人口/城防等） |
| `province_core_memory_set` | `{ provinceId, memory }` | 核心记忆 |
| `province_religion_set` | `{ provinceId, distribution }` | 宗教分布 |
| `province_pop_deduct` | `{ provinceId, amount }` | 扣人口 |
| `province_culture_rename_edit` | `{ … }` | 按文化批量改名 |
| `province_names_restore_edit` | `{ target, expected }` | 恢复旧名 |

#### 区划（8）

| type | 参数 | 说明 |
|---|---|---|
| `district_create_edit` | `{ name, language, color }` | 新建区划 |
| `district_metadata_edit` | `{ districtId, patch, expected }` | 区划资料 |
| `district_membership_edit` | `{ districtId, provinceIds }` | 分配成员行省 |
| `district_delete_edit` | `{ districtId, expected }` | 删除 |
| `district_restore_edit` | `{ target, expected, all }` | 恢复 |
| `district_regenerate_edit` | `{ expected, language, languages, districtWords }` | 自动重新划区 |
| `district_stats_edit` | `{ districtId \| provinceId, kind, values, expected }` | 批量人口/城防（`kind` = `population` / `defense`） |
| `district_stats_restore_edit` | `{ districtId, provinceId, kind, target, expected }` | 数值回滚 |

#### 文化 / 宗教 / 目录 / 译名（13）

| type | 参数 | 说明 |
|---|---|---|
| `distribution_paint_edit` | `{ kind, targetId, provinceIds }` | 涂抹文化/宗教分布（`kind` = `culture` / `religion`） |
| `distribution_restore_edit` | `{ kind, target, expected }` | 分布回滚 |
| `religion_holy_edit` | `{ religionId, provinceId, expected }` | 设圣地 |
| `nation_religion_enforce` | `{ beneficiaryStateId, targetStateId }` | 向目标国推行国教 |
| `catalog_create_edit` | `{ kind, name, colorHex, language }` | 新建目录对象（文化/宗教/…） |
| `catalog_add_template_edit` | `{ kind, objectId }` | 添加为模板 |
| `catalog_add_personal_edit` | `{ template }` | 添加个人模板 |
| `catalog_delete_edit` | `{ kind, objectId, replacementId, expected }` | 删除并指定替代 |
| `catalog_restore_edit` | `{ kind, objectId, target, expected }` | 恢复 |
| `culture_catalog_edit` | `{ command }` | 文化目录批量命令 |
| `religion_catalog_edit` | `{ command }` | 宗教目录批量命令 |
| `name_translations_edit` | `{ nations, provinces }` | 译名表 |
| `name_translations_restore_edit` | `{ target, expected }` | 译名回滚 |

#### 家族 / 人物 / 官职（13）

| type | 参数 | 说明 |
|---|---|---|
| `family_create_edit` | `{ nationId, surname, cultureName, religionId }` | 新建家族 |
| `family_metadata_edit` | `{ objectId, stateId, patch, expected }` | 家族资料 |
| `family_delete_edit` | `{ objectId, stateId, expected }` | 删除家族 |
| `family_territory_edit` | `{ nationId, familyId, provinceIds }` | 家族领地涂抹 |
| `family_rebellion_edit` | `{ objectId, stateId, expected }` | 煽动家族叛乱 |
| `family_tree_action` | intent（含 `action`） | 家族树操作 |
| `character_metadata_edit` | `{ objectId, context, patch, expected }` | 人物资料 |
| `government_office_edit` | `{ command }` | 官职任免批量命令 |
| `family_create_restore_edit` | `{ objectId, target, expected }` | 回滚新建 |
| `family_delete_restore_edit` | `{ objectId, target, expected }` | 回滚删除 |
| `family_territory_restore_edit` | `{ objectId, target, expected }` | 回滚领地 |
| `family_restore_edit` | `{ objectId, target, expected }` | 回滚资料 |
| `character_restore_edit` | `{ objectId, target, expected }` | 回滚人物 |

#### 联盟（1）

| type | 参数 | 说明 |
|---|---|---|
| `alliance_metadata_edit` | `{ allianceId, memberId, patch, expected }` | 同盟名称/颜色/成员 |

#### 地图 / 气候 / 河流（9）

| type | 参数 | 说明 |
|---|---|---|
| `climate_regenerate` | `{ climate, expected }` | 重算气候 |
| `biome_regenerate` | `{ climate, biomeByCell, sources, expected }` | 重算生态 |
| `biome_cells_edit` | `{ cells, biomes, provinceIds }` | 直接改单元格生态 |
| `waterways_regenerate` | `{ kind, sources, expected }` | 重算水系 |
| `river_regenerate` | `{ sources, expected }` | 重算河网 |
| `river_edit` | `{ objectId, points, expected }` | 改河道点 |
| `river_restore_edit` | `{ objectId, target, expected }` | 河网回滚 |
| `river_lifecycle` | `{ action, x, y, span, expected }` | 河流生灭（改道/断流） |
| `river_lifecycle_restore` | `{ target, expected, objectId }` | 生命史回滚 |

#### 日历 / 全局（5）

| type | 参数 | 说明 |
|---|---|---|
| `calendar_edit` | `{ patch, expected }` | 改历法（纪元、起点等） |
| `calendar_restore_edit` | `{ target, expected }` | 回滚 |
| `global_options_edit` | `{ patch, expected }` | 全局开关（如附庸系统等） |
| `global_options_restore_edit` | `{ target, expected }` | 回滚 |
| `global_command_execute` | `{ action, expected }` | 全局命令，见 11.4 |

#### 地图标注（4）

| type | 参数 | 说明 |
|---|---|---|
| `custom_image_edit` | `{ action, objectId, patch, expected, asset, sourceId }` | 贴图标注增删改 |
| `custom_image_restore_edit` | `{ objectId, target, expected, assets }` | 回滚 |
| `custom_label_edit` | `{ action, objectId, patch, expected }` | 文字标注 |
| `custom_label_restore_edit` | `{ objectId, target, expected }` | 回滚 |

#### 陆军（17）

| type | 参数 | 说明 |
|---|---|---|
| `spawn_army` | intent（`nationId`/`provinceId`/`unitKey`/`count` 等） | 生成军队（底层） |
| `set_army_path` | `{ armyId, path, departDelay }` | 设定行军路径 |
| `set_army_waypoints` | `{ armyId, waypoints, forHop }` | 多段路点 |
| `army_attack_order` | `{ armyId, targetPid }` | 进攻某行省 |
| `army_set_attack_target` | `{ armyId, targetPid, halt }` | 指定攻击目标 |
| `army_engage` | `{ armyId, armyType }` | 进入交战 |
| `army_disengage` | `{ armyId }` | 脱离交战 |
| `army_idle_order` | `{ armyId, targetPid, route }` | 驻防/巡逻 |
| `army_reset_idle_station` | `{ armyId }` | 重置驻地 |
| `army_player_order` | `{ armyId, targetPid, x, y, hold }` | 玩家指令（对应 `playerOrderPid`） |
| `move_army` | `{ armyId, x, y, waypointIndex }` | 移动坐标 |
| `arrive_province` | `{ armyId, provinceId, x, y }` | 到达结算 |
| `begin_next_hop` | `{ armyId }` | 进入下一跳 |
| `set_army_state` | `{ armyId, state, halt }` | 改状态 |
| `set_army_type` | `{ armyId, armyType }` | 改兵种 |
| `damage_army` | `{ armyId, amount, byArmyId, statAmount, navalAttack, v2WarId }` | 造成伤害 |
| `disband_army` | `{ armyId, reason }` | 解散 |

#### 海军 / 商船（12）

| type | 参数 | 说明 |
|---|---|---|
| `navy_spawn` | intent | 生成舰队 |
| `navy_disband` | `{ navyId, reason }` | 解散 |
| `navy_sink_start` | `{ navyId, reason }` | 开始沉没 |
| `damage_navy` | `{ navyId, amount, byNavyId, byNationId, seaProvinceId }` | 伤害 |
| `navy_runtime_set` | `{ navyId, patch }` | 运行时字段 |
| `naval_build_queue_set` | `{ nationId, queueCount, currentMonthsRemaining }` | 造船队列 |
| `naval_port_occupation_set` | `{ portProvinceId, occupierStateId, occupationValue, reason }` | 港口占领进度 |
| `merchant_ship_spawn` | `{ ship }` | 生成商船 |
| `merchant_ship_disband` | `{ homePortProvinceId, reason }` | 解散商船 |
| `damage_merchant_ship` | `{ homePortProvinceId, amount, byNavyIds, byNationIds, seaProvinceId }` | 商船伤害 |
| `merchant_ship_runtime_set` | `{ homePortProvinceId, patch }` | 商船运行时 |
| `merchant_rebuild_cooldown_clear` | `{ homePortProvinceId }` | 清除重建冷却 |

#### 经济 / 紧急动员（5）

| type | 参数 | 说明 |
|---|---|---|
| `nation_gold_delta` | `{ nationId, amount }` | 金币增减（可负） |
| `nation_spend_gold` | `{ nationId, amount }` | 扣钱（不足则失败） |
| `nation_gold_transfer` | `{ fromNationId, toNationId, amount, reason }` | 转账 |
| `emergency_mobilize_stamp` | `{ nationId, monthIndex, recordRecent }` | 紧急动员标记 |
| `emergency_recent_clear` | `{ nationId, phase, dayKey }` | 清除动员冷却 |

#### 外交（6）

| type | 参数 | 说明 |
|---|---|---|
| `diplomacy_declare_war` | `{ from, to, attackers, defenders, sourceWarId, silent }` | 宣战（底层，含多国参战） |
| `diplomacy_sign_truce` | `{ a, b, until, at, silent }` | 停战 |
| `diplomacy_sign_war_truces` | `{ sourceWarId, truces, at, silent }` | 一场战争多方停战 |
| `diplomacy_relation_change` | `{ a, b, delta, value }` | 关系值 |
| `diplomacy_add_treaty` | intent | 加条约 |
| `diplomacy_remove_treaty` | `{ treatyType, a, b }` | 去条约 |

> 日常"宣战/停战/结盟/收附庸"建议走 `nation_action`（自带前置校验和提示），`diplomacy_*` 是底层直写。

---

## 11. host.editor 的可控对象细节

### 11.1 国家可编辑字段（`nation_metadata_edit` 的 `patch` 白名单）

```
name, translatedNames, color, cultureName, politicalSystem,
militaryProfileBinding, traits, isUseCustomNaming,
customFullNameFormatTranslations, customDescription,
stateReligionId, ethnicAttribute, isAutoDiplomacy, destiny
```

- `destiny` 即**国运**，腐化玩法靠它（阈值：≥89 政治清明 / ≥69 轻度 / ≥49 中度 / <49 严重）。
- 荒地（`wasteland_metadata_edit`）只允许：`name, translatedNames, color, visualOwnerColorEnabled`。
- 写 `patch` 时若同时给 `expected: { destiny: 旧值 }`，会在旧值不匹配时报"资料已发生变化"。

### 11.2 行省可编辑字段（`province_metadata_edit` 的 `patch`）

```
name, translatedNames, cityCenter, cityTypeOverride,
capitalProvinceId, districtCenterProvinceId, customDescription
```

- `capitalProvinceId` 只能指向本国省份；海域和已退役行省不可编辑。
- 名称限 1–200 字，禁止 `<` `>` 与控制字符。

### 11.3 `nation_action` 全 17 个动作

```js
await host.editor.editObject({
  type: 'nation_action',
  action: 'place-army',
  nationId: 3,
  provinceId: 42,
  count: 2,
  unitKey: 'infantry',
});
```

| action | 额外参数 | 说明 |
|---|---|---|
| `declare-war` | `targetId` | 向目标宣战 |
| `ceasefire` | `targetId` | 与目标停战 |
| `alliance` | `targetId` | 结盟 |
| `vassalize` | `targetId` | 收为附庸 |
| `release-vassal` | `targetId` | 解除附庸 |
| `annex` | `targetId` | 吞并 |
| `trade-agreement` | `targetId` | 签贸易协定 |
| `cancel-trade` | `targetId` | 废除贸易 |
| `expand` | `provinceId` | 扩张到某行省（自动易主，驱逐敌军） |
| `place-army` | `provinceId`、`count`（≤1000）、`unitKey` | 在本国行省放军队 |
| `exit-alliance` | — | 退出同盟 |
| `dissolve-alliance` | — | 解散同盟 |
| `independence` | — | 宣布独立 |
| `incite-rebellion` | — | 煽动叛乱（作用于本国/邻国） |
| `civil-war` | — | 引发内战 |
| `regenerate-families` | — | 重生成家族 |
| `appoint-leader` | `characterId` | 任命领袖（候选人来自 `leaderCandidates`） |

**拒绝原因键**（`notice.k`）：

| 键 | 含义 |
|---|---|
| `Action_SystemNotReady` | 游戏尚未就绪（`ctx` 为空） |
| `Action_TargetInvalid` | 目标不符合条件 |
| `Action_TargetUnconquerable` | 目标不可征服（特殊/荒地） |
| `Action_AlreadyAtWar` / `Action_NotAtWar` | 战争状态不符 |
| `Action_AlreadyAllied` / `Action_NotInAlliance` | 同盟状态不符 |
| `Action_TargetAlreadyVassal` / `Action_TargetNotOwnVassal` | 附庸关系不符 |
| `Action_NoProvinces` | 该势力没有可操作省份 |
| `Action_PickLand` | 需要陆地省份 |
| `Action_PickOtherState` | 需要选其他国家 |
| `Action_UnitUnavailable` | 兵种不可用 |
| `Action_LeaderCandidateInvalid` / `Action_AlreadyLeader` | 领袖任命 |
| `Action_RebellionFailed` / `Action_CivilWarOngoing` | 叛乱 / 内战 |
| `Trade_SystemOff` / `Trade_BlockAtWar` / `Trade_BlockAlready` / `Trade_BlockUnreachable` / `Trade_BlockCooldown` / `Trade_BlockNoAgreement` / `Trade_BlockVassalLink` … | 贸易约束 |
| `CivilWarNotEnoughFamilies` / `CivilWarFamilyNoTerritory` … | 内战家族条件 |

### 11.4 全局命令（`global_command_execute`，3 个）

| action | 说明 |
|---|---|
| `end-wars` | 结束当前全部战争 |
| `end-alliances` | 解散当前全部同盟 |
| `clear-history` | 清空历史/家族/人物档案（危险） |

需先取 `host.sim.query('globalCommand', { action })` 的快照作为 `expected`，否则会报"战局、联盟或模拟时间已变化，请重新确认"。

### 11.5 一次完整写入的推荐流程

```js
// ① 读现状（拿 fields + expected）
const ed = await host.sim.query('nationEditor', { nationId: 3 });
const before = ed.fields.destiny;

// ② 写
const r = await host.editor.editObject({
  type: 'nation_metadata_edit',
  nationId: 3,
  patch: { destiny: 60 },
  expected: { destiny: before },
});

// ③ 处理结果
if (!r.ok) throw new Error(r.error);
if (r.changed) host.markUnsaved();
```

---

## 12. `window.fmsPlatform` 本机原生能力

由 `preload.cjs` 经 `contextBridge` 暴露（IPC 转发到 Electron 主进程）。

| 方法 | 说明 |
|---|---|
| `kind` / `packaged` | 运行形态（`electron`）/ 是否打包 |
| `systemInfo()` | 系统信息 |
| `quit()` | 退出游戏 |
| `listMods()` / `mods.scanIssues()` / `mods.create(...)` | Mod 管理 |
| `openWorkshop(id?)` | 打开工坊 |
| `translate(text, to)` | 翻译代理 |
| `workshop.list()` / `cover(id)` / `subscribe(id)` / `unsubscribe(id)` / `download(id)` | 创意工坊 |
| `workshop.readMap(...)` / `readMilitaryPackage(...)` / `militaryPackages()` | 工坊地图与军力包 |
| `workshop.openFolder(...)` / `openContentFolder()` / `upload(...)` / `onUploadProgress(cb)` | 工坊内容上传 |
| `nfwLocalMods.status()` / `choose()` / `clear()` | 本地 Mod |
| `nfwPacks.chooseExportDir(...)` / `writeFolder(...)` / `importFolder(...)` | 整合包导入导出 |
| `saves.list()` | 列出本机存档 `[{ name, savedAt, byteLength, meta: { savedAt, seed, gameDate, thumbnail }, error }]` |
| `saves.read(name)` | `{ name, bytes }` |
| `saves.write(name, data, meta?)` | 写入 |
| `saves.remove(name)` | 删除 |
| `saves.openFolder()` / `saves.reveal(name)` | 打开目录 |
| `legacySaves.list()` / `read(name)` / `reveal(name)` | 旧版存档 |
| `readLegacyConfig()` | 旧版配置 |
| `legacyGame.available()` / `launch()` | 旧版游戏 |
| `wallpaper.status()` / `enter(scene?)` / `exit()` / `setInteractive(bool)` / `onChange(cb)` | 壁纸模式 |

**加载存档**：

```js
const r = await window.fmsPlatform.saves.read(name);
const file = new File([r.bytes], r.name);
if (/\.save$/i.test(file.name)) await window.host.loadSaveFile(file);
else await window.host.loadFmsFromFile(file);
```

**守卫**：`window.host._mapJobRunning === true` 时游戏拒绝加载，需等待。换世界后 `window.host.generationToken` 会变化。

---

## 13. Rust 侧可直接用的片段

```js
// 只读：国名 + 省份数
const ds = host.getDisplayState();
ds.nations.filter(n => n.active).map(n => [n.name, (n.provinceIds || []).length]);

// 只读：战争关系（无需读 world）
const insp = await host.sim.query('inspector', {});
insp.wars.filter(w => !w.isInternalWar);

// 写入：放 2 支军队
await host.editor.editObject({
  type: 'nation_action', action: 'place-army',
  nationId: 3, provinceId: 42, count: 2,
});

// 写入：降低腐败一档
const ed = await host.sim.query('nationEditor', { nationId: 3 });
await host.editor.editObject({
  type: 'nation_metadata_edit', nationId: 3,
  patch: { destiny: 69 }, expected: { destiny: ed.fields.destiny },
});

// 控制：暂停 + 2 倍速 + 聚焦某国首都
host.pauseSim();
host.setSimSpeedIndex(1);
host.setCamera({ x: 1000, y: 800, scale: 4 });
```

---

## 14. 限制与风险

1. **无版本契约**：全部为内部实现，游戏更新可能变更（2026-11-24 版本实测结构如上）。
2. **worker 模式下 `host.world` 为空**，只能用 `sim` / `data` / `getRenderFrame()`。
3. **写操作有全局互斥**：`_mapJobRunning`（生成/加载地图）与 `metadataPending`（上一次写入）期间 `editObject` 直接抛异常，需要重试/排队。
4. **`expected` 乐观锁**：省略可写，但并发改动会被覆盖。
5. **`dispatch` 不做校验**：批量直写没有 `ok/changed/notice`，出错也不会回滚。
6. **`frameEvents` 逐帧 flush**：回调最多延迟一帧，批量事件可能一次到达多条。
7. **`historyTimeline` 是异步 RPC**，默认上限 800 条，建议轮询 ≥5 秒。
8. **高频事件噪音大**（`province:captured`、`army:moved`），解说应置 `important` 门槛。
9. **注入的采集器随页面刷新丢失**，`generationToken` 变化后需重注入。
10. **所有查询跑在游戏主线程**，调用过密会影响帧率。

---

## 15. 待实测清单

以下为静态分析未能完全确认，需游戏运行后一条 CDP 验证：

- [ ] `getDisplayState().nationsById` 条目的完整字段（是否含兵力、人口）
- [ ] `getDisplayState().provinces` 条目的完整字段（是否含人口、产值）
- [ ] `simState` 是否含 `speedIndex` 之外的额外字段
- [ ] `historyTimeline` 中 `marks` / `details` 的实际结构
- [ ] `spawn_army` / `navy_spawn` / `merchant_ship_spawn` 的完整 intent 字段（只确认了部分）
- [ ] `family_tree_action` / `catalog_*_edit` / `government_office_edit` 的 `command` 结构
- [ ] `character_metadata_edit` 的 `patch` 白名单
- [ ] `global_options_edit` 的 `patch` 白名单
- [ ] `district_stats_edit` 的 `values` 在 `kind: "population"` 下的整数约束
- [ ] 各 `*_regenerate` 的 `sources` / `expected` 结构

---

## 附录 A：`window.host`（WebHost）公开成员全量 233

```
markUnsaved, startSim, pauseSim, toggleSimPaused, pauseWhenEditing, setPauseWhenEditing,
setEditToolPauseHold, setEditPanelPauseHold, resumeAfterError, applyRasterEditCommand,
afterRasterEditApplied, randomProvinceNames, acceptCreatedProvince, setNotificationsEnabled,
clearWorldPresentation, saveToSlot, saveToLibrary, captureSaveThumbnail, loadFromSlot,
setSimSpeedIndex, ensureBackendHandoff, getMapAnnotations, getRenderFrame, invalidateRenderFrame,
displayTranslations, getDisplayState, getDisplayCatalogs, acceptDisplayState, setStrokePreview,
clearStrokePreview, getSimState, setFamilyDistributionView, isFamilyDistributionView,
regionBorderMapView, startArmyBenchmark, stopArmyBenchmark, resetArmyBenchmark, createMapSystem,
bindWorldEvents, handleTreatyChanged, recolorCurrentViewFull, queueNationsUpdated,
clearPendingNationsUpdate, handleNationsUpdated, enqueueTileBakes, drainPendingTileBakes,
invalidateModDisplay, flushOwnershipChanges, markNationLabelsDirty, nationLabelCenter,
drainNationLabelLayout, flushNationLabelLayout, currentMapView, setNationLabelStyle,
getNationLabelStyle, setMapFontOverrides, setMapFont, getMapFontOverrides, getMapFontStack,
setMapOutlineOverrides, setMapOutline, getMapOutlineOverrides, getMapOutline, setUiFontOverrides,
getUiFontOverrides, getUiFontStack, setNationLabelsUserVisible, setAttackArrowDisplay,
setMapPresentationLayerVisible, setProvinceLabelsUserVisible, setIconDisplayDistance,
getIconDisplayState, setMapIconScale, setMapBorderStyle, buildViewCtx, currentViewColoring,
pushFillPalette, pushBorderPalette, promptUnassignedLand, setUnassignedLandOutlineVisible,
syncUnassignedLandOverlay, assignUnassignedLandProvinces, getUnassignedLandSummary,
getUnassignedLandDisplay, setEditorShowsAllProvinces, setMapView, applyCurrentViewColoring,
handleGenerationProgress, showLoading, hideLoading, reportStatus, runMapJob, bootInitialMap,
chooseFirstRunLanguage, prepareWorldChange, installLocalModScripts, excludeMods, onModStatus,
notifyModStatus, initializeWorldCandidate, initWorld, scheduleInitialBorderGradientReensure,
renderStaticMap, bakeAllTilesParallel, refreshBorderGradient, setBorderShadow, setTerrainShade3d,
setContourLines, setShoreParams, setRiverParams, scheduleBorderGradientRefreshAfterFrame,
patchBorderGradientForProvinces, refreshProvinceLabelsIfHiddenSetChanged, refreshProvinceLabels,
refreshNationLabels, setLabelCurveStyle, getLabelCurveStyle, setDisplayNationFullNames,
exportMapImage, refreshDistrictLabels, setLanguage, refreshSeaRoutes, seaRouteLineWidth,
setSeaRouteParams, setSeaRoutesVisible, setTerrainIconsVisible, scheduleTerrainIconRefresh,
refreshTerrainIcons, terrainIconHeightSource, setMapLookStyle, getMapLookStyle,
getTerrainIconStats, refreshRivers, scheduleDisplayLandMaskRefresh, flushDisplayLandMaskRefresh,
refreshDisplayLandMask, upsertTilePatches, resetRasterWorkerMap, regenerate, loadSaveFile,
parseSaveInWorker, regenerateRivers, regenerateEcosystem, regenerateWaterways,
captureOldGeography, markGeographyMatchesHeight, markGeographyAfterSystemWrite,
geographyHeightChanges, recomputeFromPaintedHeight, regenerateStatesKeepingProvinces, clearMap,
generateHeightMap, newBlankMap, openMapEditor, importGrayscaleHeight, placeNfwContinentAt,
formatPaintedHeightRecomputeStatus, resetEditorAfterTopologyRecompute, applyGenerationSettings,
syncGenerationSettingsUI, clampInt, clampNumber, randomizeSeed, setHideBorders,
setHideProvinceBorders, applyBorderVisibility, setBaseMode, setCoastErosion, setPoliticalOverlay,
hasTerrainBase, hasTerrainData, terrainDownsample, buildTerrain, rebakeBiomes, baseDesat,
bakeTerrainRefinement, startTerrainRefinement, prepareCandidateTerrain, discardPreparedTerrain,
scheduleTerrainRefinement, prewarmGenerationTerrainRefinement, applyTerrainRefinement,
cancelTerrainRefinement, erodeTerrainOnce, setGenerationErosionOption, scheduleReliefErosion,
biomeFieldParams, setBiomeEditView, setHeightDataView, syncBiomeCells, restoreBiomeCells,
onBiomePaintStroke, onBiomePaintHistory, schedulePaintTerrainRefresh, flushPaintTerrainRefresh,
applyViewMode, updateStaticFrame, togglePerfDashboard, updateStaticStats, applyProvinceOwnerEdit,
collectSaveState, ensurePaintStoreForSave, saveMapToFile, loadFmsFromFile, decodeSaveForLoad,
prepareSavedMap, applySaveState, renderEditedMap, handleEditorMapChanges, beginRasterPreview,
previewOwnerEdit, getCamera, getMinScale, armyAt, openProvinceAt, navyAt, openNavyAt, openArmyAt,
tradeAt, openTradeAt, tradeRouteAt, openTradeRouteAt, setCameraFollow, setCamera, updateMapFrame,
refreshGraticule, setMapCoordinates, setGraticuleVisible, centerCamera, recenterCameraIfPending,
setOceanColor
```

核心子对象：`host.sim`（网关）、`host.editor`（MapEditor）、`host.data`（语义模型）、`host.frameEvents`（事件）、`host.map`（地图数据，worker 模式下部分可用）。

---

## 附录 B：`host.editor`（MapEditor）公开成员 121

```
beginColorSession, pushHistory, refreshSelection, refreshBrush, clearBrushOverlay, clearOverlay,
emitState, beginEditSession, setEditorWindowShown, endEditSession, whenEditUnlocked, setCategory,
modifiesMap, setTool, useSelectedProvinceAsTarget, ownerTargetId, ownerDrafts, setTargetOwnerId,
nationTargetOf, setTargetNationId, setTargetDistrictId, setDistributionTarget, setBrushRadius,
setBlockSeaProvincePaint, setTargetHeight, setTargetBiome, usesBrush, paintsBiome, handlePointerHover,
handleClick, handlePointerDown, handlePointerMove, handlePointerUp, selectProvinceAt,
clearMapSelection, pickOwnerAt, pickProvinceAt, pickDistrictAt, pickDistributionAt, setReligionHoly,
applyToolAt, sweepStrokePoints, sweepBrush, setProvinceOwnerForStroke, paintProvincePixelsForStroke,
raiseSeaPixels, mergeProvinceInto, stampSeaDepth, stampBiomePaint, commitStroke,
applyGeneratedHeightField, submergeLandProvinces, assignUnassignedLand, refreshUnassignedLand,
paintUnassignedLandManually, applyEmergence, undo, redo, mapReplayAllowed, collectStrokeSim,
provinceOwnerOf, ownerOf, commitNationDraft, deleteWasteland, deleteOwner,
collectCreateProvincePixels, refreshCreateProvincePreview, commitCreateProvinceStroke,
createProvinceAt, editAllianceMetadata, editNationMetadata, editDistrict, editObject,
commitFamilyStroke, commitDistributionStroke, commitDistrictStroke, replayObject, editProvinceMetadata,
moveProvinceCenter, editMetadata, replayMetadata, applyRasterPatch, applyHeightChanges,
createHistoryEntry, getRasterDirtyRect, requestNfwPlaceContinent
```

---

## 16. 变更记录

| 日期 | 说明 |
|---|---|
| 2026-12-04 | 初版：基于 `app.asar` 静态逆向整理（只读接口） |
| 2026-12-05 | 补齐全部控制接口：`host.editor` 115 种 intent、11 节动作表、可编辑字段白名单、全局命令、`sim.dispatch`、`fmsPlatform` 全量、WebHost/MapEditor 成员附录 |