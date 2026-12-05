//! GPT-SoVITS HTTP 客户端。
//!
//! 默认对接 `api_v2.py` 的 `POST /tts`（非流式），参数与 GPT-SoVITS 官方接口一致：
//! `text` / `text_lang` / `ref_audio_path` / `prompt_text` / `prompt_lang` / `speed_factor` / `media_type`。

use std::time::Duration;

use serde_json::json;

use crate::state::NarratorConfig;

const TTS_TIMEOUT: Duration = Duration::from_secs(45);

fn pick(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 合成一段语音，返回 WAV 字节。
pub async fn synthesize(cfg: &NarratorConfig, text: &str) -> Result<Vec<u8>, String> {
    let ref_audio = cfg.ref_audio.trim();
    if ref_audio.is_empty() {
        return Err("未配置 GPT-SoVITS 参考音频路径".to_string());
    }
    let url = pick(&cfg.tts_url, "http://127.0.0.1:9880/tts");
    let body = json!({
        "text": text,
        "text_lang": pick(&cfg.text_lang, "zh"),
        "ref_audio_path": ref_audio,
        "prompt_text": cfg.prompt_text,
        "prompt_lang": pick(&cfg.prompt_lang, "zh"),
        "text_split_method": "cut5",
        "batch_size": 1,
        "media_type": "wav",
        "streaming_mode": false,
        "speed_factor": cfg.speed_factor(),
    });

    let client = reqwest::Client::builder()
        .timeout(TTS_TIMEOUT)
        .build()
        .map_err(|e| format!("创建 TTS 客户端失败：{e}"))?;
    let response = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("连接 GPT-SoVITS 失败：{e}"))?;

    let status = response.status();
    if !status.is_success() {
        let detail: String = response.text().await.unwrap_or_default().chars().take(200).collect();
        return Err(format!("GPT-SoVITS 返回 {status}：{detail}"));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("读取合成语音失败：{e}"))?
        .to_vec();
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" {
        return Err("GPT-SoVITS 未返回有效 WAV（检查参考音频与模型是否已加载）".to_string());
    }
    Ok(bytes)
}
