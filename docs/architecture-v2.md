# FMS 互动台 v2 · 架构说明

重建目标不是「换个目录重写一遍」，而是把架构中心从**命令**换成**节目**：
旧版每加一个互动要改三处（动作模板、礼物映射、命令注册）；新版只改一处（intent 表 / 规则表）。

```
输入（弹幕 / 礼物 / 点赞）
        ↓
live/rules.rs   谁、多少钱、能干什么、还剩多少额度
        ↓
world/intent.rs 115 种 intent 的统一入口（重试、notice 翻译、结果归一化）
        ↓
游戏窗口（CDP）
        ↓
show/           解说文案 + 系统语音
OBS 叠加层      势力盘 / 事件气泡 / 礼物墙
```

## 一、五域分层

| 域 | 目录 | 职责 | 关键文件 |
|---|---|---|---|
| link | `src/link/` | 与外部世界通信：游戏 CDP 桥、游戏进程、地图列表、抖音 WebSocket（含签名与 protobuf） | `cdp.rs` `douyin.rs` `sign.rs` `proto.rs` `process.rs` `maps.rs` |
| world | `src/world/` | 对游戏世界的读与写 | `intent.rs` `query.rs` `camera.rs` `board.rs` `catalog.rs` `service.rs` |
| live | `src/live/` | 直播输入 → 规则 → 意图 | `mod.rs`（加入/礼物/点赞）`rules.rs`（配额） |
| show | `src/show/` | 对外输出：解说文案、语音 | `narrator.rs` `tts.rs` |
| cmd | `src/cmd/` | Tauri 命令薄壳，只做参数转换 | `mod.rs` |

`app.rs`（桌面壳：托盘、单实例、窗口布局）、`state.rs`（全局状态）、`membership.rs`（观众归属）、`queue.rs`（写入串行队列）、`shell.rs` 保持原职责。

## 二、和 v1 的差异

**原样搬运**（已验证过，不动）：CDP 桥、抖音接入四件套（房间解析 / X-Bogus / 网关轮换 / 心跳重连）、观众归属、幂等去重、串行队列、OBS 叠加层、模拟测试通道。

**收敛**：
- `world/service.rs` 里 16 段各几十行的 JS 模板 → 由 `world/intent.rs` 一条通道替代。旧实现每段模板自带的「游戏忙就重试」「notice 键翻译成中文」逻辑，现在各只有一份。
- 礼物规则直接对接真实礼物（`seen_gifts` 记录实际收到的礼物 ID），不再依赖 `mock.gift.*` 假 ID。

**新增**：
- `world/query.rs`：`sim.read` / `sim.query` / 显示状态 / 势力行 / 世界时钟。
- `world/camera.rs`：事件 → 镜头。地图上只有颜色、国名、红圈、军团图标、交战标记，观众看见什么取决于镜头在哪。
- `world/board.rs`：势力盘，2 秒缓存，只输出「看得见」的字段。
- `live/rules.rs`：配额表（每人每分钟 / 目标冷却 / 单次上限），由配置驱动。

**删除**：
- `tts/` 整个模块（GPT-SoVITS 一键安装：几百 MB 下载、7z、本地服务、9880 端口）→ 改 Windows 系统语音（SAPI），零安装零端口。
- `narrator/audio.rs`（rodio 播放）与 `rodio` 依赖。

**配置变更**：`productName` 改为「FMS互动台 v2」，`identifier` 改为 `com.fms.livebridge.v2`，可与旧版并存安装。

**前端零改动**：原有 34 个 `#[tauri::command]` 名称全部保持不变，`public/` 三个页面无需改代码即可跑起来。

## 三、新增命令

| 命令 | 用途 | 关键入参 | 返回 |
|---|---|---|---|
| `api_intent` | 通用意图写入 | `intent: {type, action, nationId, targetId?, provinceId?, count?}` | `{ok, changed, notice, error, value, attempts, summary}` |
| `api_ready` | 游戏是否可写入（月度结算/地图生成时会短暂拒绝） | 无 | `{ready, mapJobRunning, metadataPending}` |
| `api_board` | 势力盘 | `limit`（0=全部）、`detailIds` | `{ok, cards[]}` |
| `api_board_snapshot` | 盘面 + 时钟 + 就绪状态 | 无 | `{cards, clock, ready}` |
| `api_camera` | 镜头跟随 | `kind`（nation/province/army）、`id` | `{ok, how, kind, id}` |
| `api_camera_release` | 解除跟随 | 无 | `{ok, value}` |
| `api_rules` | 查看配额表 | 无 | `{ok, rules}` |
| `api_rules_set` | 调整配额 | `action, enabled, perViewerMin, targetCooldownS, maxAmount` | `{ok, rules}` |

