# FMS 互动台 · 抖音弹幕 ↔《架空地图模拟器》

把抖音直播间的**弹幕、礼物、点赞**接进《架空地图模拟器》(Fantasy Map Simulator)，让观众真的能在这个世界里建国、宣战、结盟、吞并别人。

观众发一句「加入 魏国」就归入魏国阵营；之后每送一个礼物，就在地图上替魏国落一支军队、打一场仗，或者把邻国搅出一场内乱。主播这边开着游戏，其余交给这台互动台。

![主控台](docs/console-preview.png)

## 五个窗口

| 窗口 | 页面 | 用途 |
| --- | --- | --- |
| 主控台 | `index.html` | 数据看板、事件流、礼物规则、解说与设置 |
| 互动动态 | `overlay.html` | 放 OBS 的透明浮窗，滚动显示观众互动 |
| 势力盘 | `board.html` | 放 OBS 的势力一览（国力、省份、状态） |
| 玩法与礼物说明 | `gifts.html` | 给观众看的规则说明，可直接进画面 |
| 解说字幕条 | `subtitle.html` | AI 解说的实时字幕 |

![势力盘](docs/board-preview.png)

## 功能

**直播接入**

- 抖音直播：房间号解析、`X-Bogus` 签名、网关轮换、心跳与 ack、断线重连
- 内置登录窗，扫码登录后自动取出 Cookie，不用手工粘贴
- 评论 / 礼物 / 点赞统一进事件流，带去重、失败原因与角标分类

**观众玩法**

- 「加入 势力名」把观众绑定到势力，名称容错常见错别字
- 弹幕意图解析：除了关键字，也能从一句话里听出观众要做什么
- 16 种礼物动作：增兵、反腐、停战、宣战、结盟、收附庸、扩张、吞并、签贸易、废贸易、解除附庸、退出同盟、解散同盟、独立、煽动邻国叛乱、邻国内战
- 配额闸门：同一观众每分钟、同一目标每几秒的动作次数与单次数量上限都可调
- 点赞阶梯奖励：达到 100 / 300 / 600 / 1000 赞分别给自己势力加 1 / 2 / 3 / 5 支军队

**主播侧**

- 全部游戏操作走 CDP，写入串行排队，避免并发打架
- AI 解说：宏观局势定时播报 + 重大事件快讯，文案推字幕条，语音可选 Edge TTS（原生，免装）或 GPT-SoVITS
- 镜头联动：解说讲到某国、或礼物动作落在某国时，可自动把镜头推过去（默认关）
- 纸本舆图风格主题，白天 / 黑夜可切换；浮窗字号一个滑块统一调，直播中在浮窗上 `Ctrl + 滚轮`（或 `Ctrl + / -`、`Ctrl + 0`）也能直接调
- 窗口位置与开关状态自动记忆

![悬浮窗字号](docs/float-font.png)

三个浮窗共用同一个倍率。直播中在浮窗上 `Ctrl + 滚轮` 调完，主控台滑块会同步跟过来，浮窗右上角闪一下当前倍率：

![浮窗字号提示](docs/float-overlay.png)

## 下载

已经打好的安装程序在 Releases（Windows x64，当前用户安装，不需要管理员）：

**[Releases · 最新版](https://github.com/Lumowo/fms-douyin-live/releases/latest)**

## 环境要求

| 项目 | 要求 |
| --- | --- |
| 系统 | Windows 10 / 11 x64 |
| 游戏 | 《架空地图模拟器》(Fantasy Map Simulator) Steam 版 |
| 运行时 | WebView2 Runtime（Win11 自带） |
| 开发 | Rust stable（MSVC 工具链）、Node.js 18+、VS Build Tools（C++ 桌面开发） |

## 构建

开发模式：

```bash
npm install
npm run tauri:dev
```

打安装包（NSIS）：

```bash
npm run tauri build
```

前端是静态页面，编译期内嵌进 exe，不装 Node 也能只编后端：

```bash
cargo build --manifest-path src-tauri/Cargo.toml
```

## 使用流程

1. **启动游戏**：主控台「启动游戏」会带调试端口拉起游戏；游戏已在跑就点「重连游戏」
2. **登录抖音**：设置 → 抖音直播间，扫码登录（自动取 Cookie），填房间号后连接
3. **配礼物**：先让观众送一个礼物，设置 → 设置礼物里会出现「出现但未配置」，点一下自动填入 ID 再选动作
4. **摆画面**：「互动动态」「势力盘」「玩法与礼物」都可以单独开，透明背景直接叠进 OBS
5. **调解说**：设置 → AI 解说，选 Edge TTS 或 GPT-SoVITS，调播报间隔与音量
6. **调字号**：设置 → 悬浮窗字号，一个滑块管三个浮窗；直播中把鼠标放到浮窗上按住 `Ctrl 滚轮` 也能调，右上角会闪一下当前倍率，主控台同步跟着动

## 配置

首次运行会在项目根目录（安装版在 `%APPDATA%\FMS互动台`）生成 `config.json`，模板见 [`config.example.json`](config.example.json)。主要字段：

| 字段 | 说明 |
| --- | --- |
| `gameExe` | 游戏可执行文件路径，用于带调试端口启动 |
| `debugPort` | 游戏 CDP 调试端口，默认 9222 |
| `joinKeywords` | 触发「加入势力」的关键词 |
| `giftRules` | 礼物 ID → 动作 key 的映射 |
| `army` | 增兵数量与可选的固定兵种 |
| `douyin` | 房间号、网关主机、Cookie（留空走登录窗自动获取） |
| `likeReward` | 点赞阈值、冷却与阶梯奖励表 |
| `rules.army` | 动作配额：每人每分钟、同目标冷却、单次上限 |
| `narrator` | 解说开关、语音后端（`edge` / `sovits`）、音色、播报间隔、镜头联动 |
| `focusOnAction` | 礼物动作命中势力时是否切镜头 |

## 目录结构

```
public/                      前端静态页面（编译期内嵌）
  index.html                 主控台
  overlay.html               互动动态浮窗
  board.html                 势力盘浮窗
  gifts.html                 玩法与礼物说明
  subtitle.html              解说字幕条
  float-font.js              浮窗字号（localStorage + CSS 变量，各窗共用）
src-tauri/src/
  app.rs                     窗口创建、托盘、布局记忆
  cmd/mod.rs                 全部 Tauri 命令
  link/                      外部连接：抖音（douyin/proto/sign）、游戏（cdp/process/maps）
  world/                     游戏世界模型：service、board、camera、intent、query、catalog
  live/                      直播逻辑：事件处理、礼物动作、配额规则
  show/                      解说与语音：narrator、tts、edge_drm
  state.rs                   全局状态与配置
docs/                        架构文档、游戏 API 抓包、界面预览
```

架构细节见 [`docs/architecture-v2.md`](docs/architecture-v2.md)，游戏侧接口见 [`docs/game-api.md`](docs/game-api.md)。

## 说明与限制

- 抖音的网关协议与签名不是公开接口，平台一旦调整，可能需要同步更新 `link/sign.rs` 与 `link/proto.rs`
- 与游戏的全部交互走 CDP，游戏必须带调试端口启动
- 聊天记录、观众归属、Cookie 全部只留在本机，不上传任何数据
- 仅供自己的直播间做互动玩法，请遵守平台规则

## License

以 **GNU General Public License v3.0 或更高版本**（`GPL-3.0-or-later`）发布，全文见 [LICENSE](LICENSE)。

可以自由使用、修改、商用，但分发（包括修改后的版本）必须以同样的许可证开源，且不提供任何担保。
