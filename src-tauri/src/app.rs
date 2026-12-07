//! Tauri 桌面壳：窗口创建、托盘、单实例、日志。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{
    image::Image,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::PageLoadEvent,
    window::Color,
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Url, WebviewUrl, WebviewWindowBuilder,
};

use crate::state::AppState;

/// 所有窗口必须用同一套 WebView2 参数：同一个用户数据目录下参数不一致，
/// 后建的窗口会直接创建失败（0x8007139F）。所以音效自动播放这条要四个窗口一起给。
const BROWSER_ARGS: &str = "--autoplay-policy=no-user-gesture-required";
const TRAY_ICON: &[u8] = include_bytes!("../icons/32x32.png");
const WINDOW_ICON: &[u8] = include_bytes!("../icons/128x128.png");

/// 注入到各窗口的桥接脚本：供互动面板 / 礼物说明调用窗口尺寸接口。
const SHELL_SCRIPT: &str = r#"
(function () {
  if (window.__FMS_BRIDGE__) return;
  window.__FMS_BRIDGE__ = true;
  function invoke(cmd, args) {
    try {
      if (!window.__TAURI_INTERNALS__) return Promise.resolve();
      return window.__TAURI_INTERNALS__.invoke(cmd, args || {});
    } catch (error) {
      return Promise.resolve();
    }
  }
  window.fms = {
    win: {
      minimize: function () { return invoke('win_minimize'); },
      toggleMaximize: function () { return invoke('win_toggle_maximize'); },
      close: function () { return invoke('win_close'); },
      setSize: function (width, height) { return invoke('win_set_size', { width: width, height: height }); }
    },
    overlay: { close: function () { return invoke('overlay_close'); } },
    gifts: { close: function () { return invoke('gifts_close'); } },
    board: { close: function () { return invoke('board_close'); } }
  };
})();
"#;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static LAST_LAYOUT_SAVE: Mutex<Option<Instant>> = Mutex::new(None);
/// 浮窗恢复完成前不要写 open 列表，否则启动瞬间的窗口事件会把记录清空
static RESTORED_FLOATING: AtomicBool = AtomicBool::new(false);

// ═══════════════════════════════════════════════════════════════
// 日志
// ═══════════════════════════════════════════════════════════════

pub(crate) fn log_line(message: impl AsRef<str>) {
    let text = message.as_ref();
    println!("{text}");
    if let Some(path) = LOG_PATH.get() {
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(file, "[{}] {text}", chrono::Utc::now().to_rfc3339());
        }
    }
}

fn prepare_paths() -> Option<PathBuf> {
    let config_path = if cfg!(debug_assertions) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().map(|p| p.to_path_buf());
        let data_dir = root.clone().map(|p| p.join("data")).unwrap_or_else(|| PathBuf::from("data"));
        let _ = DATA_DIR.set(data_dir.clone());
        let _ = LOG_PATH.set(data_dir.join("app.log"));
        root.map(|p| p.join("config.json"))
    } else {
        let appdata = std::env::var("APPDATA").unwrap_or_else(|_| String::from("."));
        let base = PathBuf::from(appdata).join("FMS互动台");
        let _ = std::fs::create_dir_all(&base);
        let data_dir = base.join("data");
        let _ = std::fs::create_dir_all(&data_dir);
        let _ = DATA_DIR.set(data_dir.clone());
        let _ = LOG_PATH.set(data_dir.join("app.log"));
        Some(base.join("config.json"))
    };
    config_path
}

// ═══════════════════════════════════════════════════════════════
// 窗口布局持久化（简化版）
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct WindowBox { x: i32, y: i32, width: u32, height: u32, maximized: bool }

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct WindowLayout {
    main: Option<WindowBox>,
    overlay: Option<WindowBox>,
    gifts: Option<WindowBox>,
    board: Option<WindowBox>,
    /// 关闭程序时还开着的浮窗（下次启动照原样摆回来）
    open: Vec<String>,
}

