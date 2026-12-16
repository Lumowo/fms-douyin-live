# FMS 互动台 · 抖音弹幕 ↔ 架空地图模拟器

把抖音直播间的**弹幕、礼物、点赞**接进《架空地图模拟器》(Fantasy Map Simulator)，让观众真的能在这个世界里建国、宣战、结盟、吞并别的国家。

观众发一句「加入 魏国」就归入魏国阵营；之后每送一个礼物，就在地图上替魏国落一支军队、打一场仗、或者把邻国搅出一场内乱。主播这边只需要开着游戏，剩下的交给这台互动台。

![主控台](docs/screenshot-main.png)

## 功能

**直播侧**

- 抖音直播间接入：房间号解析、`X-Bogus` 签名、网关轮换、心跳 / ack、断线自动重连
- Cookie 可留空，自动取匿名 `ttwid`；需要更高权限时可填完整 cookie
- 评论、礼物、点赞三类事件统一进事件流，带去重与失败原因
- 礼物「出现但未配置」会自动收集，点一下即可填进规则表

**观众侧**

- 评论「加入 势力名」把观众绑定到某个势力（名称模糊匹配，容错常见错别字）
- 16 种礼物动作：增兵、反腐、停战、宣战、结盟、收附庸、扩张、吞并、签 / 废贸易、解除附庸、退盟、解散同盟、独立、煽动邻国叛乱、邻国内战
- 点赞奖励：每人每累计 N 赞，给自己所属势力 +1 支军队（可设冷却）
- 「玩法与礼物」独立窗口，直接放到直播画面里给观众看

**主播侧**

- 通过 CDP 直接操作游戏，写入走串行队列，避免并发打架
- AI 解说：定时播报宏观局势 + 事件快讯，文案推气泡、可选 GPT-SoVITS 语音播报（内置一键下载安装器）
- 直播悬浮窗「互动动态」：只显示观众真的关心的变化，字号可在设置里调，也能在悬浮窗上 `Ctrl + 滚轮` 直接缩放
- 势力列表、观众归属、本次变动、事件流三块看板，窗口布局自动记忆

## 环境要求

| 项目 | 要求 |
| --- | --- |
| 系统 | Windows 10 / 11 x64 |
| 游戏 | 《架空地图模拟器》(Fantasy Map Simulator) Steam 版 |
| 运行时 | WebView2 Runtime（Win11 自带） |
| 开发 | Rust stable（MSVC 工具链）、Node.js 18+、VS Build Tools（C++ 桌面开发） |

## 下载安装包

不想自己编译的话，直接拿打好的安装程序（Windows x64，当前用户安装，不需要管理员）：

**[Releases · 最新版](https://github.com/Lumowo/fms-douyin-live/releases/latest)**

首次运行会在程序目录生成 `config.json`，把里面的 `gameExe` 指向游戏本体即可。

## 快速开始

开发模式：

```bash
npm install
npm run tauri:dev
```

打包安装包（NSIS）：

```bash
npm run tauri build
```

前端是纯静态页面，编译期内嵌进 exe，所以不装 Node 也能直接编后端：

```bash
cargo build --manifest-path src-tauri/Cargo.toml
```

## 使用流程

1. **启动游戏**：主控台右上「启动游戏」会带调试端口拉起游戏；游戏已在跑就点「重连游戏」
2. **连直播间**：设置 → 抖音直播间，填房间号后连接；Cookie 留空会自动取匿名 ttwid
3. **配礼物**：先让观众随便送一个礼物，设置 → 设置礼物里会出现「出现但未配置」，点一下自动填入 ID，再选动作保存
4. **摆面板**：「互动面板」是给 OBS 用的透明悬浮窗，「玩法与礼物」是给观众看的说明窗
5. **调字号**：设置 → 桌面与启动 → 互动面板字号；直播中也可以把鼠标放在悬浮窗上 `Ctrl + 滚轮`，松手即保存

## 配置

首次运行会在项目根目录（release 版在 `%APPDATA%\FMS互动台`）生成 `config.json`，字段说明见 [`config.example.json`](config.example.json)：

| 字段 | 说明 |
| --- | --- |
| `gameExe` | 游戏可执行文件路径，用于带调试端口启动 |
| `debugPort` | 游戏 CDP 调试端口，默认 9222 |
| `serverPort` | 本地 HTTP 服务端口，默认 8787 |
| `joinKeywords` | 触发「加入势力」的关键词，默认 `["加入"]` |
| `giftRules` | 礼物 ID → 动作 key 的映射 |
| `army` | 增兵动作的数量与可选的固定兵种 |
| `douyin` | 直播间房间号、网关主机、cookie（可留空自动获取） |
| `likeReward` | 点赞奖励阈值与冷却秒数 |
| `autoStartGame` | 启动互动台时是否自动拉起游戏 |
| `narrator` | AI 解说总开关、语音、音量、播报间隔、GPT-SoVITS 接口与参考音频 |
| `overlay` | 直播悬浮窗字号倍率 `fontScale`（0.75–2.5，默认 1.2） |

## 目录结构

```
public/                     前端静态页面（编译期内嵌）
  index.html                主控台
  overlay.html              直播悬浮窗（互动动态）
  gifts.html                观众侧玩法与礼物说明
src-tauri/src/
  app.rs                    窗口、托盘、布局记忆、命令注册
  commands.rs               Tauri 命令（前端唯一入口）
  douyin.rs                 抖音直播接入：签名、网关、心跳、重连
  handlers.rs               评论 / 礼物 / 点赞的统一处理与配额闸门
  game/                     游戏侧：CDP、地图、动作、进程
  narrator/                 AI 解说：文案生成、节奏、语音播放
  tts/                      GPT-SoVITS 安装与本地服务管理
  actions.rs                16 种礼物动作目录与说明
  state.rs                  全局状态与配置
docs/                       游戏 API 抓包与分级说明
```

## 说明与限制

- 抖音直播的网关协议与签名并非公开接口，抖音侧一旦调整，可能需要同步更新 `sign.rs` / `proto.rs`
- 与游戏的全部交互走 CDP，所以必须让游戏带 `--remote-debugging-port` 启动
- 聊天记录、观众归属、配置全部只落在本机，不上传任何数据
- 仅供自己的直播间做互动玩法使用，请遵守平台规则

## License

以 **GNU General Public License v3.0 或更高版本**（`GPL-3.0-or-later`）发布，全文见 [LICENSE](LICENSE)。

可以自由使用、修改、商用，但分发（包括修改后的版本）必须以同样的许可证开源，且不提供任何担保。
