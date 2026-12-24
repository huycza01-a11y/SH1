use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::desktop::CaptureRequest;
use crate::songhoa::agents::{SimScenario, SongHoaRuntime};
use crate::songhoa::discord::{send_discord_webhook, trigger_call_oncall};
use crate::songhoa::events::{SystemState, now_iso};
use crate::songhoa::settings::{RoiRect, SongHoaSettings};
use crate::songhoa::vision::{classify_pump_hsv, crop_roi, encode_png, parse_digits_locally};

const INDEX_HTML: &str = include_str!("ui.html");

pub async fn serve_dashboard(
    rt: Arc<SongHoaRuntime>,
    port: u16,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    let addr = format!("127.0.0.1:{port}");
    let listener = TcpListener::bind(&addr).await?;
    serve_dashboard_on_listener(rt, listener, cancel).await
}

pub async fn serve_dashboard_on_listener(
    rt: Arc<SongHoaRuntime>,
    listener: TcpListener,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    let local_addr = listener.local_addr()?;
    rt.push_log(
        "Dashboard",
        "info",
        format!("Giao diện giám sát SCADA Sông Hỏa đang chạy tại http://{local_addr}"),
    )
    .await;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let _ = stream.set_nodelay(true);
                let runtime = Arc::clone(&rt);
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        handle_connection(stream, runtime),
                    ).await;
                });
            }
        }
    }
    Ok(())
}

