//! 游戏进程控制：进程检测、带调试端口启动、端口等待。

use std::time::{Duration, Instant};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

const GAME_IMAGE: &str = "FantasyMapSimulator.exe";

fn silent_command(program: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 列出游戏进程 PID（tasklist CSV 解析）
pub fn list_game_pids() -> Vec<String> {
    let output = match silent_command("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {GAME_IMAGE}"), "/FO", "CSV", "/NH"])
        .output()
    {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split("\",\"").nth(1))
        .map(|id| id.trim().trim_matches('"').to_string())
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()))
        .collect()
}

pub fn game_running() -> bool {
    !list_game_pids().is_empty()
}

async fn port_open(port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(600), tokio::net::TcpStream::connect(("127.0.0.1", port))).await,
        Ok(Ok(_))
    )
}

async fn wait_port(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if port_open(port).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// 启动游戏并等待调试端口。`restart` 为真时先关闭已在运行的实例。
pub async fn launch_game(exe: &str, port: u16, restart: bool) -> Result<(), String> {
    if exe.trim().is_empty() {
        return Err("未配置游戏路径（gameExe）".to_string());
    }
    let pids = list_game_pids();
    if !pids.is_empty() {
        if !restart {
            return Err("游戏已在运行但未开启调试端口，需要重启游戏".to_string());
        }
        let mut kill = silent_command("taskkill");
        kill.args(["/IM", GAME_IMAGE, "/F"]);
        let _ = kill.output();
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    let mut cmd = std::process::Command::new(exe);
    cmd.args(["--remote-debugging-address=127.0.0.1", &format!("--remote-debugging-port={port}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().map_err(|e| format!("启动游戏失败：{e}"))?;

    if !wait_port(port, Duration::from_secs(45)).await {
        return Err("游戏已启动，但调试端口未就绪（可能仍在使用旧进程）".to_string());
    }
    Ok(())
}
