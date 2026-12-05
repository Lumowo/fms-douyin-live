// FMS 互动台 v2 · Rust 后端
//
// 分层：
//   link  —— 与外部世界的连接（游戏 CDP、游戏进程、抖音 WebSocket）
//   world —— 对游戏世界的操作（意图写入、查询读取、镜头、盘面）
//   live  —— 直播输入 → 规则 → 意图（弹幕加入、礼物、点赞）
//   show  —— 对外输出（解说文案、语音）
//   cmd   —— Tauri 命令层（薄壳，只做参数转换）

pub mod app;
pub mod cmd;
pub mod link;
pub mod live;
pub mod membership;
pub mod queue;
pub mod shell;
pub mod show;
pub mod state;
pub mod world;