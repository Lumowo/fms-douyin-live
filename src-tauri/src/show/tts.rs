//! 语音输出：三档可切换后端。
//!
//! - `edge`：微软 Edge 神经语音，走 WSS 直连，不装模型、不吃显存，音质接近真人。
//!   需要联网；不能克隆音色。
//! - `sovits`：本机 GPT-SoVITS 服务（默认 9880）。能克隆音色，代价是要自己部署整合包。
//! - `system`：Windows SAPI。零依赖兜底，音色机械，只在前面两档都不可用时用。
//!
//! 解说循环只认 `speak()`，换引擎不用改 `narrator`。

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// 子进程一律不开控制台窗口：直播时闪一个黑框，比不播解说还难看。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn hidden(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::state::{AppState, NarratorConfig};

/// 语音运行时状态。字段名保持与 v1 的 TTS 面板兼容。
pub struct TtsRuntime {
    /// 是否允许出声。默认开——真正的总开关是「语音播报」勾选，别让用户两头找开关。
    pub enabled: bool,
    pub speaking: bool,
    pub last_error: Option<String>,
    pub last_text: String,
}

impl Default for TtsRuntime {
    fn default() -> Self {
        Self {
            enabled: true,
            speaking: false,
            last_error: None,
            last_text: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Edge,
    Sovits,
    System,
}

impl Backend {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sovits" | "gpt-sovits" | "gpt_sovits" => Backend::Sovits,
            "system" | "sapi" => Backend::System,
            _ => Backend::Edge,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Backend::Edge => "edge",
            Backend::Sovits => "sovits",
            Backend::System => "system",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Backend::Edge => "Edge 神经语音",
            Backend::Sovits => "GPT-SoVITS（可克隆音色）",
            Backend::System => "Windows 系统语音",
        }
    }
}

pub fn backend_of(cfg: &NarratorConfig) -> Backend {
    Backend::parse(&cfg.tts_backend)
}

pub fn view(st: &AppState) -> Value {
    let rt = st.tts.lock().unwrap();
    let cfg = st.config_snapshot().narrator;
    let backend = backend_of(&cfg);
    json!({
        "engine": backend.name(),
        "backend": backend.name(),
        "backendLabel": backend.label(),
        "installed": true,
        "running": rt.enabled,
        "enabled": rt.enabled,
        "speaking": rt.speaking,
        "voice": cfg.edge_voice,
        "volume": cfg.volume,
        "speed": cfg.speed,
        "fallback": cfg.tts_fallback,
        "url": if backend == Backend::Sovits { json!(cfg.tts_url) } else { Value::Null },
        "installDir": if backend == Backend::Sovits { json!(cfg.install_dir) } else { Value::Null },
        "lastError": rt.last_error,
        "lastText": rt.last_text,
        "note": match backend {
            Backend::Edge => "Edge 神经语音：联网合成，音色可在面板切换，不能克隆音色",
            Backend::Sovits => "GPT-SoVITS：本机服务需先启动，参考音频填服务端可见的绝对路径",
            Backend::System => "系统语音：只在没有网络时用，音色机械",
        },
    })
}

/// 语音不需要「安装」。这里保留入口给旧前端，返回明确原因而不是静默成功。
pub fn spawn_install(_st: std::sync::Arc<AppState>, _version: String) -> Result<(), String> {
    Err("无需安装：Edge 神经语音联网即用，GPT-SoVITS 请自行部署后填接口地址".into())
}

pub fn cancel(_st: &AppState) {}

pub fn start_service(st: &AppState) -> Result<String, String> {
    let cfg = st.config_snapshot().narrator;
    let backend = backend_of(&cfg);
    let mut rt = st.tts.lock().unwrap();
    rt.enabled = true;
    rt.last_error = None;
    Ok(format!("已启用{}", backend.label()))
}

pub fn stop_service(st: &AppState) -> Result<(), String> {
    let mut rt = st.tts.lock().unwrap();
    rt.enabled = false;
    Ok(())
}

pub fn open_dir(st: &AppState) -> Result<(), String> {
    let cfg = st.config_snapshot().narrator;
    if backend_of(&cfg) != Backend::Sovits {
        return Err("当前后端没有素材目录".into());
    }
    Err("GPT-SoVITS 的素材目录由它自己的整合包管理".into())
}

