// FMS 互动台 · Rust 后端
// 纯 Tauri 2：所有通信走 #[tauri::command]，事件走 handle.emit()

pub mod actions;
pub mod app;
pub mod commands;
pub mod douyin;
pub mod game;
pub mod handlers;
pub mod membership;
pub mod narrator;
pub mod proto;
pub mod queue;
pub mod shell;
pub mod sign;
pub mod state;
pub mod tts;