用法示例：

```js
const { invoke } = window.__TAURI__.core;
// 让 3 号国往首都放 5 支兵
await invoke('api_intent', { intent: { type: 'nation_action', action: 'place-army', nationId: 3, count: 5 } });
// 镜头跟过去
await invoke('api_camera', { kind: 'nation', id: 3 });
// 读盘面（只要前 8 名）
const { cards } = await invoke('api_board', { limit: 8, detailIds: [3] });
```

## 四、还没做的

- **P1**：把 `live/` 的 16 个动作全部改走 `world/intent.rs`；礼物墙（按实际收到的礼物配置动作）；配额接入礼物与点赞流程。
- **P2**：镜头联动接到事件流（宣战 → 自动切到战场）；势力盘接到 OBS 叠加层。
- **P3**：解说分级（只用事件权重决定播不播），系统语音的音色/语速面板。
- **待实测**：`camera.rs` 的候选接口名（`setCameraFollow` / `camera.follow` / `focusOn`）哪个真的存在；`board.rs` 的 `sim.query('nationEditor')` 返回字段（金币/人口/军力）是否如预期。

## 五、编译

依赖缓存复用旧项目的 `target`（省一次全量编译），并走 rsproxy 镜像：

```powershell
$env:CARGO_TARGET_DIR = "E:\bc\fms-douyin-live\src-tauri\target"
& "C:\Users\MartinJiang\.cargo\bin\cargo.exe" check --manifest-path "E:\bc\fms-live-v2\src-tauri\Cargo.toml"
```

当前状态：`cargo check` 通过，0 error / 0 warning。

## 六、P1 第一批改动（已完成）

| 改动 | 位置 | 说明 |
|---|---|---|
| 礼物配额闸门 | `live/mod.rs::execute_gift` | 执行前过一次 `rules.guard(观众, 动作, 势力, 数量)`，拒绝时只发一条 `throttled` 事件，不打扰游戏 |
| 动作键映射 | `live/rules.rs::key_of` | `placeArmy→army`、`declareWar→war`… 让规则表用短键，配置好读 |
| 点赞累计跳档 | `state.rs` + `live/mod.rs::handle_like` | 个人点赞跨档发兵：100→1 支、300→2 支、600→3 支、1000→5 支，每档只发一次，仍受冷却约束 |
| 镜头联动 | `live/mod.rs` + `world/camera.rs` | 只在 9 个「看得见」的动作生效后切镜头；慢变量（腐化、贸易）不抢画面；`focusOnAction` 可关 |
| 旧配置兼容 | `state.rs` | 老 `config.json` 没有 `ladder` 字段时用内置跳档表，不会退化成单档 |

配置片段：

```json
"likeReward": {
  "threshold": 100,
  "cooldownSeconds": 60,
  "ladder": [{ "at": 100, "army": 1 }, { "at": 300, "army": 2 },
             { "at": 600, "army": 3 }, { "at": 1000, "army": 5 }]
},
"focusOnAction": true
```

**为什么 16 个动作还没全搬进 intent 通道**：这些动作的 JS 模板里混着「挑目标」和「改世界」两件事，拆开必须逐条对着真游戏验证（比如「试 3 个目标直到成功」的语义、notice 键）。没有实测就重写等于把已验证的东西换成未验证的，等游戏跑起来再迁移更划算。
## 七、P2 第一批：势力盘（前端/OBS）

新增一个独立窗口 `board.html`，既是直播时给观众看的「谁现在最横」排行榜，也是主播点一下就把镜头拉过去的操作台。

- **窗口**：无边框、透明、置顶、跳过任务栏，默认 300×520 贴在屏幕右侧（礼物说明下方）；位置和尺寸随关闭保存进 `layout.json`，托盘菜单与主页顶栏「势力盘」按钮都能打开，`Esc` 或悬停右上角 ✕ 关闭。
- **数据**：`api_board {limit, detailIds}` 取卡片（按省份数降序），`api_board_snapshot` 额外给世界时钟；面板每 2.5 秒刷新一次排名，收到 `fms-event` 时提前刷。`Board` 内有 2 秒缓存，避免和事件流抢 CDP。
- **视觉**：每行 = 国旗色块 + 省份数背景条（按最大值归一化）+ 国名（第一名带 ♛）+ 省份数。省份数涨了行闪绿、跌了闪红，1.2 秒后回落——这就是观众能看见的「打起来了」信号。
- **交互**：点任意一行 → `api_camera {kind:'nation', id}` 把游戏镜头推过去。这条链路依赖 `world/camera.rs` 的候选接口探测，**尚未对着真游戏验证**，游戏没开时面板显示「游戏未连接」。
- **调版式**：不带 `window.__TAURI__` 时 `board.html` 用内置五国假数据渲染，可直接用浏览器打开改样式，不用起游戏也不用起主程序。