/// 念一句话。`rate` 取 -10..10（SAPI 语义），换引擎时按比例折算。
pub async fn speak(st: &std::sync::Arc<AppState>, text: &str, rate: i32) -> Result<(), String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Ok(());
    }
    if !st.tts.lock().unwrap().enabled {
        return Ok(());
    }

    let cfg = st.config_snapshot().narrator;
    let backend = backend_of(&cfg);

    {
        let mut rt = st.tts.lock().unwrap();
        rt.speaking = true;
        rt.last_text = text.clone();
    }

    let result = match backend {
        Backend::Edge => speak_edge(&cfg, &text, rate).await,
        Backend::Sovits => speak_sovits(&cfg, &text).await,
        Backend::System => speak_system(&text, rate),
    };

    // Edge 要联网，断了不能让直播现场静音：降级到系统语音把话说完。
    let result = match result {
        Err(err) if backend == Backend::Edge && cfg.tts_fallback => {
            note_error(st, &format!("Edge 语音失败，已降级系统语音：{err}"));
            speak_system(&text, rate)
        }
        other => other,
    };

    let mut rt = st.tts.lock().unwrap();
    rt.speaking = false;
    if let Err(e) = &result {
        rt.last_error = Some(e.clone());
    }
    result
}

// ═══════════════════════════════════════════════════════════════
// Edge 神经语音
// ═══════════════════════════════════════════════════════════════

const TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
const EDGE_HOST: &str = "speech.platform.bing.com";
const CHROMIUM_FULL_VERSION: &str = "143.0.3650.75";
const EDGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0";

/// 服务端用它挡掉非 Edge 客户端。算法在 `edge_drm` 里，v2 格式是 `CS64-SHA256`。
fn sec_ms_gec() -> String {
    crate::show::edge_drm::token_now()
}

fn sech_version() -> String {
    format!("2-{CHROMIUM_FULL_VERSION}")
}

fn rand_hex(len: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| {
            let v: u8 = rng.gen_range(0..16);
            char::from_digit(v as u32, 16).unwrap_or('0')
        })
        .collect()
}

/// 服务端会看这个 cookie 判断「像不像浏览器」。
fn muid() -> String {
    rand_hex(32).to_uppercase()
}

