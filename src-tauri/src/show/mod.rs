//! 输出层：把游戏里发生的事翻译成人话，再变成声音。
//!
//! - [`narrator`]：解说文案（读事件 → 组句 → 调语音）
//! - [`tts`]：语音合成（edge 神经语音 / GPT-SoVITS / 系统语音，三档可切）
//! - [`edge_drm`]：Edge 神经语音的接口签名

pub mod edge_drm;
pub mod narrator;
pub mod tts;