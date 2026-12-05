//! 极简 WAV 解码 + 本机播放。
//!
//! GPT-SoVITS 返回的是标准 RIFF/WAVE（PCM16 或 float32），这里只解析 `fmt ` 与 `data` 块，
//! 转成 `f32` 采样后交给 rodio 播放；音量走 `Sink::set_volume`，播完即返回。

/// 播放一段 WAV。阻塞当前线程直到播完。
pub fn play(wav: &[u8], volume: f32) -> Result<(), String> {
    let pcm = decode(wav)?;
    if pcm.samples.is_empty() {
        return Err("合成语音为空".to_string());
    }
    let (_stream, handle) =
        rodio::OutputStream::try_default().map_err(|e| format!("打开音频设备失败：{e}"))?;
    let sink = rodio::Sink::try_new(&handle).map_err(|e| format!("创建播放器失败：{e}"))?;
    sink.set_volume(volume.clamp(0.0, 1.0));
    sink.append(rodio::buffer::SamplesBuffer::new(
        pcm.channels,
        pcm.sample_rate,
        pcm.samples,
    ));
    sink.sleep_until_end();
    Ok(())
}

struct Pcm {
    channels: u16,
    sample_rate: u32,
    samples: Vec<f32>,
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn decode(wav: &[u8]) -> Result<Pcm, String> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("不是有效的 WAV 数据".to_string());
    }

    let mut format = 1u16;
    let mut channels = 1u16;
    let mut sample_rate = 24_000u32;
    let mut bits = 16u16;
    let mut data: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size = u32_at(wav, pos + 4) as usize;
        let start = pos + 8;
        let end = start.saturating_add(size).min(wav.len());
        if id == b"fmt " && end.saturating_sub(start) >= 16 {
            format = u16_at(wav, start);
            channels = u16_at(wav, start + 2).max(1);
            sample_rate = u32_at(wav, start + 4).max(1);
            bits = u16_at(wav, start + 14);
        } else if id == b"data" {
            data = Some(&wav[start..end]);
        }
        // 块长度为奇数时补 1 字节对齐
        pos = start.saturating_add(size).saturating_add(size & 1);
    }

    let data = data.ok_or_else(|| "WAV 缺少 data 块".to_string())?;
    // 0xFFFE 是 WAVE_FORMAT_EXTENSIBLE，按位深判断即可
    let float = format == 3;
    let samples = if float && bits == 32 {
        data.chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]).clamp(-1.0, 1.0))
            .collect()
    } else if bits == 16 {
        data.chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32_768.0)
            .collect()
    } else if bits == 8 {
        // 8 位 WAV 是无符号
        data.iter().map(|b| (*b as f32 - 128.0) / 128.0).collect()
    } else {
        return Err(format!("暂不支持的 WAV 位深：{bits}"));
    };

    Ok(Pcm { channels: channels.max(1), sample_rate, samples })
}
