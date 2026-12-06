// 始终用 windows 子系统：不再弹黑色控制台窗口（日志照旧写入 data\app.log）
#![windows_subsystem = "windows"]

fn main() {
    fms_live::app::run();
}