async fn handle_connection(mut stream: TcpStream, rt: Arc<SongHoaRuntime>) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;

    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if header_end.is_none()
            && let Some(pos) = find_header_end(&buf)
        {
            header_end = Some(pos);
            let head_str = String::from_utf8_lossy(&buf[..pos]);
            for line in head_str.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
        }
        if let Some(pos) = header_end
            && buf.len() >= pos + 4 + content_length
        {
            break;
        }
        if buf.len() > 2 * 1024 * 1024 {
            break;
        }
    }

    let Some(pos) = header_end else {
        return Ok(());
    };
    let head = String::from_utf8_lossy(&buf[..pos]);
    let first_line = head.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or(raw_path);
    let body = &buf[pos + 4..];

    let (status, content_type, resp_bytes) = route(method, path, body, &rt).await;
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        resp_bytes.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&resp_bytes).await?;
    stream.flush().await
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn route(
    method: &str,
    path: &str,
    body: &[u8],
    rt: &Arc<SongHoaRuntime>,
) -> (&'static str, &'static str, Vec<u8>) {
    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => (
            "200 OK",
            "text/html; charset=utf-8",
            INDEX_HTML.as_bytes().to_vec(),
        ),
        ("GET", "/api/state") => {
            let telemetry = rt.telemetry.read().await.clone();
            let alerts = rt.alerts.read().await.clone();
            let agents = rt.agents.read().await.clone();
            let logs: Vec<_> = rt.logs.read().await.iter().take(40).cloned().collect();
            let payload = json!({
                "telemetry": telemetry,
                "alerts": alerts,
                "agents": agents,
                "logs": logs,
                "simulate": rt.is_simulated(),
                "can_live": rt.desktop.is_some(),
                "server_time": now_iso(),
            });
            json_resp("200 OK", &payload)
        }
        ("GET", "/api/settings") => {
            let settings = rt.current_settings();
            json_resp("200 OK", &settings)
        }
        ("POST", "/api/settings") => match serde_json::from_slice::<SongHoaSettings>(body) {
            Ok(new_cfg) => match rt.update_settings(new_cfg, "SettingsUI").await {
                Ok(report) => json_resp("200 OK", &json!({ "ok": true, "validation": report })),
                Err(report) => json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "validation": report }),
                ),
            },
            Err(e) => json_resp(
                "400 Bad Request",
                &json!({ "ok": false, "error": format!("JSON không hợp lệ: {e}") }),
            ),
        },
        ("POST", "/api/settings/reset") => {
            let default_cfg = SongHoaSettings::default();
            match rt
                .update_settings(default_cfg.clone(), "ResetDefaults")
                .await
            {
                Ok(report) => json_resp(
                    "200 OK",
                    &json!({ "ok": true, "settings": default_cfg, "validation": report }),
                ),
                Err(report) => json_resp(
                    "500 Internal Server Error",
                    &json!({ "ok": false, "validation": report }),
                ),
            }
        }
        ("GET", "/api/audit") => {
            let records = {
                let store = rt.store.lock().await;
                store.read_recent_audits(80).unwrap_or_default()
            };
            json_resp("200 OK", &json!({ "records": records }))
        }
        ("GET", "/api/frame.png") => {
            if let Some(desktop) = &rt.desktop
                && let Ok(obs) = desktop.observe_passive(CaptureRequest::default()).await
            {
                let frame = obs.frame.clone();
                *rt.latest_frame.write().await = Some(frame.clone());
                if let Ok(png) = encode_png(&frame) {
                    return ("200 OK", "image/png", png);
                }
            }
            if let Some(frame) = rt.latest_frame.read().await.clone()
                && let Ok(png) = encode_png(&frame)
            {
                return ("200 OK", "image/png", png);
            }
            let snap = rt.telemetry.read().await.clone();
            let img = render_simulated_scada_canvas(&snap);
            match encode_png(&img) {
                Ok(png) => ("200 OK", "image/png", png),
                Err(e) => json_resp("500 Internal Server Error", &json!({ "error": e })),
            }
        }
        ("POST", "/api/roi/preview") => {
            #[derive(Deserialize)]
            struct RoiReq {
                kind: String, // "pump" | "ocr"
                roi: RoiRect,
            }
            match serde_json::from_slice::<RoiReq>(body) {
                Ok(req) => {
                    let frame = match rt.latest_frame.read().await.clone() {
                        Some(f) => f,
                        None => {
                            let snap = rt.telemetry.read().await.clone();
                            Arc::new(render_simulated_scada_canvas(&snap))
                        }
                    };
                    let Some(crop) = crop_roi(&frame, req.roi) else {
                        return json_resp(
                            "400 Bad Request",
                            &json!({ "ok": false, "message": "Vùng ROI rỗng hoặc ngoài khung hình." }),
                        );
                    };
                    if req.kind == "pump" {
                        let (status, summary) = classify_pump_hsv(&crop);
                        json_resp(
                            "200 OK",
                            &json!({
                                "ok": true,
                                "pump_status": status,
                                "detail": summary
                            }),
                        )
                    } else {
                        let detected = parse_digits_locally(&crop);
                        json_resp(
                            "200 OK",
                            &json!({
                                "ok": true,
                                "size": [crop.width(), crop.height()],
                                "detected_numeral": detected,
                                "detail": format!("Đã cắt ROI {}x{}px — Nhận diện số nội bộ (Native CV): {:?}", crop.width(), crop.height(), detected)
                            }),
                        )
                    }
                }
                Err(e) => json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": e.to_string() }),
                ),
            }
        }
        ("POST", "/api/agents/toggle") => {
            #[derive(Deserialize)]
            struct ToggleReq {
                id: String,
                enabled: bool,
            }
            match serde_json::from_slice::<ToggleReq>(body) {
                Ok(req) => {
                    rt.toggle_agent(&req.id, req.enabled).await;
                    json_resp("200 OK", &json!({ "ok": true }))
                }
                Err(e) => json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": e.to_string() }),
                ),
            }
        }
        ("POST", "/api/runtime/simulate") => {
            #[derive(Deserialize)]
            struct SimToggle {
                simulate: bool,
            }
            match serde_json::from_slice::<SimToggle>(body) {
                Ok(req) => {
                    rt.set_simulate(req.simulate);
                    rt.push_log(
                        "Runtime",
                        "info",
                        if req.simulate {
                            "Đã chuyển sang chế độ Mô phỏng (Simulation / Test).".to_string()
                        } else {
                            "Đã chuyển sang chế độ Live Desktop Capture (<6ms).".to_string()
                        },
                    )
                    .await;
                    json_resp("200 OK", &json!({ "ok": true, "simulate": req.simulate }))
                }
                Err(e) => json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": e.to_string() }),
                ),
            }
        }
        ("POST", "/api/ack") => {
            rt.acknowledge_alerts("Dashboard Operator").await;
            json_resp("200 OK", &json!({ "ok": true }))
        }
        ("POST", "/api/discord/test-message") => {
            let cfg = rt.current_settings();
            match send_discord_webhook(
                &rt.http,
                &cfg.system.discord_webhook_url,
                "🔔 **[KIỂM TRA]** Thử nghiệm kết nối Discord Webhook từ hệ thống SCADA Sông Hỏa.",
                "Hệ Thống SCADA Sông Hỏa - Kiểm Tra",
                "Kết nối Discord Webhook hoạt động bình thường.",
                0x2ECC71,
                None,
            )
            .await
            {
                Ok(msg) => json_resp("200 OK", &json!({ "ok": true, "message": msg })),
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "message": e })),
            }
        }
        ("POST", "/api/discord/test-voice") => {
            let cfg = rt.current_settings();
            match trigger_call_oncall(
                &rt.http,
                &cfg,
                "Kiểm tra âm thanh cảnh báo hệ thống cấp nước Sông Hỏa. Kết nối trực ca hoạt động bình thường.",
            )
            .await
            {
                Ok(msg) => json_resp("200 OK", &json!({ "ok": true, "message": msg })),
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "message": e })),
            }
        }
        ("POST", "/api/report/forecast-now") => {
            match rt.trigger_daily_forecast_now().await {
                Ok(msg) => json_resp("200 OK", &json!({ "ok": true, "message": msg })),
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "message": e })),
            }
        }
        ("POST", "/api/simulate/inject") => match serde_json::from_slice::<SimScenario>(body) {
            Ok(scenario) => {
                *rt.sim_scenario.write().await = scenario;
                rt.push_log(
                    "Simulator",
                    "warn",
                    "Đã nạp kịch bản kiểm thử mới vào Vision Monitor.".to_string(),
                )
                .await;
                json_resp("200 OK", &json!({ "ok": true }))
            }
            Err(e) => json_resp(
                "400 Bad Request",
                &json!({ "ok": false, "error": e.to_string() }),
            ),
        },
        ("POST", "/api/control/force-state") => {
            #[derive(Deserialize)]
            struct StateReq {
                state: String,
            }
            match serde_json::from_slice::<StateReq>(body) {
                Ok(req) => {
                    let st = match req.state.to_lowercase().as_str() {
                        "active" => SystemState::Active,
                        "standby" => SystemState::Standby,
                        "warmup" => SystemState::Warmup,
                        "shutdownpending" | "pending" => SystemState::ShutdownPending,
                        _ => {
                            return json_resp(
                                "400 Bad Request",
                                &json!({ "ok": false, "error": "Trạng thái không hợp lệ. Chọn Active, Standby, hoặc Warmup." }),
                            );
                        }
                    };
                    rt.force_system_state(st, "Bảng Điều Khiển UI").await;
                    json_resp("200 OK", &json!({ "ok": true, "state": st }))
                }
                Err(e) => json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": e.to_string() }),
                ),
            }
        }
        ("POST", "/api/control/trigger-cam-refresh") => {
            match rt.trigger_cam_refresh_now().await {
                Ok(msg) => json_resp("200 OK", &json!({ "ok": true, "message": msg })),
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "message": e })),
            }
        }
        ("POST", "/api/control/quick-setpoints") => {
            #[derive(Deserialize)]
            struct QuickSpReq {
                low_flow_threshold_m3h: Option<f64>,
                pressure_max_bar: Option<f64>,
                ph_min: Option<f64>,
                ph_max: Option<f64>,
                clo_min_mgl: Option<f64>,
                clo_max_mgl: Option<f64>,
            }
            match serde_json::from_slice::<QuickSpReq>(body) {
                Ok(req) => {
                    match rt
                        .update_quick_setpoints(
                            req.low_flow_threshold_m3h,
                            req.pressure_max_bar,
                            req.ph_min,
                            req.ph_max,
                            req.clo_min_mgl,
                            req.clo_max_mgl,
                            "Bảng Điều Khiển UI",
                        )
                        .await
                    {
                        Ok(msg) => json_resp("200 OK", &json!({ "ok": true, "message": msg })),
                        Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e })),
                    }
                }
                Err(e) => json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": e.to_string() }),
                ),
            }
        }
        ("POST", "/api/control/shift") => {
            #[derive(Deserialize)]
            struct ShiftReq {
                shift: u8,
            }
            match serde_json::from_slice::<ShiftReq>(body) {
                Ok(req) => {
                    let desc = match req.shift {
                        1 => "Ca 1 (03:00 – 10:00) • Yêu cầu: P3 + P1",
                        2 => "Ca 2 (10:00 – 17:00) • Yêu cầu: P1 + P2",
                        3 => "Ca 3 (17:00 – 03:00) • Yêu cầu: P2 + P3",
                        _ => "Ca tùy chọn",
                    };
                    rt.acknowledge_alerts("Xác nhận đổi ca").await;
                    rt.push_log(
                        "ShiftControl",
                        "info",
                        format!("Người vận hành xác nhận lịch luân phiên: {desc}"),
                    )
                    .await;
                    json_resp(
                        "200 OK",
                        &json!({ "ok": true, "shift": req.shift, "detail": desc }),
                    )
                }
                Err(e) => json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": e.to_string() }),
                ),
            }
        }
        ("POST", "/api/control/midnight-reset-now") => {
            let msg = rt.trigger_midnight_reset_now("Bảng Điều Khiển UI").await;
            json_resp("200 OK", &json!({ "ok": true, "message": msg }))
        }
        _ => json_resp(
            "404 Not Found",
            &json!({ "error": format!("Not found: {method} {path}") }),
        ),
    }
}

