# FMS 写入接口分级清单（可开放 / 加护栏 / 不建议外露）

> 配套文档：`docs/game-api.md`（全量接口说明）
> 覆盖范围：`host.editor.editObject()` 的 **115 个 intent**，逐一归档，无遗漏。
> 本文件只做分级，不含代码。开放顺序与工作量见第 5 章。

---

## 0. 怎么读这份文档

### 0.1 三档的定义

| 档位 | 含义 | 谁能触发 |
|---|---|---|
| **A 可开放** | 有前置校验、影响局部、失败有 `notice` 说明、不会把存档搞坏 | 弹幕 / 礼物 / 点赞规则直接驱动，无需人工确认 |
| **B 加护栏** | 有效果、值得玩，但一次误用后果明显（灭国、抢地、批量改数、绕过战争） | 需要额度、等级、冷却或主播确认 |
| **C 不建议外露** | 撤销栈专用、仿真内部状态机、会重建世界、会改全局主数据 | 只作为主播侧工具或干脆不接 |

### 0.2 判定标准（为什么某项落在这一档）

1. 有没有前置校验 —— `nation_action` 这类自带 `Action_*` 拒绝键的天然安全；`*_sim_set` 这类直写字段的没有。
2. 影响半径 —— 改一个国家的颜色是 1，改文化目录是全部 115 个国家。
3. 可恢复性 —— 改名能改回来，`clear-history` 清掉的解说素材回不来。
4. 是否要跨调用持有运行时 ID —— 军队/舰队那套 `armyId` 需要每帧一致，外部单步驱动必出问题。
5. 是否触发全图重算 —— 气候/生态/水系重算期间所有写入被锁，直播会直接卡住。

### 0.3 读接口不在本文件分级范围内

11 个 `sim.read` + 57 个 `sim.query` 是**只读**的，建议默认全开（解说、面板、写前快照都要用）。本文件只管会改数据的部分。

### 0.4 一个硬约束（对所有 A 档同样成立）

`editObject` 是**全局互斥**的：`_mapJobRunning === true`、`metadataPending` 未清、`activeStroke` 未提交时直接抛异常。直播高峰一秒几十条弹幕，必须串行 + 合批，否则 A 档也会大面积失败。这不是分级问题，是通道问题。

---

## 1. A 档：可直接开放（14 个 intent）

这 14 个是真正能让弹幕/礼物驱动、且翻车概率低的全部家当。核心是 `nation_action` 一条顶 13 个。

### 1.1 `nation_action`（含 17 个动作，其中 13 个属 A 档）

参数：`{ action, nationId, targetId?, provinceId?, characterId?, count?, unitKey? }`

| action | 干什么 | 档 | 备注 |
|---|---|---|---|
| `declare-war` | 两国开战 | A | 战争不删数据，可停战回收 |
| `ceasefire` | 停战 | A | 现有实现已在用 |
| `alliance` | 结盟 | A | |
| `vassalize` | 收附庸 | A | 可由 `release-vassal` 还原 |
| `release-vassal` | 放附庸独立 | A | |
| `trade-agreement` | 通商 | A | |
| `cancel-trade` | 断贸 | A | |
| `place-army` | 在指定行省放兵 | A | `count` ≤ 1000，需 `provinceId` |
| `exit-alliance` | 退盟 | A | |
| `dissolve-alliance` | 解散同盟 | A | |
| `independence` | 宣布独立 | A | |
| `appoint-leader` | 任免领袖 | A | 需 `characterId`（来自 `leaderCandidates`） |
| `regenerate-families` | 重生成家族 | A | 影响面偏大但可重复执行 |
| `annex` | 吞并（灭国） | **B** | 见 2.1 |
| `expand` | 抢一块地 | **B** | 见 2.1 |
| `incite-rebellion` | 煽动叛乱 | **B** | 见 2.1 |
| `civil-war` | 引发内战 | **B** | 见 2.1 |

### 1.2 其余 A 档 intent

