#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Arc;
    use std::sync::mpsc;

    use deskdive::config::default_config_dir;
    use deskdive::desktop::platform_desktop;
    use deskdive::songhoa::agents::SongHoaRuntime;
    use deskdive::songhoa::default_settings_path;
    use deskdive::songhoa::settings::SettingsStore;
    use deskdive::songhoa::web;
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;
    use wry::{WebContext, WebViewBuilder};

    let cancel = CancellationToken::new();
    let cancel_bg = cancel.clone();
    let (port_tx, port_rx) = mpsc::channel::<u16>();

    // Start 12-agent engine & local HTTP server on a background Tokio thread.
    // Tries port 7860 first and falls back to any free local port so launching never hangs.
    std::thread::spawn(move || {
        let rt_tokio = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt_tokio.block_on(async move {
            let path = default_settings_path();
            let store = SettingsStore::new(&path).expect("settings store");
            let initial = store.load().expect("load settings");
            let desktop = platform_desktop().ok();

            let listener = match TcpListener::bind("127.0.0.1:7860").await {
                Ok(l) => l,
                Err(_) => TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind local port"),
            };
            let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(7860);

            let runtime: Arc<SongHoaRuntime> = SongHoaRuntime::new(store, initial, desktop, true);
            runtime.spawn_agents(cancel_bg.clone());
            let _ = port_tx.send(bound_port);
            let _ = web::serve_dashboard_on_listener(runtime, listener, cancel_bg).await;
        });
    });

    let port = port_rx.recv().unwrap_or(7860);

    let event_loop = EventLoop::new();
    let icon = build_skydive_window_icon();
    let window = WindowBuilder::new()
        .with_title("SCADA Sông Hỏa — Giám Sát Tự Động & Báo Cáo Discord")
        .with_inner_size(LogicalSize::new(1360.0, 840.0))
        .with_min_inner_size(LogicalSize::new(960.0, 620.0))
        .with_window_icon(icon)
        .build(&event_loop)?;

    // Store WebView2 cache in user AppData so the exe runs smoothly from any folder
    let webview_dir = default_config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("webview2_cache");
    let _ = std::fs::create_dir_all(&webview_dir);
    let mut web_context = WebContext::new(Some(webview_dir));

    let url = format!("http://127.0.0.1:{port}");
    let _webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_background_color((238, 246, 255, 255))
        .with_url(&url)
        .build(&window)?;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            cancel.cancel();
            *control_flow = ControlFlow::Exit;
        }
    });
}

#[cfg(target_os = "windows")]
fn build_skydive_window_icon() -> Option<tao::window::Icon> {
    let size: u32 = 64;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let nx = x as f32 / size as f32;
            let ny = y as f32 / size as f32;
            let r = (56.0 * (1.0 - nx) + 3.0 * nx) as u8;
            let g = (189.0 * (1.0 - ny) + 105.0 * ny) as u8;
            let b = (248.0 * (1.0 - ny) + 161.0 * ny) as u8;
            let dx = nx - 0.5;
            let dy_arc = ny - 0.42;
            let in_canopy = dy_arc < 0.0
                && (dx * dx / 0.14 + dy_arc * dy_arc / 0.055) <= 1.0
                && ny > 0.22;
            let dy_node = ny - 0.72;
            let in_node = (dx * dx + dy_node * dy_node) <= 0.006;
            if in_canopy || in_node {
                rgba.extend_from_slice(&[255, 255, 255, 255]);
            } else {
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
    }
    tao::window::Icon::from_rgba(rgba, size, size).ok()
}

#[cfg(not(target_os = "windows"))]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    deskdive::songhoa::run_songhoa_studio(7860, None, false, true).await
}