fn layout_path() -> PathBuf {
    DATA_DIR.get().cloned().unwrap_or_else(|| PathBuf::from("data")).join("window-state.json")
}

fn load_layout() -> WindowLayout {
    std::fs::read_to_string(layout_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_layout(app: &AppHandle, force: bool) {
    if !force {
        let mut last = LAST_LAYOUT_SAVE.lock().unwrap();
        if last.is_some_and(|at| at.elapsed() < Duration::from_millis(800)) { return; }
        *last = Some(Instant::now());
    }
    let mut layout = load_layout();
    for label in ["main", "overlay", "gifts", "board"] {
        if let Some(w) = app.get_webview_window(label) {
            // 最小化时 outer_position 会返回 -32000 之类的无效值，跳过以免覆盖正确布局
            if w.is_minimized().unwrap_or(false) { continue; }
            let Ok(max) = w.is_maximized() else { continue };
            let (x, y, width, height) = if max {
                (0, 0, 0, 0)
            } else {
                let p = w.outer_position().unwrap_or(PhysicalPosition::new(0, 0));
                let s = w.outer_size().unwrap_or(PhysicalSize::new(800, 600));
                // 过滤异常坐标/尺寸，避免把坏值写回
                if s.width < 200 || s.height < 100 { continue; }
                if p.x <= -30000 || p.y <= -30000 { continue; }
                (p.x, p.y, s.width, s.height)
            };
            let box_ = WindowBox { x, y, width, height, maximized: max };
            let slot = match label {
                "main" => &mut layout.main,
                "overlay" => &mut layout.overlay,
                "board" => &mut layout.board,
                _ => &mut layout.gifts,
            };
            *slot = Some(box_);
        }
    }
    if RESTORED_FLOATING.load(Ordering::SeqCst) {
        layout.open = ["overlay", "gifts", "board", "subtitle"]
            .into_iter()
            .filter(|label| app.get_webview_window(label).is_some())
            .map(|label| label.to_string())
            .collect();
    }
    if let Ok(text) = serde_json::to_string_pretty(&layout) {
        let _ = std::fs::write(layout_path(), format!("{text}\n"));
    }
}

/// 判断保存的窗口左上角是否落在某个显示器可见范围内
fn rect_visible_on_any_monitor(window: &tauri::WebviewWindow, x: i32, y: i32) -> bool {
    let Ok(monitors) = window.available_monitors() else { return true };
    if monitors.is_empty() { return true; }
    for monitor in monitors {
        let mp = monitor.position();
        let ms = monitor.size();
        let left = mp.x;
        let top = mp.y;
        let right = left + ms.width as i32;
        let bottom = top + ms.height as i32;
        let probe_x = x.saturating_add(48);
        let probe_y = y.saturating_add(24);
        if probe_x >= left && probe_x < right && probe_y >= top && probe_y < bottom {
            return true;
        }
    }
    false
}

fn apply_layout(window: &tauri::WebviewWindow, saved: Option<&WindowBox>) {
    let Some(saved) = saved else { return; };
    if saved.maximized {
        let _ = window.maximize();
        return;
    }
    if saved.width < 200 || saved.height < 100 { return; }
    if saved.x <= -30000 || saved.y <= -30000 { return; }
    if !rect_visible_on_any_monitor(window, saved.x, saved.y) {
        // 上次位置已不在任何显示器内（拔掉副屏或坏值），保持默认位置
        return;
    }
    let _ = window.set_position(PhysicalPosition::new(saved.x, saved.y));
    let _ = window.set_size(PhysicalSize::new(saved.width, saved.height));
}

fn webview_data_dir() -> PathBuf {
    let dir = DATA_DIR.get().cloned().unwrap_or_else(|| PathBuf::from("data")).join("webview2");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

// ═══════════════════════════════════════════════════════════════
// 窗口创建
// ═══════════════════════════════════════════════════════════════

fn create_main_window(app: &AppHandle) -> Result<(), String> {
    let icon = Image::from_bytes(WINDOW_ICON).map_err(|e| e.to_string())?;
    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("架空地图模拟器 · 互动控制台")
        .icon(icon).map_err(|e| e.to_string())?
        .inner_size(1180.0, 760.0)
        .min_inner_size(940.0, 620.0)
        .decorations(false)
        // 与页面底色一致，避免 WebView 首帧前的深色闪屏
        .background_color(Color(245, 246, 248, 255))
        .data_directory(webview_data_dir())
        // 解说的音效是程序自动播的，没有用户点击，必须关掉自动播放限制
        .additional_browser_args(BROWSER_ARGS)
        .initialization_script(SHELL_SCRIPT)
        // 页面渲染完成前不显示窗口，避免看到未绘制的黑底
        .visible(false)
        .on_page_load(|w, payload| {
            log_line(format!("main page_load: {:?}", payload.event()));
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let _ = w.show();
                let _ = w.set_focus();
            }
        })
        .build()
        .map_err(|e| e.to_string())?;
    apply_layout(&window, load_layout().main.as_ref());
    Ok(())
}

fn show_main(app: &AppHandle) {
    for _ in 0..20 {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.show();
            let _ = w.set_focus();
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub(crate) fn open_overlay(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let icon = Image::from_bytes(WINDOW_ICON).map_err(|e| e.to_string())?;
    let window = WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App("overlay.html".into()))
        .title("互动面板")
        .icon(icon).map_err(|e| e.to_string())?
        .inner_size(340.0, 620.0)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(true)
        .min_inner_size(260.0, 260.0)
        .shadow(false)
        .data_directory(webview_data_dir())
        .additional_browser_args(BROWSER_ARGS)
        .initialization_script(SHELL_SCRIPT)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;

    // 恢复上次位置；没有记录时贴到屏幕左下角
    if let Some(saved) = load_layout().overlay.as_ref() {
        apply_layout(&window, Some(saved));
    } else if let Ok(Some(monitor)) = window.primary_monitor() {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let x = area.position.x + (48.0 * scale).round() as i32;
        let y = area.position.y + area.size.height as i32 - (620.0 * scale).round() as i32;
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
    let _ = window.show();
    let _ = window.set_focus();
    Ok(())
}

/// 抖音登录窗：内嵌浏览器里扫码登录，登录后的 Cookie 由 `api_douyin_cookie_pull` 读出来。
/// 用独立标签，不占主界面；关掉窗口不影响已经拿到的 Cookie。
pub(crate) fn open_douyin_login(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("douyin-login") {
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let icon = Image::from_bytes(WINDOW_ICON).map_err(|e| e.to_string())?;
    let url = Url::parse("https://www.douyin.com/").map_err(|e| e.to_string())?;
    let window = WebviewWindowBuilder::new(app, "douyin-login", WebviewUrl::External(url))
        .title("登录抖音 · 扫码后回到互动台")
        .icon(icon).map_err(|e| e.to_string())?
        .inner_size(1000.0, 780.0)
        .min_inner_size(720.0, 560.0)
        .data_directory(webview_data_dir())
        .additional_browser_args(BROWSER_ARGS)
        .build()
        .map_err(|e| e.to_string())?;
    let _ = window.set_focus();
    Ok(())
}
/// 解说字幕条：贴在屏幕底部居中的一条透明窗，给 OBS 当「低三分之一」字幕用。
/// 鼠标穿透——它压在游戏画面上，不能妨碍操作。
pub(crate) fn open_subtitle(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("subtitle") {
        let _ = w.show();
        return Ok(());
    }
    const BAR_W: f64 = 1100.0;
    const BAR_H: f64 = 160.0;
    let icon = Image::from_bytes(WINDOW_ICON).map_err(|e| e.to_string())?;
    let window = WebviewWindowBuilder::new(app, "subtitle", WebviewUrl::App("subtitle.html".into()))
        .title("解说字幕条")
        .icon(icon).map_err(|e| e.to_string())?
        .inner_size(BAR_W, BAR_H)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(false)
        .data_directory(webview_data_dir())
        .additional_browser_args(BROWSER_ARGS)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;
    let _ = window.set_ignore_cursor_events(true);
    if let Ok(Some(monitor)) = window.primary_monitor() {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let w = (BAR_W * scale).round() as i32;
        let h = (BAR_H * scale).round() as i32;
        let gap = (36.0 * scale).round() as i32;
        let x = area.position.x + (area.size.width as i32 - w) / 2;
        let y = area.position.y + area.size.height as i32 - h - gap;
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
    let _ = window.show();
    Ok(())
}

pub(crate) fn open_gifts(app: &AppHandle) -> Result<(), String> {    if let Some(w) = app.get_webview_window("gifts") {
        let _ = w.show();
        return Ok(());
    }
    let icon = Image::from_bytes(WINDOW_ICON).map_err(|e| e.to_string())?;
    let window = WebviewWindowBuilder::new(app, "gifts", WebviewUrl::App("gifts.html".into()))
        .title("玩法与礼物说明")
        .icon(icon).map_err(|e| e.to_string())?
        .inner_size(320.0, 480.0)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(true)
        .min_inner_size(260.0, 260.0)
        .shadow(false)
        .data_directory(webview_data_dir())
        .additional_browser_args(BROWSER_ARGS)
        .initialization_script(SHELL_SCRIPT)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;

    // 恢复上次位置；没有记录时贴到屏幕右上角
    if let Some(saved) = load_layout().gifts.as_ref() {
        apply_layout(&window, Some(saved));
    } else if let Ok(Some(monitor)) = window.primary_monitor() {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let margin = (48.0 * scale).round() as i32;
        let width = (320.0 * scale).round() as i32;
        let x = area.position.x + area.size.width as i32 - width - margin;
        let y = area.position.y + margin;
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
    let _ = window.show();
    Ok(())
}

/// 势力盘：给观众看各国排名的一栏（OBS 浏览器源也可直接指向 board.html）
pub(crate) fn open_board(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("board") {
        let _ = w.show();
        return Ok(());
    }
    let icon = Image::from_bytes(WINDOW_ICON).map_err(|e| e.to_string())?;
    let window = WebviewWindowBuilder::new(app, "board", WebviewUrl::App("board.html".into()))
        .title("势力盘")
        .icon(icon).map_err(|e| e.to_string())?
        .inner_size(300.0, 520.0)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(true)
        .min_inner_size(220.0, 200.0)
        .shadow(false)
        .data_directory(webview_data_dir())
        .additional_browser_args(BROWSER_ARGS)
        .initialization_script(SHELL_SCRIPT)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;

    // 恢复上次位置；没有记录时贴在屏幕右侧、礼物说明下方
    if let Some(saved) = load_layout().board.as_ref() {
        apply_layout(&window, Some(saved));
    } else if let Ok(Some(monitor)) = window.primary_monitor() {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let margin = (48.0 * scale).round() as i32;
        let width = (300.0 * scale).round() as i32;
        let x = area.position.x + area.size.width as i32 - width - margin;
        let y = area.position.y + margin + (480.0 * scale).round() as i32 + (16.0 * scale).round() as i32;
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
    let _ = window.show();
    Ok(())
}

// ═══════════════════════════════════════════════════════════════
// 托盘
// ═══════════════════════════════════════════════════════════════

fn create_tray(app: &AppHandle) -> Result<(), String> {
    let show = MenuItem::with_id(app, "show", "打开控制台", true, None::<&str>).map_err(|e| e.to_string())?;
    let overlay = MenuItem::with_id(app, "overlay", "打开互动面板", true, None::<&str>).map_err(|e| e.to_string())?;
    let gifts = MenuItem::with_id(app, "gifts", "打开玩法与礼物说明", true, None::<&str>).map_err(|e| e.to_string())?;
    let board = MenuItem::with_id(app, "board", "打开势力盘", true, None::<&str>).map_err(|e| e.to_string())?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>).map_err(|e| e.to_string())?;
    let menu = Menu::with_items(app, &[&show, &overlay, &gifts, &board, &quit]).map_err(|e| e.to_string())?;

    TrayIconBuilder::new()
        .icon(Image::from_bytes(TRAY_ICON).map_err(|e| e.to_string())?)
        .tooltip("FMS互动台（后台运行中）")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "overlay" => { let _ = open_overlay(app); }
            "gifts" => { let _ = open_gifts(app); }
            "board" => { let _ = open_board(app); }
            "quit" => { save_layout(app, true); app.exit(0); }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)
        .map_err(|e| e.to_string())?;
    Ok(())
}

// ═══════════════════════════════════════════════════════════════
// 单实例（简化版：用命名互斥量）
// ═══════════════════════════════════════════════════════════════

#[cfg(windows)]
fn claim_single_instance(app: AppHandle) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject, INFINITE,
    };

    fn wide(name: &str) -> Vec<u16> {
        std::ffi::OsStr::new(name).encode_wide().chain(std::iter::once(0)).collect()
    }

    let mutex_name = wide("Local\\FMS-Live-Instance-Mutex");
    let wake_name = wide("Local\\FMS-Live-Instance-Wake");

    unsafe {
        let guard = CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr());
        if guard.is_null() {
            return;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // 已有实例：唤醒它的控制台后退出
            let wake = CreateEventW(std::ptr::null(), 0, 0, wake_name.as_ptr());
            if !wake.is_null() {
                SetEvent(wake);
            }
            std::process::exit(0);
        }
        let wake = CreateEventW(std::ptr::null(), 0, 0, wake_name.as_ptr());
        if wake.is_null() {
            return;
        }
        let raw = wake as usize;
        std::thread::spawn(move || loop {
            let result = WaitForSingleObject(raw as *mut core::ffi::c_void, INFINITE);
            if result != 0 {
                break;
            }
            show_main(&app);
        });
        // 互斥量句柄随进程存活，这里只是保留引用
        let _ = guard;
    }
}

#[cfg(not(windows))]
fn claim_single_instance(_app: AppHandle) {}

// ═══════════════════════════════════════════════════════════════
// 入口
// ═══════════════════════════════════════════════════════════════

pub fn run() {
    let config_path = prepare_paths();
    if let Err(err) = run_inner(config_path) {
        log_line(format!("启动失败：{err}"));
        std::process::exit(1);
    }
}

fn run_inner(config_path: Option<PathBuf>) -> Result<(), String> {
    log_line("纯 Tauri 2 架构启动".to_string());
    let state = AppState::new(config_path);

    tauri::Builder::default()
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            // 窗口控制
            crate::cmd::win_minimize,
            crate::cmd::win_toggle_maximize,
            crate::cmd::win_close,
            crate::cmd::win_start_drag,
            crate::cmd::win_set_size,
            crate::cmd::overlay_open,
            crate::cmd::overlay_close,
            crate::cmd::subtitle_open,
            crate::cmd::subtitle_close,
            crate::cmd::gifts_open,
            crate::cmd::gifts_close,
            crate::cmd::board_open,
            crate::cmd::board_close,
            // 业务 API
            crate::cmd::api_state,
            crate::cmd::api_comment,
            crate::cmd::api_gift,
            crate::cmd::api_action_test,
            crate::cmd::api_like,
            crate::cmd::api_like_reward,
            crate::cmd::api_game_launch,
            crate::cmd::api_changes,
            crate::cmd::api_gifts,
            crate::cmd::api_gifts_set,
            crate::cmd::api_gifts_remove,
            crate::cmd::api_reconnect,
            crate::cmd::api_maps,
            crate::cmd::api_map_load,
            crate::cmd::api_douyin_start,
            crate::cmd::api_douyin_stop,
            crate::cmd::api_douyin_login,
            crate::cmd::api_douyin_cookie_pull,
            crate::cmd::api_shell,
            crate::cmd::api_shell_set,
            // AI 解说
            crate::cmd::api_narrator,
            crate::cmd::api_narrator_set,
            crate::cmd::api_narrator_test,
            crate::cmd::api_narrator_clear,
            // GPT-SoVITS 安装与语音服务
            crate::cmd::api_tts_status,
            crate::cmd::api_tts_install,
            crate::cmd::api_tts_cancel,
            crate::cmd::api_tts_start,
            crate::cmd::api_tts_stop,
            crate::cmd::api_tts_open_dir,
            crate::cmd::api_tts_probe,
            // v2 新通道
            crate::cmd::api_intent,
            crate::cmd::api_ready,
            crate::cmd::api_board,
            crate::cmd::api_nation_detail,
            crate::cmd::api_board_snapshot,
            crate::cmd::api_camera,
            crate::cmd::api_camera_release,
            crate::cmd::api_rules,
            crate::cmd::api_rules_set,
        ])
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if window.label() == "main" { api.prevent_close(); let _ = window.hide(); }
                save_layout(window.app_handle(), true);
            }
            tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                save_layout(window.app_handle(), false);
            }
            tauri::WindowEvent::Destroyed => {
                save_layout(window.app_handle(), true);
            }
            _ => {}
        })
        .setup(move |app| {
            claim_single_instance(app.handle().clone());
            state.inject_app_handle(app.handle().clone());
            log_line("setup: 已注入 app_handle".to_string());

            // 每 3 秒探活一次，掉线自动重连，并同步世界代号
            let probe = state.clone();
            tauri::async_runtime::spawn(async move {
                crate::live::ensure_connected(&probe).await;
                loop {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    crate::live::ensure_connected(&probe).await;
                }
            });

            // AI 解说后台循环：拉事件、生成解说词、GPT-SoVITS 播报
            {
                let narr = state.clone();
                tauri::async_runtime::spawn(async move {
                    crate::show::narrator::run_loop(narr).await;
                });
            }

            // 按配置自动以调试端口启动游戏
            if state.config_snapshot().auto_start_game {
                let st = state.clone();
                tauri::async_runtime::spawn(async move {
                    if !st.game.bridge.is_connected().await {
                        log_line("按配置自动启动游戏…".to_string());
                        let cfg = st.config_snapshot();
                        if let Err(err) = crate::link::process::launch_game(&cfg.game_exe, cfg.debug_port, false).await {
                            log_line(format!("自动启动游戏失败：{err}"));
                        }
                    }
                });
            }

            create_main_window(app.handle())?;
            log_line("setup: 主窗口已创建".to_string());
            // 上次关程序时开着的浮窗，按记录摆回来：直播中途重启不用再一个个点
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1000));
                    let saved = load_layout().open;
                    for label in saved {
                        let opened = match label.as_str() {
                            "overlay" => open_overlay(&handle),
                            "gifts" => open_gifts(&handle),
                            "board" => open_board(&handle),
                            "subtitle" => open_subtitle(&handle),
                            _ => Ok(()),
                        };
                        if let Err(err) = opened {
                            log_line(format!("恢复浮窗 {label} 失败：{err}"));
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    RESTORED_FLOATING.store(true, Ordering::SeqCst);
                });
            }
            create_tray(app.handle())?;
            log_line("setup: 托盘已创建，启动完成".to_string());
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| e.to_string())?;
    Ok(())
}