/// JS `new Date().toString()` 的样子，微软那边按这个解析。
fn js_date() -> String {
    chrono::Utc::now()
        .format("%a %b %d %Y %H:%M:%S GMT+0000 (Coordinated Universal Time)")
        .to_string()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// -10..10 → -40%..+40%，再乘 `speed`（0.5–2.0）。
fn edge_rate_percent(rate: i32, speed: f64) -> i32 {
    let base = (rate.clamp(-10, 10) as f64) * 4.0;
    let scaled = base * speed.clamp(0.5, 2.0);
    scaled.round().clamp(-90.0, 90.0) as i32
}

async fn edge_synth(cfg: &NarratorConfig, text: &str, rate: i32) -> Result<Vec<u8>, String> {
    let voice = if cfg.edge_voice.trim().is_empty() {
        "zh-CN-YunxiNeural"
    } else {
        cfg.edge_voice.trim()
    };

    let url = format!(
        "wss://{host}/consumer/speech/synthesize/readaloud/edge/v1?TrustedClientToken={token}&ConnectionId={cid}&Sec-MS-GEC={gec}&Sec-MS-GEC-Version={secver}",
        host = EDGE_HOST,
        token = TRUSTED_CLIENT_TOKEN,
        cid = rand_hex(32),
        gec = sec_ms_gec(),
        secver = sech_version(),
    );

    let mut request = url
        .into_client_request()
        .map_err(|e| format!("构建语音请求失败：{e}"))?;
    {
        let headers = request.headers_mut();
        headers.insert("Pragma", "no-cache".parse().unwrap());
        headers.insert("Cache-Control", "no-cache".parse().unwrap());
        headers.insert(
            "Origin",
            "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold"
                .parse()
                .unwrap(),
        );
        headers.insert("Accept-Language", "en-US,en;q=0.9".parse().unwrap());
        headers.insert("Accept-Encoding", "gzip, deflate, br".parse().unwrap());
        headers.insert("Sec-WebSocket-Version", "13".parse().unwrap());
        headers.insert(
            "Cookie",
            format!("muid={};", muid())
                .parse()
                .map_err(|_| "cookie 无效")?,
        );
        headers.insert("User-Agent", EDGE_UA.parse().map_err(|_| "UA 无效")?);
    }

    let (mut ws, _resp) = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| "连接语音服务超时（12 秒）".to_string())?
    .map_err(|e| match e {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            let status = resp.status();
            let body = resp
                .body()
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).to_string())
                .unwrap_or_default();
            let body = body.chars().take(300).collect::<String>();
            format!("HTTP {status}：{body}")
        }
        other => format!("连接语音服务失败：{other}"),
    })?;

    let config_msg = format!(
        "X-Timestamp:{date}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n{body}",
        date = js_date(),
        body = r#"{"context":{"synthesis":{"audio":{"metadataoptions":{"sentenceBoundaryEnabled":"false","wordBoundaryEnabled":"false"},"outputFormat":"audio-24khz-48kbitrate-mono-mp3"}}}}"#
    );
    ws.send(Message::Text(config_msg.into()))
        .await
        .map_err(|e| format!("发送语音配置失败：{e}"))?;

    let pct = edge_rate_percent(rate, cfg.speed);
    let ssml = format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='en-US'>\
         <voice name='{voice}'><prosody pitch='+0Hz' rate='{pct:+}%' volume='+0%'>{text}</prosody></voice></speak>",
        voice = voice,
        pct = pct,
        text = xml_escape(text)
    );
    let ssml_msg = format!(
        "X-RequestId:{rid}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{date}Z\r\nPath:ssml\r\n\r\n{ssml}",
        rid = rand_hex(32),
        date = js_date(),
        ssml = ssml
    );
    ws.send(Message::Text(ssml_msg.into()))
        .await
        .map_err(|e| format!("发送语音文本失败：{e}"))?;

    let mut audio: Vec<u8> = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let msg = match tokio::time::timeout_at(deadline, ws.next()).await {
            Err(_) => return Err("语音合成超时（20 秒）".to_string()),
            Ok(None) => break,
            Ok(Some(Err(e))) => return Err(format!("语音流中断：{e}")),
            Ok(Some(Ok(m))) => m,
        };
        match msg {
            Message::Binary(data) => {
                // 前两个字节是大端头长度，头里有 Path:audio 才是正文音频
                if data.len() < 2 {
                    continue;
                }
                let header_len = u16::from_be_bytes([data[0], data[1]]) as usize;
                if data.len() < 2 + header_len {
                    continue;
                }
                let header = String::from_utf8_lossy(&data[2..2 + header_len]).to_string();
                if header.contains("Path:audio") {
                    audio.extend_from_slice(&data[2 + header_len..]);
                }
            }
            Message::Text(txt) => {
                if txt.as_str().contains("Path:turn.end") {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    let _ = ws.close(None).await;

    if audio.is_empty() {
        return Err("语音服务没有返回音频（音色名可能不对）".to_string());
    }
    Ok(audio)
}

async fn speak_edge(cfg: &NarratorConfig, text: &str, rate: i32) -> Result<(), String> {
    let audio = edge_synth(cfg, text, rate).await?;
    let path = temp_file("mp3");
    tokio::fs::write(&path, &audio)
        .await
        .map_err(|e| format!("写临时音频失败：{e}"))?;
    let vol = cfg.volume_level();
    tokio::task::spawn_blocking(move || play_file(&path, vol))
        .await
        .map_err(|e| format!("播放线程异常：{e}"))?
}

// ═══════════════════════════════════════════════════════════════
// GPT-SoVITS（可选）
// ═══════════════════════════════════════════════════════════════

async fn speak_sovits(cfg: &NarratorConfig, text: &str) -> Result<(), String> {
    if cfg.tts_url.trim().is_empty() {
        return Err("还没填 GPT-SoVITS 接口地址".into());
    }
    if cfg.ref_audio.trim().is_empty() {
        return Err("还没填参考音频路径（克隆音色需要）".into());
    }
    let payload = json!({
        "text": text,
        "text_lang": cfg.text_lang,
        "ref_audio_path": cfg.ref_audio,
        "prompt_text": cfg.prompt_text,
        "prompt_lang": cfg.prompt_lang,
        "text_split_method": "cut5",
        "batch_size": 1,
        "media_type": "wav",
        "streaming_mode": false,
    });
    let resp = reqwest::Client::new()
        .post(cfg.tts_url.trim())
        .timeout(std::time::Duration::from_secs(60))
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("连不上 GPT-SoVITS：{e}"))?;
    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "GPT-SoVITS 返回 {code}：{}",
            body.chars().take(160).collect::<String>()
        ));
    }
    let audio = resp
        .bytes()
        .await
        .map_err(|e| format!("读音频失败：{e}"))?
        .to_vec();
    if audio.is_empty() {
        return Err("GPT-SoVITS 返回了空音频".into());
    }
    let path = temp_file("wav");
    tokio::fs::write(&path, &audio)
        .await
        .map_err(|e| format!("写临时音频失败：{e}"))?;
    let vol = cfg.volume_level();
    tokio::task::spawn_blocking(move || play_file(&path, vol))
        .await
        .map_err(|e| format!("播放线程异常：{e}"))?
}