OBS 里把它当「窗口采集」源加进去即可，和现有的 `overlay.html` 平级；也可以叠在游戏画面上当角标排行榜。

## 八、P2 第二批：详情抽屉 + 主播侧盘面

### 详情抽屉（board.html）

点势力行展开，再点收起：人口 / 国库 / 军力 / 稳定 / 士气（认得的字段才显示），下面是战事条数与对手，底部两个按钮「镜头过去」「收起」。已亡国会显示红字「已亡国 · 地图上旗已换」。抽屉明细 8 秒刷一次，主榜单仍是 2.5 秒，互不抢 CDP。

新命令 `api_nation_detail {nationId}` 返回 `{ok,id,name,alive,detail,wars}`：`detail` 是 `sim.query('nationEditor')` 的原始字段，`wars` 来自 `wars_for(id)`。字段名原样透传——游戏换版本也不会把前端写死。

### 主播侧盘面（index.html 数据页）

「势力」卡片顶部加了 名单 / 盘面 两个小切换：名单还是原来的 chips（点名字填「加入 势力名」），盘面是表格——势力 / 省份 / 人口 / 国库 / 军力，点一行把镜头推过去，4 秒刷一次（只在盘面页可见时才轮询）。

**只给前 6 名补细项**：`api_board` 每多查一个国家的详情就多一次 CDP 往返，查满整张表会拖慢礼物处理，所以第 7 名往后的人口/国库/军力显示为「—」。要更多就调 `Board::cards` 里的 `take(6)`。

数字显示规则：≥1 亿用「X.X 亿」，≥100 万用「X.X 万」，其余用千分位（32,400），避免小数值被「3.2 万」抹掉精度。

`Cargo.toml` 版本同步到 0.4.0（之前界面显示 v0.3.0 与 tauri.conf 的 0.4.0 不一致）。

## 九、C：观众开战公投

玩法闭环：主播在「测试 → 开战公投」点开票 → 观众发「投 北狄」或「投 2」→ 到点或主播点「结算并宣战」→ 当前霸主（势力盘第一名）对票数最高的势力宣战，镜头自动推过去。

### 后端

- `live/vote.rs`：`Vote` 状态机。`open`（时长夹在 15–600 秒）、`cast`（一人一票，先投为准）、`close`（算票、留 result）、`annotate`（结算后补「打成了没有」）、`snapshot`（含 `remainingMs`，叠加层自己算倒计时不依赖推送）。
- 选项是开票那一刻的 `(nation_id, name)` 快照，中途亡国也不换表——避免观众看到的和最后打的对不上。
- 投票期间「投 X」优先于「加入 X」，「打 X」「砍 X」「灭 X」也能识别。
- `world/service.rs` 新增 `declare_war_on(nation, target)`：原有 `targeted` 是随机挑目标，投票必须指定目标，所以单写了一版 JS（`type:'nation_action', action:'declare-war'`）。
- 命令：`api_vote_open {seconds, limit}` / `api_vote_close {apply}` / `api_vote_state` / `api_vote_cancel`。
- 投票结算走 `rules` 之外——它是主播主动发起的节目环节，不该被观众配额拦住。
- 单元测试 2 个：`parse_vote` 剥前缀、票数与平票（票数相同取序号靠前的选项）。

### 前端

- 控制台「测试」页新增「开战公投」标签：时长/选项数、开票、结算并宣战、只公布、取消，下面实时票数条（1.5 秒一刷）。
- OBS 叠加层（`overlay.html`）顶部多一条公投横幅：问题、倒计时、前 3 名票数条，结算后留 20 秒显示结果（成功绿字 / 失败红字）。没有投票时整条不占位。
- 观众投票的弹幕也进「互动动态」列表，弹幕都在刷「投 X」时屏幕有反应。

**已知限制**：投票不检查「霸主是否已经和该势力在打仗」——重复宣战由游戏自己拒绝，失败原因会以红字显示在叠加层上（`noticeText` 翻译后的中文）。

## 十、P3：解说语音（三档可插拔）

声音难听会直接毁掉直播观感，但把所有模型都塞进 exe 又太重。做法是**把语音当插件**：exe 里只有分派逻辑，重的东西按需下载。

| 档位 | 引擎 | 代价 | 适用 |
|---|---|---|---|
| `edge`（默认） | 微软 Edge 神经语音（在线） | 无需下载，单句合成 0.5–1.5 秒 | 日常直播，音质接近真人 |
| `sovits` | GPT-SoVITS（本地） | 8–11 GB 整合包，需自己启动 `api_v2.py` | 想用自己的声音做解说 |
| `system` | Windows 系统语音 | 零依赖 | 断网兜底 |

