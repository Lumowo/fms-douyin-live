//! GPT-SoVITS 一键下载安装 + 本地语音服务管理。
//!
//! 流程：选版本 → 下载官方 Windows 整合包（.7z）→ 用 7zr.exe 解压 →
//! 找到 `api_v2.py` 所在目录 → 写回配置（安装目录 + 接口地址）→ 可选启动 `api_v2.py` 服务。
//!
//! 下载源优先 huggingface.co，失败自动回退 hf-mirror.com；进度通过 `fms-tts` 事件推给前端。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::state::AppState;

/// GPT-SoVITS 默认监听端口
pub const TTS_PORT: u16 = 9880;

const PACKAGE_HOST: &str = "https://huggingface.co/lj1995/GPT-SoVITS-windows-package/resolve/main/";
const PACKAGE_MIRROR: &str = "https://hf-mirror.com/lj1995/GPT-SoVITS-windows-package/resolve/main/";
const SEVEN_ZIPR_URL: &str = "https://www.7-zip.org/a/7zr.exe";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 可选的整合包版本
pub const PACKAGES: &[(&str, &str, &str, u64)] = &[
    ("v5", "GPT-SoVITS-v5-20261005.7z", "v5 通用版", 10_869_111_823),
    ("v5-50", "GPT-SoVITS-v5-20261005nvidia50x0.7z", "v5 50 系显卡版", 10_644_626_883),
    ("v2pro", "GPT-SoVITS-v2pro-20250604.7z", "v2Pro", 8_185_086_602),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallStatus {
    /// idle / preparing / downloading / extracting / configuring / done / failed / cancelled
    pub phase: String,
    pub received: u64,
    pub total: u64,
    pub percent: f64,
    pub message: String,
    pub error: String,
}

impl Default for InstallStatus {
    fn default() -> Self {
        Self {
            phase: "idle".to_string(),
            received: 0,
            total: 0,
            percent: 0.0,
            message: String::new(),
            error: String::new(),
        }
    }
}

#[derive(Default)]
pub struct TtsRuntime {
    pub status: InstallStatus,
    pub busy: bool,
    cancel: Option<Arc<AtomicBool>>,
    service: Option<Child>,
    service_root: String,
}

// ═══════════════════════════════════════════════════════════════
// 路径
// ═══════════════════════════════════════════════════════════════

fn local_app_data() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn data_root() -> PathBuf {
    // 用纯 ASCII 目录，避免 7zr 处理中文路径时出现编码问题
    local_app_data().join("FMS-Live")
}

pub fn default_dir() -> PathBuf {
    data_root().join("GPT-SoVITS")
}

fn seven_zipr() -> PathBuf {
    data_root().join("bin").join("7zr.exe")
}

fn resolve_dir(config_dir: &str) -> PathBuf {
    let trimmed = config_dir.trim();
    if trimmed.is_empty() {
        default_dir()
    } else {
        PathBuf::from(trimmed)
    }
}

/// 在目录中寻找含 `api_v2.py` 的整合包根目录（最多向下两层）
pub fn find_root(dir: &Path) -> Option<PathBuf> {
    if dir.join("api_v2.py").exists() {
        return Some(dir.to_path_buf());
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if path.join("api_v2.py").exists() {
            return Some(path);
        }
        if let Ok(children) = std::fs::read_dir(&path) {
            for child in children.flatten() {
                let sub = child.path();
                if sub.is_dir() && sub.join("api_v2.py").exists() {
                    return Some(sub);
                }
            }
        }
    }
    None
}

pub fn installed_root(config_dir: &str) -> Option<PathBuf> {
    find_root(&resolve_dir(config_dir))
}

// ═══════════════════════════════════════════════════════════════
// 状态
// ═══════════════════════════════════════════════════════════════

pub fn view(state: &AppState) -> Value {
    let cfg_dir = state.config_snapshot().narrator.install_dir;
    let dir = resolve_dir(&cfg_dir);

    let mut rt = state.tts.lock().unwrap();
    // 服务进程已退出则清理标记
    let exited = match rt.service.as_mut() {
        Some(child) => matches!(child.try_wait(), Ok(Some(_))),
        None => false,
    };
    if exited {
        rt.service = None;
    }
    let root = find_root(&dir);
    json!({
        "status": rt.status,
        "busy": rt.busy,
        "dir": dir.to_string_lossy(),
        "root": root.as_ref().map(|p| p.to_string_lossy().to_string()),
        "installed": root.is_some(),
        "serviceRunning": rt.service.is_some(),
        "serviceRoot": rt.service_root,
        "packages": PACKAGES.iter().map(|(key, _, label, size)| json!({
            "key": key, "label": label, "size": size,
        })).collect::<Vec<_>>(),
    })
}

fn emit(state: &AppState) {
    let status = state.tts.lock().unwrap().status.clone();
    state.emit_custom("fms-tts", status);
}

fn set_phase(state: &AppState, phase: &str, message: &str) {
    {
        let mut rt = state.tts.lock().unwrap();
        rt.status.phase = phase.to_string();
        rt.status.message = message.to_string();
        if phase != "downloading" && phase != "extracting" {
            rt.status.percent = 0.0;
        }
    }
    emit(state);
}

fn set_error(state: &AppState, error: String, cancelled: bool) {
    let mut rt = state.tts.lock().unwrap();
    rt.status.error = error.clone();
    rt.status.message = error;
    rt.status.phase = if cancelled { "cancelled".to_string() } else { "failed".to_string() };
    drop(rt);
    emit(state);
}

// ═══════════════════════════════════════════════════════════════
// 下载 / 解压
// ═══════════════════════════════════════════════════════════════

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("fms-live/0.3 (GPT-SoVITS installer)")
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("创建下载客户端失败：{e}"))
}

