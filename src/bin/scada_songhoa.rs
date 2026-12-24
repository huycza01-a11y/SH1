use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use deskdive::desktop::platform_desktop;
use deskdive::songhoa::agents::SongHoaRuntime;
use deskdive::songhoa::default_settings_path;
use deskdive::songhoa::settings::SettingsStore;
use deskdive::songhoa::web;

fn open_browser_window(url: &str) {
    // 1. Try launching Microsoft Edge in standalone App Mode (native borderless desktop window)
    let edge_paths = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    for p in edge_paths {
        if std::path::Path::new(p).exists() {
            if std::process::Command::new(p)
                .args([&format!("--app={url}"), "--window-size=1360,840"])
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }

    // 2. Try launching Google Chrome in standalone App Mode
    let chrome_paths = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    for p in chrome_paths {
        if std::path::Path::new(p).exists() {
            if std::process::Command::new(p)
                .args([&format!("--app={url}"), "--window-size=1360,840"])
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }

    // 3. Fallback: Open in default browser
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(url)
            .spawn();
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Set panic hook so any crash is logged to scada_crash.log
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("LỖI KHỞI CHẠY SCADA SÔNG HỎA:\n{info}");
        let _ = std::fs::write("scada_crash.log", &msg);
        eprintln!("{msg}");
    }));

    println!("========================================================================");
    println!("     HỆ THỐNG GIÁM SÁT & ĐIỀU HÀNH SCADA SÔNG HỎA (v2.5.0)");
    println!("     CYBER HYDRO-AEGIS CORE — 100% OFFLINE LOCAL INTELLIGENCE");
    println!("========================================================================");

    let path = default_settings_path();
    println!("* File cài đặt (Hot-Reload) : {}", path.display());

    let store = match SettingsStore::new(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("* Cảnh báo tạo store ({e}) — sử dụng cấu hình mặc định.");
            SettingsStore::new(std::path::Path::new("songhoa_settings.json"))?
        }
    };
    let initial = store.load().unwrap_or_default();
    let desktop = platform_desktop().ok();

    let listener = match TcpListener::bind("127.0.0.1:7860").await {
        Ok(l) => l,
        Err(_) => TcpListener::bind("127.0.0.1:0").await?,
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(7860);
    let url = format!("http://127.0.0.1:{port}");

    println!("* Cổng máy chủ cục bộ        : {url}");
    println!("* Đang mở giao diện điều hành: Cửa sổ Desktop GUI Window...");
    println!("* Trạng thái kết nối Discord : {}", initial.system.discord_webhook_url);
    println!("========================================================================");
    println!("  Hệ thống đang chạy giám sát... Nhấn Ctrl+C để dừng.");
    println!("========================================================================\n");

    let cancel = CancellationToken::new();
    let runtime: Arc<SongHoaRuntime> = SongHoaRuntime::new(store, initial, desktop, true);
    runtime.spawn_agents(cancel.clone());

    // Automatically open the native UI window in App mode
    open_browser_window(&url);

    // Run the HTTP server
    let _ = web::serve_dashboard_on_listener(runtime, listener, cancel).await;

    Ok(())
}