/// 连一下服务，只为告诉用户「通没通」。
pub async fn probe_sovits(cfg: &NarratorConfig) -> Value {
    if cfg.tts_url.trim().is_empty() {
        return json!({ "ok": false, "error": "还没填接口地址" });
    }
    let client = reqwest::Client::new();
    match client
        .get(cfg.tts_url.trim())
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            // /tts 只接受 POST，GET 回 405 也说明服务在跑
            let message = if status < 500 {
                "服务在线（能连上 9880 端口）".to_string()
            } else {
                format!("服务返回 HTTP {status}，可能还在启动中")
            };
            json!({ "ok": status < 500, "status": status, "message": message, "url": cfg.tts_url })
        }
        Err(err) => json!({ "ok": false, "error": err.to_string(), "url": cfg.tts_url }),
    }
}

// ═══════════════════════════════════════════════════════════════
// 系统语音（兜底）
// ═══════════════════════════════════════════════════════════════

fn speak_system(text: &str, rate: i32) -> Result<(), String> {
    speak_blocking(text, rate.clamp(-10, 10))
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
        rate = rate,
        text = ps_quote(text)
    );

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded_command(&script)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hidden(&mut cmd);
    let out = cmd.output().map_err(|e| format!("启动系统语音失败: {e}"))?;

    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { "系统语音执行失败".into() } else { err })
    }
}

// ═══════════════════════════════════════════════════════════════
// 播放与临时文件
// ═══════════════════════════════════════════════════════════════

static TTS_SEQ: AtomicU64 = AtomicU64::new(0);
/// 正在播放的 PowerShell 播放器进程号，0 表示空闲。新解说进来要能打断旧句子。
static PLAYER_PID: AtomicU32 = AtomicU32::new(0);

fn temp_file(ext: &str) -> PathBuf {
    let seq = TTS_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("fms-tts-{}-{}.{ext}", std::process::id(), seq))
}

/// 掐掉当前正在念的句子。直播里新解说必须能盖掉旧的，否则会越说越慢。
pub fn stop_playback() {
    let pid = PLAYER_PID.swap(0, Ordering::SeqCst);
    if pid != 0 {
        let mut kill = Command::new("taskkill");
        kill.args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hidden(&mut kill);
        let _ = kill.status();
    }
}