/// 下载大文件到 `dest`，带进度与取消。返回是否成功。
async fn download_package(
    state: &Arc<AppState>,
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let response = client()?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("连接下载源失败：{e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("下载源返回 HTTP {status}"));
    }
    let total = response.content_length().unwrap_or(0);
    {
        let mut rt = state.tts.lock().unwrap();
        rt.status.total = total;
        rt.status.received = 0;
        rt.status.percent = 0.0;
    }

    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建安装目录失败：{e}"))?;
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("创建安装包文件失败：{e}"))?;

    let mut stream = response.bytes_stream();
    let mut received = 0u64;
    let mut last_emit = Instant::now();
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_file(dest).await;
            return Err("已取消".to_string());
        }
        let chunk = chunk.map_err(|e| format!("下载中断：{e}"))?;
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
            .await
            .map_err(|e| format!("写入安装包失败：{e}"))?;
        received += chunk.len() as u64;
        if last_emit.elapsed() >= Duration::from_millis(400) {
            last_emit = Instant::now();
            let mut rt = state.tts.lock().unwrap();
            rt.status.received = received;
            rt.status.percent = if total > 0 { (received as f64 / total as f64) * 100.0 } else { 0.0 };
            drop(rt);
            emit(state);
        }
    }
    tokio::io::AsyncWriteExt::flush(&mut file)
        .await
        .map_err(|e| format!("写入安装包失败：{e}"))?;
    {
        let mut rt = state.tts.lock().unwrap();
        rt.status.received = received;
        rt.status.percent = if total > 0 { 100.0 } else { 0.0 };
    }
    emit(state);
    Ok(())
}

/// 确保 7zr.exe 存在（约 600KB）
async fn ensure_7zr(state: &AppState) -> Result<PathBuf, String> {
    let path = seven_zipr();
    if path.exists() {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建工具目录失败：{e}"))?;
    }
    let bytes = client()?
        .get(SEVEN_ZIPR_URL)
        .send()
        .await
        .map_err(|e| format!("下载 7zr.exe 失败：{e}"))?
        .bytes()
        .await
        .map_err(|e| format!("读取 7zr.exe 失败：{e}"))?;
    if bytes.len() < 100_000 {
        return Err("下载到的 7zr.exe 不完整，请检查网络".to_string());
    }
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| format!("保存 7zr.exe 失败：{e}"))?;
    let _ = state;
    Ok(path)
}

fn parse_percent(text: &str) -> Option<u32> {
    let index = text.rfind('%')?;
    let digits: String = text[..index]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse().ok()
}

