//! 语音输出：改用 Windows 内置 SAPI（System.Speech）。
//!
//! v1 的 GPT-SoVITS 一键安装要下几百 MB、装 7z、起本地 HTTP 服务、占 9880 端口，
//! 换来的是「音色可定制」——但直播里观众更在意「有没有解说」，不是「像不像某个人」。
//! 所以 v2 直接用系统语音：零安装、零端口、零失败率，音色可在 Windows 设置里换。

use std::process::{Command, Stdio};

use serde_json::{json, Value};

use crate::state::AppState;

/// 语音运行时状态。字段名保持与 v1 的 TTS 面板兼容。
#[derive(Default)]
pub struct TtsRuntime {
    pub enabled: bool,
    pub speaking: bool,
    pub last_error: Option<String>,
    pub last_text: String,
}

pub fn view(st: &AppState) -> Value {
    let rt = st.tts.lock().unwrap();
    let cfg = st.config_snapshot().narrator;
    json!({
        "engine": "system-sapi",
        "installed": true,
        "running": rt.enabled,
        "enabled": rt.enabled,
        "speaking": rt.speaking,
        "voice": cfg.voice,
        "volume": cfg.volume,
        "speed": cfg.speed,
        "lastError": rt.last_error,
        "lastText": rt.last_text,
        "installDir": Value::Null,
        "url": Value::Null,
        "note": "v2 使用 Windows 系统语音，音色可在「设置 → 时间和语言 → 语音」中更换",
    })
}

/// v1 的安装入口。v2 不需要安装，返回明确原因而不是静默成功。
pub fn spawn_install(_st: std::sync::Arc<AppState>, _version: String) -> Result<(), String> {
    Err("v2 已改用 Windows 系统语音，无需安装 GPT-SoVITS".into())
}

pub fn cancel(_st: &AppState) {}

pub fn start_service(st: &AppState) -> Result<String, String> {
    let mut rt = st.tts.lock().unwrap();
    rt.enabled = true;
    rt.last_error = None;
    Ok("已启用系统语音".into())
}

pub fn stop_service(st: &AppState) -> Result<(), String> {
    let mut rt = st.tts.lock().unwrap();
    rt.enabled = false;
    Ok(())
}

pub fn open_dir(_st: &AppState) -> Result<(), String> {
    Err("系统语音没有素材目录".into())
}

/// 念一句话。`rate` 取 -10..10（SAPI 语义）。
/// 阻塞调用放到线程池，不卡 tokio 运行时。
pub async fn speak(st: &std::sync::Arc<AppState>, text: &str, rate: i32) -> Result<(), String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Ok(());
    }
    if !st.tts.lock().unwrap().enabled {
        return Ok(());
    }

    {
        let mut rt = st.tts.lock().unwrap();
        rt.speaking = true;
        rt.last_text = text.clone();
    }

    let rate = rate.clamp(-10, 10);
    let result = tokio::task::spawn_blocking(move || speak_blocking(&text, rate))
        .await
        .map_err(|e| format!("语音线程异常: {e}"))?;

    let mut rt = st.tts.lock().unwrap();
    rt.speaking = false;
    if let Err(e) = &result {
        rt.last_error = Some(e.clone());
    }
    result
}

/// 把脚本按 UTF-16LE 编码后 base64，走 `-EncodedCommand`。
/// 这样中文文案不经过控制台代码页，绝不出乱码。
fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64(&bytes)
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn speak_blocking(text: &str, rate: i32) -> Result<(), String> {
    // 优先挑中文音色；找不到就用默认音色（英文音色念中文会很怪，但不会崩）
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$s.Rate = {rate}
try {{
  $v = $s.GetInstalledVoices() | Where-Object {{ $_.Enabled -and $_.VoiceInfo.Culture.Name -like 'zh*' }} | Select-Object -First 1
  if ($v) {{ $s.SelectVoice($v.VoiceInfo.Name) }}
}} catch {{}}
$s.Speak({text})
$s.Dispose()"#,
        text = ps_quote(text)
    );

    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded_command(&script)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("启动系统语音失败: {e}"))?;

    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { "系统语音执行失败".into() } else { err })
    }
}

/// 供解说循环判断「上一句还在念吗」，避免叠音。
pub fn is_speaking(st: &AppState) -> bool {
    st.tts.lock().unwrap().speaking
}

/// 记录一次播放失败，供面板展示（不打断解说）
pub fn note_error(st: &AppState, err: &str) {
    st.tts.lock().unwrap().last_error = Some(err.to_string());
}