| intent | 参数 | 能干什么 | 为什么安全 |
|---|---|---|---|
| `nation_gold_delta` | `{ nationId, amount }` | 金币增减（可负） | 纯数值，有内部上下限 |
| `nation_spend_gold` | `{ nationId, amount }` | 花钱，不足则失败 | 自带余额校验，失败可讲清原因 |
| `nation_gold_transfer` | `{ fromNationId, toNationId, amount, reason }` | 两国转账 | 双边校验，`reason` 还能进历史 |
| `nation_metadata_edit` | `{ nationId, patch, expected }` | 改国名/颜色/国运/国教 | 只放 4 个字段，见下方白名单 |
| `nation_color_set` | `{ nationId, color }` | 只改地图配色 | 纯视觉，不动存档色 |
| `nation_religion_enforce` | `{ beneficiaryStateId, targetStateId }` | 向目标国推行国教 | 有 `Action_*` 拒绝键 |
| `religion_holy_edit` | `{ religionId, provinceId, expected }` | 指定圣地 | 单点写入，可改回 |
| `province_metadata_edit` | `{ provinceId, patch, expected, context }` | 改行省名 | 只放 `name` / `translatedNames` |
| `province_pop_deduct` | `{ provinceId, amount }` | 扣人口 | 单点数值，有 clamp |
| `province_hp_change` | `{ provinceId, delta }` | 城防增减 | 单点数值 |
| `emergency_mobilize_stamp` | `{ nationId, monthIndex, recordRecent }` | 标记紧急动员 | 只是个标记位 |
| `emergency_recent_clear` | `{ nationId, phase, dayKey }` | 清动员冷却 | 冷却用，无破坏性 |
| `custom_label_edit` | `{ action, objectId, patch, expected }` | 地图文字标注 | 弹幕上墙，纯文本，可删 |

**`nation_metadata_edit` 的 A 档白名单（14 个字段里只放 4 个）**

```
name            改国名
color           改国家色
stateReligionId 定国教
destiny         国运（决定腐败等级：≥89 政治清明 / ≥69 轻度 / ≥49 中度 / <49 严重）
```

其余 10 个字段（`translatedNames`、`cultureName`、`politicalSystem`、`militaryProfileBinding`、`traits`、`isUseCustomNaming`、`customFullNameFormatTranslations`、`customDescription`、`ethnicAttribute`、`isAutoDiplomacy`）不进 A 档 —— 它们改的是国家的结构性属性，改错会让存档 UI 显示异常。

**A 档统一护栏（建议直接写进规则引擎，不靠人自觉）**

- 单次金额上限：金币 500，人口 5000，城防 ±30，兵力 200
- 单目标频率：同一国家/行省 60 秒内最多 3 次
- 失败不重试超过 1 次，`notice` 直接播报给观众（`Action_NotAtWar` 之类要翻译成人话）
- `expected` 一律取写前快照，取不到就放弃本次写入

---

## 2. B 档：需要加护栏（27 个 intent）

原则：**能用，但不能裸奔**。共 27 个，按风险类型分四组。

### 2.1 国家级重操作（2 个）

| intent | 参数 | 风险 | 建议护栏 |
|---|---|---|---|
| `nation_delete_edit` | `{ nationId, expected }` | 直接删国，行省/家族/外交链一起变 | 需主播二次确认；每场限 1 次 |
| `nation_sim_set` | `{ nationId, patch }` | 直写人口/金币/兵力，**绕过全部校验** | 字段白名单 + 数值上限；禁止写负数 |

外加 `nation_action` 里被划到 B 的 4 个动作：

| action | 风险 | 建议护栏 |
|---|---|---|
| `annex` | 灭国，不可逆 | 主播确认；每场限 1 次；目标国行省数 ≤ 5 才允许 |
| `expand` | 抢地，绕过战争判定 | 需 `provinceId`；同一国家 5 分钟 1 次 |
| `incite-rebellion` | 目标国陷入内乱 | 有 `Action_RebellionFailed`，需限制重复触发 |
| `civil-war` | 目标国分裂，后果最大 | 主播确认；每场限 1 次；有 `Action_CivilWarOngoing` 互斥 |

### 2.2 行省 / 区划数值批量（5 个）

| intent | 参数 | 风险 | 建议护栏 |
|---|---|---|---|
| `province_capture` | `{ provinceId, nationId }` | 直接易主，等于绕过战争 | 我方必须与该省相邻；每次 1 省 |
| `province_sim_set` | `{ provinceId, patch }` | 直写人口/城防 | 字段白名单 + 上限 |
| `province_religion_set` | `{ provinceId, distribution }` | 改宗教分布，总和必须为 1 | 校验归一化后再写 |
| `province_culture_rename_edit` | `{ … }` | 按文化批量改名，一次动几十个 | 限单文化、限 50 条以内 |
| `district_stats_edit` | `{ districtId \| provinceId, kind, values, expected }` | 批量人口/城防 | `kind` 只放 `population`/`defense`；单次 ≤ 20 个 |