fn json_resp<T: serde::Serialize>(
    status: &'static str,
    value: &T,
) -> (&'static str, &'static str, Vec<u8>) {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    (status, "application/json; charset=utf-8", bytes)
}

/// Renders a crisp 1280x720 synthetic SCADA layout preview for ROI calibration when running
/// in simulation/headless mode without a live display.
fn render_simulated_scada_canvas(
    snap: &crate::songhoa::events::TelemetrySnapshot,
) -> image::RgbaImage {
    use image::{Rgba, RgbaImage};
    let mut img = RgbaImage::from_pixel(1280, 720, Rgba([226, 232, 240, 255]));

    let mut fill_rect = |x0: u32, y0: u32, w: u32, h: u32, color: Rgba<u8>| {
        for y in y0..(y0 + h).min(img.height()) {
            for x in x0..(x0 + w).min(img.width()) {
                img.put_pixel(x, y, color);
            }
        }
    };

    // Header bar (Sky Blue)
    fill_rect(0, 0, 1280, 46, Rgba([2, 132, 199, 255]));
    // Zone 1 Raw water tank & 3 pumps (Red = Running, Green = Stopped)
    fill_rect(120, 240, 190, 210, Rgba([217, 119, 6, 255]));
    let pump_color = |st: crate::songhoa::events::PumpStatus| match st {
        crate::songhoa::events::PumpStatus::Running => Rgba([220, 38, 38, 255]), // Đỏ: Đang Chạy
        crate::songhoa::events::PumpStatus::Stopped => Rgba([22, 196, 72, 255]), // Xanh lá: Đang Dừng
        crate::songhoa::events::PumpStatus::Alarm => Rgba([245, 195, 20, 255]),
        crate::songhoa::events::PumpStatus::Unknown => Rgba([100, 116, 139, 255]),
    };
    fill_rect(155, 385, 34, 48, pump_color(snap.pump_p0101));
    fill_rect(200, 385, 34, 48, pump_color(snap.pump_p0102));
    fill_rect(245, 385, 34, 48, pump_color(snap.pump_p0103));

    // Bể chứa nước sạch 2000 m³ (Xanh lam nhạt với mực nước thực tế)
    fill_rect(580, 220, 140, 160, Rgba([30, 41, 59, 255])); // Khung bể
    let tank_pct = (snap.tank_estimated_volume_m3 / 2000.0).clamp(0.0, 1.0);
    let water_h = (150.0 * tank_pct) as u32;
    fill_rect(585, 375 - water_h, 130, water_h, Rgba([14, 165, 233, 255])); // Nước trong bể

    // Ô 2 FM02 flowmeter black box
    fill_rect(330, 280, 75, 42, Rgba([15, 23, 42, 255]));
    // Ô 3 pH51 display
    fill_rect(470, 480, 82, 28, Rgba([15, 23, 42, 255]));
    // Ô 4 NoxPlayer Tiandy camera window + green LCD
    fill_rect(760, 185, 360, 250, Rgba([12, 16, 22, 255]));
    fill_rect(900, 300, 155, 58, Rgba([34, 197, 94, 255]));
    // Ô 5 Clo710
    fill_rect(960, 500, 75, 28, Rgba([15, 23, 42, 255]));
    // Ô 6 FM710 network flow
    fill_rect(760, 545, 85, 36, Rgba([15, 23, 42, 255]));
    // Ô 7 PS7016 / SV
    fill_rect(1015, 545, 95, 48, Rgba([15, 23, 42, 255]));

    img
}