配置字段（`NarratorConfig`）：`tts_backend`（默认 `edge`）、`edge_voice`（默认 `zh-CN-YunxiNeural`）、`tts_fallback`（默认开）。

### 为什么不打包

`edge` 走在线合成，不需要模型；`sovits` 光整合包就 10 GB 上下，而且强依赖显卡——本机只有 4 GB 显存，硬塞进安装包既不现实也用不动。所以 `spawn_install` 现在直接返回「无需安装」，GPT-SoVITS 的下载安装入口只在选中该档时才展开。

### Edge 接口的两个坑

1. **签名格式变了**。旧的 `Sec-MS-GEC` 是 64 位 SHA256 十六进制；现在服务端要的是 `CS64-SHA256`（`<16位>-<64位>`），且 `Sec-MS-GEC-Version` 必须是 `2-143.0.3650.75`。用旧格式会先 403、再 503。
2. **它不是标准 SHA256**。微软那套 `_sha256_digest` 改了初始状态、轮常量和一个字节的预处理，`hashlib.sha256`（以及任何现成库）算不出同样的值。所以 `show/edge_drm.rs` 是逐函数移植：改造过的 SHA256 + CS64 混淆摘要 + 300 秒取整的时间戳，两个固定输入（`ts=1700000000`、`ts=1764892800`）对官方实现做等值测试。

请求还需要伪装成 Edge 扩展：`Origin: chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold`、`Cookie: muid=<32位hex>;`、Chrome 143 的 UA、SSML 用 `xml:lang='en-US'`（官方实现就是这么发的）。

### 播放：能被打断

edge 合成要 1 秒多，整句念完可能 6–8 秒。如果同步播完再返回，解说循环会被拖住、事件越积越多。所以播放改成**子进程 + 打断**：

- `play_file` 用 PowerShell 的 `MediaPlayer` 播 mp3/wav，起进程后立刻返回；
- 新解说进来先 `taskkill /F /T` 掉上一句的播放器（`PLAYER_PID` 全局记录），保证「最新的局势立刻开口」；
- 临时文件由后台线程在播放结束（或被打断）后删除，删不掉就交给 `%TEMP%` 自清。

单测 `playback_can_be_interrupted` 覆盖「连播两次不报错、停止后回到空闲」。

### 面板

设置 → AI 解说：选引擎后下方只显示对应档位的字段（edge 给音色下拉 + 说明，sovits 给接口地址/参考音频/连接测试/下载安装）。勾「引擎失败时自动降级到系统语音」后，edge 断网会继续用机械音把话说完，不会当场静音。

**已知限制**：edge 依赖微软的公开接口，长期稳定性不可控；哪天又改协议，需要按同样的方式重新对齐（参考实现来自 `edge-tts` 7.4.2 的 `drm.py`）。试听按钮不要求连游戏，未连接时用固定示例句，方便先调音色。

## 十一、P3：解说分级

21 种白名单事件原本「同等重要」，直播里就是流水账：贸易协定和灭国抢同一个话筒。改成三档权重 + 密度过滤 + 插队。

### 权重

| 档 | 含义 | 事件 |
|---|---|---|
| 2 | 震撼级 | 宣战、停战、灭国、国都陷落、内战、附庸叛乱；以及游戏自己标 `important` 的任何事件 |
| 1 | 要事 | 建国、复国、和议、政体改革、改朝换代、君主死亡/任命、叛乱、同盟缔结/解散、附庸建立、大选 |
| 0 | 普通 | 贸易协定、家族命运等 |

### 密度（`narrate_level`）

- `important`（默认）= 播 1、2 档；
- `major` = 只播 2 档，适合战况激烈、不想被小事件打断的时候；
- `all` = 全播，想看信息量时用。

### 三个体验细节

1. **插队**：`enqueue` 按档位降序插入，同级保持先来先播——刚宣战的那条永远排在最前面，不会被排队中的贸易协定压住。
2. **丢小的，不丢早的**：待播队列满了（`PENDING_LIMIT` = 6）时，丢档位最低的那条。旧实现是 `pop_front`，会把宣战挤掉、留下贸易协定。
3. **间隔打折 + 同类合并**：震撼级事件只等 `gap/3`（最少 1.2 秒）就开口，普通事件等满 `gap`；同一 `type` 在 6 秒内只念一条，连续宣战不至于念成复读机（震撼级不受此限，不同国家的宣战都要报）。

配置里 `narrateLevel` 存在 `NarratorConfig`，老 `config.json` 没有这个字段时 serde 用默认值 `important`，不会退化成全播。

单测 4 个：档位映射、密度过滤、白名单仍然生效、入队顺序与满队丢弃策略。