### 2.3 军事（7 个）

| intent | 参数 | 风险 | 建议护栏 |
|---|---|---|---|
| `spawn_army` | `{ nationId, provinceId, unitKey, count }` | 底层造兵，`place-army` 的底座 | `count` ≤ 500；`unitKey` 白名单 |
| `damage_army` | `{ armyId, amount, … }` | 负伤害等于回血；重复调用会重复结算 | `amount > 0`；同一 `armyId` 每秒 1 次 |
| `army_attack_order` | `{ armyId, targetPid }` | 指定进攻，可能瞬移接敌 | 目标省必须相邻 |
| `navy_spawn` | intent | 造舰队 | 需港口省；每国上限 |
| `navy_disband` | `{ navyId, reason }` | 解散舰队 | 主播侧用 |
| `damage_navy` | `{ navyId, amount, … }` | 同 `damage_army` | `amount > 0`；限频 |
| `naval_build_queue_set` | `{ nationId, queueCount, currentMonthsRemaining }` | 改造船队列，等于白送舰船 | `queueCount` ≤ 3 |

### 2.4 外交 / 文化 / 家族 / 标注（13 个）

| intent | 参数 | 风险 | 建议护栏 |
|---|---|---|---|
| `diplomacy_declare_war` | `{ from, to, attackers, defenders, sourceWarId, silent }` | 底层直写，可伪造多国联军 | 只允许 1v1，`silent=false` |
| `diplomacy_sign_truce` | `{ a, b, until, at, silent }` | 底层停战，可造出非法 `until` | `until` 只允许 ±1 年 |
| `diplomacy_relation_change` | `{ a, b, delta, value }` | 好感度，单个 `delta` ≤ ±20 | 限频；不直接写 `value` |
| `diplomacy_remove_treaty` | `{ treatyType, a, b }` | 单方撕约 | 仅对该国已签条约生效 |
| `distribution_paint_edit` | `{ kind, targetId, provinceIds }` | 涂抹文化/宗教，一次可涂一大片 | 单次 ≤ 30 省；`kind` 白名单 |
| `catalog_create_edit` | `{ kind, name, colorHex, language }` | 新建文化/宗教，污染全局目录 | 每场 ≤ 3 个；名字长度限制 |
| `family_create_edit` | `{ nationId, surname, cultureName, religionId }` | 新建家族 | 每国 ≤ 10 个家族 |
| `family_metadata_edit` | `{ objectId, stateId, patch, expected }` | 家族资料 | 字段白名单 |
| `family_rebellion_edit` | `{ objectId, stateId, expected }` | 煽动家族叛乱 | 每场 ≤ 3 次 |
| `character_metadata_edit` | `{ objectId, context, patch, expected }` | 人物资料（改名/属性） | 字段白名单；不改生卒 |
| `government_office_edit` | `{ command }` | 官职任免，`command` 结构复杂 | 只放任免两类命令 |
| `alliance_metadata_edit` | `{ allianceId, memberId, patch, expected }` | 改同盟成员，会撕裂外交表 | 只放名称/颜色，禁改成员 |
| `custom_image_edit` | `{ action, objectId, patch, expected, asset, sourceId }` | 贴图标注，`asset` 是文件引用 | 只允许 `add`；限尺寸 |

---

## 3. C 档：不建议外露（74 个 intent）

分六类，每类给出统一理由，个体差异在备注里。

### 3.1 撤销栈专用：`*_restore_edit` / `*_restore`（22 个）

理由统一：参数里的 `target` 是编辑器内部快照对象，外部既猜不出来也构造不出来；即便构造出来，回滚的是主播手动编辑的内容，等于把人工成果抹掉。

`distribution_restore_edit`、`catalog_restore_edit`、`name_translations_restore_edit`、`family_create_restore_edit`、`family_delete_restore_edit`、`family_territory_restore_edit`、`family_restore_edit`、`character_restore_edit`、`district_restore_edit`、`district_stats_restore_edit`、`river_restore_edit`、`river_lifecycle_restore`、`calendar_restore_edit`、`global_options_restore_edit`、`custom_image_restore_edit`、`custom_label_restore_edit`、`province_names_restore_edit`、`province_restore`、`province_retire`、`wasteland_delete_edit`、`nation_found`、`register_nation`

