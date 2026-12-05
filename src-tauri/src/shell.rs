//! 桌面壳系统集成：开机自启（HKCU Run 注册表项）。
//! 通过系统自带的 reg.exe 读写，不引入额外依赖。

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "FMS互动台";

#[cfg(windows)]
fn reg_command() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("reg");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(windows)]
pub fn autostart_enabled() -> bool {
    let Ok(out) = reg_command().args(["query", RUN_KEY, "/v", VALUE_NAME]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    // 形如：    FMS互动台    REG_SZ    "C:\...\fms-live.exe"
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find(|line| line.contains("REG_SZ") || line.contains("REG_EXPAND_SZ"))
        .map(|line| {
            let rest = line
                .split_once("REG_SZ")
                .or_else(|| line.split_once("REG_EXPAND_SZ"))
                .map(|(_, value)| value)
                .unwrap_or("");
            !rest.trim().is_empty()
        })
        .unwrap_or(false)
}

#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let data = format!("\"{}\"", exe.display());
        let out = reg_command()
            .args(["add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &data, "/f"])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    } else {
        let out = reg_command()
            .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
            .output()
            .map_err(|e| e.to_string())?;
        // 本来就不存在时视为成功
        if out.status.success() || !autostart_enabled() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
}

#[cfg(not(windows))]
pub fn autostart_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_autostart(_enabled: bool) -> Result<(), String> {
    Err("当前系统不支持开机自启设置".to_string())
}
