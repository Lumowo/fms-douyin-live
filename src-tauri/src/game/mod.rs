//! 游戏桥接层：CDP 通信、进程控制、动作执行。

pub mod actions;
pub mod cdp;
pub mod maps;
pub mod process;

pub use actions::{ExecOpts, GameService, Nation};
pub use cdp::CdpBridge;
pub use maps::SaveEntry;