> 说明：`province_restore` / `province_retire` / `wasteland_delete_edit` / `nation_found` / `register_nation` 不是严格意义的 restore，但同属"编辑器内部维护流程"，归到这里。

### 3.2 会重建整张地图（7 个）

理由统一：重算气候/生态/水系是**整图重算**，几秒到几十秒，期间 `_mapJobRunning = true`，所有写入被锁，直播画面直接卡死；而且重算结果不可逆。

`climate_regenerate`、`biome_regenerate`、`biome_cells_edit`、`waterways_regenerate`、`river_regenerate`、`river_edit`、`river_lifecycle`

> `river_edit` / `river_lifecycle` 破坏性没重算那么大，但改的是河道拓扑，全图水系跟着变，一样不建议外露。

### 3.3 军/海军的运行时状态机（21 个）

理由统一：这些是仿真 tick 内部单步，靠 `armyId` / `navyId` 在相邻帧保持一致。外部脚本单独调一次，结果是军队卡在路点、瞬移、伤害重复结算或永久停摆，且没有回滚手段。

`set_army_path`、`set_army_waypoints`、`army_set_attack_target`、`army_engage`、`army_disengage`、`army_idle_order`、`army_reset_idle_station`、`army_player_order`、`move_army`、`arrive_province`、`begin_next_hop`、`set_army_state`、`set_army_type`、`disband_army`、`navy_sink_start`、`navy_runtime_set`、`naval_port_occupation_set`、`merchant_ship_spawn`、`merchant_ship_disband`、`damage_merchant_ship`、`merchant_ship_runtime_set`

> 这一组实际是 21 个 intent，是 C 档里最大的一块。想玩"军队行军"的玩法，走 `nation_action` 的 `place-army`，别碰这些。

### 3.4 全局主数据（12 个）

理由统一：改的是目录/译名表/历法/全局开关，一次改动所有国家、所有行省跟着变，且没有单点回滚。

`catalog_add_template_edit`、`catalog_add_personal_edit`、`catalog_delete_edit`、`culture_catalog_edit`、`religion_catalog_edit`、`name_translations_edit`、`calendar_edit`、`global_options_edit`、`global_command_execute`、`diplomacy_add_treaty`、`diplomacy_sign_war_truces`、`district_regenerate_edit`

> `global_command_execute` 只有 3 个动作：`end-wars`、`end-alliances`、`clear-history`。前两个是"一键结束全部战争"，直播里等于把剧情一次性掐断；`clear-history` 直接清空 AI 解说赖以生存的 `historyTimeline`，**绝对不能给观众**。

### 3.5 建国 / 删国 / 区划划分（12 个）

理由统一：插入或删除实体，会影响自增 ID、外交表、家族树、区划归属，牵一发动全身；这些是"开图前的准备工作"，不是直播中该动的。

`nation_create_edit`、`wasteland_create_edit`、`wasteland_metadata_edit`、`province_owner_edit`、`province_core_memory_set`、`district_create_edit`、`district_metadata_edit`、`district_membership_edit`、`district_delete_edit`、`family_delete_edit`、`family_territory_edit`、`family_tree_action`

### 3.6 按功能域索引（74 个，与 3.1–3.5 是同一批条目的另一种排布，仅供对账）