/// 解压 7z 到目标目录（阻塞任务，读取 7zr 的百分比输出）
async fn extract_package(
    state: Arc<AppState>,
    seven: PathBuf,
    archive: PathBuf,
    dest: PathBuf,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&seven);
        cmd.arg("x")
            .arg(&archive)
            .arg(format!("-o{}", dest.display()))
            .arg("-y")
            .arg("-bso0")
            .arg("-bsp1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| format!("启动 7zr 失败：{e}"))?;

        if let Some(mut stdout) = child.stdout.take() {
            let mut buf = [0u8; 8192];
            let mut tail = String::new();
            let mut last_pct = u64::MAX;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    let _ = child.kill();
                    return Err("已取消".to_string());
                }
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        tail.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if let Some(pct) = parse_percent(&tail) {
                            if pct as u64 != last_pct {
                                last_pct = pct as u64;
                                let mut rt = state.tts.lock().unwrap();
                                rt.status.percent = pct as f64;
                                rt.status.message = format!("正在解压 {pct}%");
                                drop(rt);
                                emit(&state);
                            }
                        }
                        // 只保留尾部，避免无限增长
                        if tail.len() > 16_384 {
                            tail = tail.split_off(tail.len() - 128);
                        }
                    }
                    Err(_) => break,
                }
            }
        }

        let status = child.wait().map_err(|e| format!("等待解压进程失败：{e}"))?;
        if !status.success() {
            return Err(format!("解压失败（7zr 退出码 {:?}）", status.code()));
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("解压任务异常：{e}"))?
}

// ═══════════════════════════════════════════════════════════════
// 安装主流程
// ═══════════════════════════════════════════════════════════════

/// 启动后台安装任务。`version` 为 [`PACKAGES`] 里的 key。
pub fn spawn_install(state: Arc<AppState>, version: String) -> Result<(), String> {
    let package = PACKAGES
        .iter()
        .find(|(key, _, _, _)| *key == version)
        .ok_or_else(|| "未知的安装包版本".to_string())?;
    {
        let mut rt = state.tts.lock().unwrap();
        if rt.busy {
            return Err("已有安装任务在进行".to_string());
        }
        rt.busy = true;
        rt.status = InstallStatus {
            phase: "preparing".to_string(),
            message: format!("准备下载 {}", package.2),
            ..Default::default()
        };
        rt.cancel = Some(Arc::new(AtomicBool::new(false)));
    }
    emit(&state);

    tauri::async_runtime::spawn(async move {
        let cancel = state
            .tts
            .lock()
            .unwrap()
            .cancel
            .clone()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let result = run_install(state.clone(), version.clone(), cancel.clone()).await;

        let cancelled = cancel.load(Ordering::SeqCst);
        {
            let mut rt = state.tts.lock().unwrap();
            rt.busy = false;
            rt.cancel = None;
        }
        match result {
            Ok(root) => {
                {
                    let mut rt = state.tts.lock().unwrap();
                    rt.status.phase = "done".to_string();
                    rt.status.percent = 100.0;
                    rt.status.message = "安装完成，语音服务已启动".to_string();
                }
                let _ = root;
                emit(&state);
            }
            Err(err) => set_error(&state, err, cancelled),
        }
    });
    Ok(())
}

async fn run_install(
    state: Arc<AppState>,
    version: String,
    cancel: Arc<AtomicBool>,
) -> Result<String, String> {
    let (_, file, label, _) = PACKAGES
        .iter()
        .find(|(key, _, _, _)| *key == version)
        .ok_or_else(|| "未知的安装包版本".to_string())?;

    let cfg_dir = state.config_snapshot().narrator.install_dir;
    let dest = resolve_dir(&cfg_dir);
    tokio::fs::create_dir_all(&dest)
        .await
        .map_err(|e| format!("创建安装目录失败：{e}"))?;
    let archive = dest.join("package.7z");

    set_phase(&state, "preparing", "准备 7z 解压工具…");
    let seven = ensure_7zr(&state).await?;

    set_phase(&state, "downloading", &format!("开始下载 {label}（约 {:.1} GB）…", package_size(&version) as f64 / 1e9));
    // 国内直连 huggingface.co 常被阻断，优先走镜像，失败再回退官方源
    let mirror = format!("{PACKAGE_MIRROR}{file}?download=true");
    let primary = format!("{PACKAGE_HOST}{file}?download=true");
    if let Err(err) = download_package(&state, &mirror, &archive, &cancel).await {
        if cancel.load(Ordering::SeqCst) {
            return Err("已取消".to_string());
        }
        set_phase(&state, "downloading", &format!("镜像源失败（{err}），尝试官方源…"));
        download_package(&state, &primary, &archive, &cancel).await?;
    }

    set_phase(&state, "extracting", "正在解压（大包可能需要 5–20 分钟）…");
    extract_package(state.clone(), seven, archive.clone(), dest.clone(), cancel.clone()).await?;
    let _ = tokio::fs::remove_file(&archive).await;

    set_phase(&state, "configuring", "正在配置解说参数…");
    let root = find_root(&dest).ok_or_else(|| "解压完成，但未找到 api_v2.py，请检查安装包结构".to_string())?;
    let snapshot = {
        let mut cfg = state.config.lock().unwrap();
        cfg.narrator.install_dir = root.to_string_lossy().to_string();
        cfg.narrator.tts_url = format!("http://127.0.0.1:{TTS_PORT}/tts");
        cfg.clone()
    };
    state.save_config(&snapshot);

    // 自动尝试启动语音服务
    if let Err(err) = start_service(&state) {
        let mut rt = state.tts.lock().unwrap();
        rt.status.phase = "done".to_string();
        rt.status.percent = 100.0;
        rt.status.message = format!("安装完成，但语音服务启动失败：{err}");
        drop(rt);
        emit(&state);
        return Ok(root.to_string_lossy().to_string());
    }
    set_phase(&state, "done", "安装完成，语音服务已启动（首次加载模型较慢）");
    Ok(root.to_string_lossy().to_string())
}

