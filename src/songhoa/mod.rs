pub mod agents;
pub mod auth;
pub mod discord;
pub mod events;
pub mod settings;
pub mod vision;
pub mod web;
pub mod window_tracker;

use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::config::default_config_dir;
use crate::desktop::platform_desktop;
use crate::songhoa::agents::SongHoaRuntime;
use crate::songhoa::settings::SettingsStore;

pub fn default_settings_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let exe_settings = parent.join("songhoa_settings.json");
            if exe_settings.exists() {
                return exe_settings;
            }
        }
    }
    if std::path::Path::new("songhoa_settings.json").exists() {
        if let Ok(cur) = std::env::current_dir() {
            return cur.join("songhoa_settings.json");
        }
    }
    default_config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("songhoa_settings.json")
}

pub async fn run_songhoa_studio(
    port: u16,
    settings_path: Option<PathBuf>,
    force_simulate: bool,
    open_browser: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let path = settings_path.unwrap_or_else(default_settings_path);
    let store = SettingsStore::new(&path)?;
    let initial = store.load()?;

    let (desktop, simulate) = if force_simulate {
        (None, true)
    } else {
        match platform_desktop() {
            Ok(d) => (Some(d), false),
            Err(e) => {
                tracing::warn!(
                    "Không tìm thấy màn hình desktop native ({e}) — tự động chuyển sang chế độ mô phỏng SCADA."
                );
                (None, true)
            }
        }
    };

    let rt: Arc<SongHoaRuntime> = SongHoaRuntime::new(store, initial, desktop, simulate);
    let cancel = CancellationToken::new();
    rt.spawn_agents(cancel.clone());

    let url = format!("http://127.0.0.1:{port}");
    println!("============================================================");
    println!("  SCADA SÔNG HỎA — HỆ THỐNG GIÁM SÁT TỰ ĐỘNG & BÁO CÁO DISCORD");
    println!("  Dashboard & Settings UI : {url}");
    println!("  File cài đặt (HotReload): {}", path.display());
    println!(
        "  Chế độ nguồn dữ liệu    : {}",
        if simulate {
            "Mô phỏng (Simulation / Test)"
        } else {
            "Live Desktop Capture (<6ms)"
        }
    );
    println!("  Nhấn Ctrl+C để dừng ứng dụng.");
    println!("============================================================");

    if open_browser {
        open_url_best_effort(&url);
    }

    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        cancel_sig.cancel();
    });

    web::serve_dashboard(rt, port, cancel).await?;
    Ok(())
}

fn open_url_best_effort(url: &str) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}