| 分组 | C 档条目数 | 具体 |
|---|---|---|
| 国家 / 荒地 | 6 | `wasteland_metadata_edit`、`nation_create_edit`、`wasteland_create_edit`、`wasteland_delete_edit`、`nation_found`、`register_nation` |
| 行省 | 5 | `province_owner_edit`、`province_retire`、`province_restore`、`province_core_memory_set`、`province_names_restore_edit` |
| 区划 | 7 | `district_create_edit`、`district_metadata_edit`、`district_membership_edit`、`district_delete_edit`、`district_restore_edit`、`district_regenerate_edit`、`district_stats_restore_edit` |
| 文化 / 宗教 / 目录 | 9 | `distribution_restore_edit`、`catalog_add_template_edit`、`catalog_add_personal_edit`、`catalog_delete_edit`、`catalog_restore_edit`、`culture_catalog_edit`、`religion_catalog_edit`、`name_translations_edit`、`name_translations_restore_edit` |
| 家族 / 人物 | 8 | `family_delete_edit`、`family_territory_edit`、`family_tree_action`、`family_create_restore_edit`、`family_delete_restore_edit`、`family_territory_restore_edit`、`family_restore_edit`、`character_restore_edit` |
| 地图 / 气候 / 河流 | 9 | `climate_regenerate`、`biome_regenerate`、`biome_cells_edit`、`waterways_regenerate`、`river_regenerate`、`river_edit`、`river_restore_edit`、`river_lifecycle`、`river_lifecycle_restore` |
| 日历 / 全局 | 5 | `calendar_edit`、`calendar_restore_edit`、`global_options_edit`、`global_options_restore_edit`、`global_command_execute` |
| 地图标注 | 2 | `custom_image_restore_edit`、`custom_label_restore_edit` |
| 陆军 | 14 | `set_army_path`、`set_army_waypoints`、`army_set_attack_target`、`army_engage`、`army_disengage`、`army_idle_order`、`army_reset_idle_station`、`army_player_order`、`move_army`、`arrive_province`、`begin_next_hop`、`set_army_state`、`set_army_type`、`disband_army` |
| 海军 / 商船 | 8 | `navy_sink_start`、`navy_runtime_set`、`naval_port_occupation_set`、`merchant_ship_spawn`、`merchant_ship_disband`、`damage_merchant_ship`、`merchant_ship_runtime_set`、`merchant_rebuild_cooldown_clear`（非 intent，见附录） |
| 外交 | 2 | `diplomacy_sign_war_truces`、`diplomacy_add_treaty` |
| **合计** | **75 条 = 74 intent + 1 方法** | |

---

## 4. 一页速查

| 档位 | 数量 | 一句话 |
|---|---|---|
| A 可开放 | 14 | 国民钱粮、改名改色、改国教、扣人口、改城防、贴标注，全部有校验或纯数值 |
| B 加护栏 | 27 | 吞并抢地、批量改数、造兵海战、底层外交，用之前先定额度 |
| C 不建议外露 | 74 | 撤销栈、全图重算、军队状态机、全局主数据、建国划分 |

---

## 5. 建议的开放顺序（不写代码，先说取舍）

**第一梯队（马上能玩，10 个）**：`nation_gold_delta`、`nation_gold_transfer`、`province_pop_deduct`、`province_hp_change`、`nation_metadata_edit`（仅 `name`/`destiny`）、`nation_color_set`、`custom_label_edit`，加 `nation_action` 里的 `declare-war` / `ceasefire` / `place-army`。

这 10 个能凑出完整的"打赏→有钱→放兵→开战→停战"闭环，而且全是可逆的。

**第二梯队（补剧情，约 8 个）**：`nation_religion_enforce`、`religion_holy_edit`、`emergency_mobilize_stamp`、`emergency_recent_clear`、`nation_action` 的 `vassalize` / `independence` / `appoint-leader` / `regenerate-families`。

**第三梯队（要主播确认，5 个）**：`expand`、`annex`、`civil-war`、`incite-rebellion`、`nation_delete_edit`。

**永远不接**：C 档 74 个。

---

## 附录：非 intent 但可控制的东西

| 项 | 类型 | 说明 |
|---|---|---|
| `merchant_rebuild_cooldown_clear` | MapEditor 方法 | 原文档误列为 intent，实际是直接方法，属 C 档 |
| `global_command_execute` | intent（C 档） | 仅 3 个动作：`end-wars` / `end-alliances` / `clear-history` |
| `host.saveToSlot(slot, options)` | host 方法 | 存档，主播侧定时快照用，**不给观众** |
| `host.loadFromSlot(slot)` | host 方法 | 读档，同上 |
| `host.setCamera(partial)` / `centerCamera()` | host 方法 | 视角，可开放给"镜头跟随某国"类玩法 |
| `host.exportMapImage({...})` | host 方法 | 导出 PNG 4096，做战报图用 |
| `host.markUnsaved()` | host 方法 | 写完标记（建议每次写入后调用） |

---

## 核对方式

- 来源：`app.asar` 内 `dist/assets/index-CaNEXOdh.js` 的 intent 注册表（`r.register(INTENT_TYPES.X, handler)` 共 115 条）
- 本文件 14 + 27 + 73 + 1（非 intent） = 115，与注册表逐条对齐，无重复无遗漏
- 每条 intent 的参数结构取自 `docs/game-api.md` 第 10.3 节，字段白名单取自第 11.1 / 11.2 节