fn package_size(version: &str) -> u64 {
    PACKAGES.iter().find(|(key, _, _, _)| *key == version).map(|(_, _, _, size)| *size).unwrap_or(0)
}

pub fn cancel(state: &AppState) {
    let guard = state.tts.lock().unwrap();
    if let Some(cancel) = guard.cancel.as_ref() {
        cancel.store(true, Ordering::SeqCst);
    }
}

// ═══════════════════════════════════════════════════════════════
// 语音服务
// ═══════════════════════════════════════════════════════════════

pub fn start_service(state: &AppState) -> Result<String, String> {
    {
        let rt = state.tts.lock().unwrap();
        if rt.service.is_some() {
            return Ok("语音服务已在运行".to_string());
        }
    }
    let cfg = state.config_snapshot().narrator;
    let root = installed_root(&cfg.install_dir)
        .ok_or_else(|| "尚未安装 GPT-SoVITS（未找到 api_v2.py）".to_string())?;

    let bundled = root.join("runtime").join("python.exe");
    let program = if bundled.exists() { bundled } else { PathBuf::from("python") };

    let log_path = data_root().join("data").join("tts.log");
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();
    let log_err = log.as_ref().and_then(|_| {
        std::fs::OpenOptions::new().create(true).append(true).open(&log_path).ok()
    });

    let mut cmd = Command::new(&program);
    cmd.current_dir(&root)
        .arg("api_v2.py")
        .arg("-a")
        .arg("127.0.0.1")
        .arg("-p")
        .arg(TTS_PORT.to_string())
        .stdin(Stdio::null())
        .stdout(log.map(Stdio::from).unwrap_or_else(Stdio::null))
        .stderr(log_err.map(Stdio::from).unwrap_or_else(Stdio::null));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = cmd.spawn().map_err(|e| format!("启动语音服务失败：{e}"))?;

    {
        let mut rt = state.tts.lock().unwrap();
        rt.service = Some(child);
        rt.service_root = root.to_string_lossy().to_string();
    }
    state.push_event(crate::state::FmsEvent::new("system", "GPT-SoVITS 语音服务已启动"));
    Ok("语音服务已启动，模型加载约需 20–60 秒".to_string())
}

pub fn stop_service(state: &AppState) -> Result<(), String> {
    {
        let mut rt = state.tts.lock().unwrap();
        if let Some(mut child) = rt.service.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        rt.service_root.clear();
    }
    state.push_event(crate::state::FmsEvent::new("system", "GPT-SoVITS 语音服务已停止"));
    Ok(())
}

/// 在资源管理器中打开安装目录
pub fn open_dir(state: &AppState) -> Result<(), String> {
    let dir = resolve_dir(&state.config_snapshot().narrator.install_dir);
    let _ = std::fs::create_dir_all(&dir);
    let mut cmd = Command::new("explorer");
    cmd.arg(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().map_err(|e| format!("打开目录失败：{e}"))?;
    Ok(())
}
