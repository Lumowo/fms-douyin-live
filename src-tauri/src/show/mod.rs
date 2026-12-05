//! 输出层：把游戏里发生的事翻译成人话，再变成声音。
//!
//! - [`narrator`]：解说文案（读事件 → 组句 → 调语音）
//! - [`tts`]：语音合成（v2 用系统 SAPI，不再打包模型）

pub mod narrator;
pub mod tts;