/// 起一个 MediaPlayer 子进程播放（能解 mp3 和 wav），立刻返回，不等播完。
/// 播完（或被打断）后由后台线程删掉临时文件。
fn play_file(path: &PathBuf, volume: f32) -> Result<(), String> {
    stop_playback();

    let vol = format!("{:.3}", volume.clamp(0.0, 1.0));
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationCore
$p = New-Object System.Windows.Media.MediaPlayer
try {{ $p.Volume = {vol} }} catch {{}}
$p.Open([uri]{path})
$sw = [Diagnostics.Stopwatch]::StartNew()
while (-not $p.NaturalDuration.HasTimeSpan -and $sw.ElapsedMilliseconds -lt 6000) {{ Start-Sleep -Milliseconds 40 }}
if (-not $p.NaturalDuration.HasTimeSpan) {{ throw '无法解析音频时长' }}
$p.Play()
$sw.Restart()
$limit = [int]($p.NaturalDuration.TimeSpan.TotalMilliseconds + 1500)
while ($p.Position -lt $p.NaturalDuration.TimeSpan -and $sw.ElapsedMilliseconds -lt $limit) {{ Start-Sleep -Milliseconds 50 }}
$p.Close()"#,
        vol = vol,
        path = ps_quote(&path.to_string_lossy()),
    );

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded_command(&script)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hidden(&mut cmd);
    let child = cmd.spawn().map_err(|e| format!("启动播放器失败：{e}"))?;

    let pid = child.id();
    PLAYER_PID.store(pid, Ordering::SeqCst);

    let file = path.clone();
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
        // 被打断时文件可能还被占着，删不掉就算了，%TEMP% 会自己清
        for _ in 0..6 {
            if std::fs::remove_file(&file).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
        if PLAYER_PID.load(Ordering::SeqCst) == pid {
            PLAYER_PID.store(0, Ordering::SeqCst);
        }
    });

    Ok(())
}

/// 供解说循环判断「上一句还在念吗」，避免叠音。
pub fn is_speaking(st: &AppState) -> bool {
    st.tts.lock().unwrap().speaking
}

/// 记录一次播放失败，供面板展示（不打断解说）
pub fn note_error(st: &AppState, err: &str) {
    st.tts.lock().unwrap().last_error = Some(err.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gec_has_v2_shape() {
        let gec = sec_ms_gec();
        let parts: Vec<&str> = gec.split('-').collect();
        assert_eq!(parts.len(), 2, "签名格式应为 CS64-SHA256");
        assert_eq!(parts[0].len(), 16);
        assert_eq!(parts[1].len(), 64);
    }

    #[test]
    fn rate_scales_with_speed() {
        assert_eq!(edge_rate_percent(0, 1.0), 0);
        assert_eq!(edge_rate_percent(5, 1.0), 20);
        assert_eq!(edge_rate_percent(5, 2.0), 40);
        assert_eq!(edge_rate_percent(-10, 1.0), -40);
        assert_eq!(edge_rate_percent(99, 1.0), 40); // clamp
    }

    /// 真连一次微软服务。网络不通时这个 test 会被跳过（打印原因），不误报失败。
    #[tokio::test]
    async fn edge_synth_reaches_service() {
        let cfg = NarratorConfig::default();
        match edge_synth(&cfg, "北狄宣战了西凉，边境三道防线一夜失守。", 0).await {
            Ok(audio) => {
                assert!(audio.len() > 2000, "音频太短：{} 字节", audio.len());
                let out = std::env::temp_dir().join("fms-tts-sample.mp3");
                let _ = std::fs::write(&out, &audio);
                println!("OK {} bytes -> {}", audio.len(), out.display());
            }
            Err(err) => println!("SKIP edge 合成失败（可能是网络）：{err}"),
        }
    }

    fn write_silence_wav(path: &PathBuf, seconds: f32) -> std::io::Result<()> {
        let rate: u32 = 16_000;
        let samples = (rate as f32 * seconds) as u32;
        let data_len = samples * 2;
        let mut buf = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_len).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&rate.to_le_bytes());
        buf.extend_from_slice(&(rate * 2).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_len.to_le_bytes());
        buf.extend(std::iter::repeat(0u8).take(data_len as usize));
        std::fs::write(path, buf)
    }

    /// 新解说要能打断旧句子：连播两次不能报错，且第二次要顶掉第一次。
    #[test]
    fn playback_can_be_interrupted() {
        let a = temp_file("wav");
        write_silence_wav(&a, 3.0).expect("写测试音频失败");
        play_file(&a, 0.05).expect("第一次播放启动失败");
        assert_ne!(PLAYER_PID.load(Ordering::SeqCst), 0, "播放器进程号应已记录");

        std::thread::sleep(std::time::Duration::from_millis(700));
        play_file(&a, 0.05).expect("打断后重启播放失败");

        std::thread::sleep(std::time::Duration::from_millis(400));
        stop_playback();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(PLAYER_PID.load(Ordering::SeqCst), 0, "停止后应回到空闲");
        let _ = std::fs::remove_file(&a);
    }
}