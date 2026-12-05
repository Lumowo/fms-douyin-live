//! 对外连接层：与游戏（CDP / 进程 / 地图）和抖音直播间的通信。

pub mod cdp;
pub mod douyin;
pub mod maps;
pub mod process;
pub mod proto;
pub mod sign;