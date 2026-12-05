//! 对游戏世界的操作层。
//!
//! - [`intent`]：通用写入通道，115 种 intent 走同一条路（重试、归一化）
//! - [`query`]：读通道，`sim.read` / `sim.query` / 状态快照
//! - [`camera`]：镜头跟随，让观众看见正在发生的事
//! - [`board`]：势力盘，给叠加层提供每国看点
//! - [`catalog`]：动作清单（前端菜单、礼物墙共用）
//! - [`service`]：旧版动作实现，P1 迁移到 intent 后收缩为策略层

pub mod board;
pub mod camera;
pub mod catalog;
pub mod intent;
pub mod query;
pub mod service;

pub use service::{ExecOpts, GameService, Nation};