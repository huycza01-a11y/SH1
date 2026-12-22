use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::desktop::CaptureRequest;
use crate::songhoa::agents::{SimScenario, SongHoaRuntime};
use crate::songhoa::discord::{DiscordTarget, send_discord_message, trigger_voice_alert};
use crate::songhoa::events::{ControlCommand, now_iso};
use crate::songhoa::settings::{RoiRect, SongHoaSettings};
use crate::songhoa::vision::{classify_pump_hsv, crop_roi, encode_png};

const INDEX_HTML: &str = include_str!("ui.html");

pub async fn serve_dashboard(
    rt: Arc<SongHoaRuntime>,
    port: u16,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    let addr = format!("127.0.0.1:{port}");
    let listener = TcpListener::bind(&addr).await?;
    rt.push_log(
        "Dashboard",
        "info",
        format!("Giao diện SCADA Sông Hỏa đang chạy tại http://{addr}"),
    )
    .await;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let runtime = Arc::clone(&rt);
                tokio::spawn(async move {
                    let _ = handle_connection(stream, runtime).await;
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
            let proposals = rt.proposals.read().await.clone();
            let agents = rt.agents.read().await.clone();
            let logs: Vec<_> = rt.logs.read().await.iter().cloned().collect();
            let settings = rt.current_settings();
            let payload = json!({
                "telemetry": telemetry,
                "alerts": alerts,
                "proposals": proposals,
                "agents": agents,
                "logs": logs,
                "mode": settings.system.mode,
                "simulate": rt.simulate || rt.desktop.is_none(),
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
            match rt.update_settings(default_cfg.clone(), "ResetDefaults").await {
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
                store.recent_audits(80)
            };
            json_resp("200 OK", &json!({ "records": records }))
        }
        ("GET", "/api/frame.png") => {
            // Capture fresh frame if live desktop exists, else return cached or generated preview canvas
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
            // Generate a clean 1280x720 SCADA reference layout canvas when running headless/simulate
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
                        json_resp(
                            "200 OK",
                            &json!({
                                "ok": true,
                                "size": [crop.width(), crop.height()],
                                "detail": format!("Đã cắt ROI {}x{}px tại {:?} — sẵn sàng cho Vision OCR.", crop.width(), crop.height(), req.roi)
                            }),
                        )
                    }
                }
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e.to_string() })),
            }
        }
        ("POST", "/api/control/request") => {
            #[derive(Deserialize)]
            struct CtrlReq {
                reason: Option<String>,
                command: ControlCommand,
            }
            match serde_json::from_slice::<CtrlReq>(body) {
                Ok(req) => {
                    let reason = req
                        .reason
                        .unwrap_or_else(|| "Lệnh thủ công từ Dashboard".to_string());
                    let prop = rt
                        .submit_control_request("Dashboard", reason, req.command)
                        .await;
                    json_resp("200 OK", &json!({ "ok": true, "proposal": prop }))
                }
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e.to_string() })),
            }
        }
        ("POST", "/api/control/approve") => {
            #[derive(Deserialize)]
            struct IdReq {
                id: String,
            }
            match serde_json::from_slice::<IdReq>(body) {
                Ok(req) => match rt.approve_proposal(&req.id, "Operator").await {
                    Ok(prop) => json_resp("200 OK", &json!({ "ok": true, "proposal": prop })),
                    Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e })),
                },
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e.to_string() })),
            }
        }
        ("POST", "/api/control/reject") => {
            #[derive(Deserialize)]
            struct IdReq {
                id: String,
            }
            match serde_json::from_slice::<IdReq>(body) {
                Ok(req) => match rt.reject_proposal(&req.id, "Operator").await {
                    Ok(prop) => json_resp("200 OK", &json!({ "ok": true, "proposal": prop })),
                    Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e })),
                },
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e.to_string() })),
            }
        }
        ("POST", "/api/agents/toggle") => {
            #[derive(Deserialize)]
            struct ToggleReq {
                id: String,
                enabled: bool,
            }
            match serde_json::from_slice::<ToggleReq>(body) {
                Ok(req) => match rt.toggle_agent(&req.id, req.enabled, "Dashboard").await {
                    Ok(()) => json_resp("200 OK", &json!({ "ok": true })),
                    Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e })),
                },
                Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e.to_string() })),
            }
        }
        ("POST", "/api/kill-switch") => {
            rt.activate_kill_switch("Dashboard Kill Switch").await;
            json_resp("200 OK", &json!({ "ok": true }))
        }
        ("POST", "/api/ack") => {
            rt.acknowledge_alerts("Dashboard Operator").await;
            json_resp("200 OK", &json!({ "ok": true }))
        }
        ("POST", "/api/discord/test-message") => {
            let cfg = rt.current_settings();
            match send_discord_message(
                &rt.http,
                &cfg.discord,
                DiscordTarget::Alert,
                "🔔 **[TEST]** Kết nối Discord từ Ứng dụng SCADA Sông Hỏa Agent hoạt động bình thường!",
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
            match trigger_voice_alert(
                &rt.http,
                &cfg.discord,
                "Kiểm tra âm thanh cảnh báo hệ thống cấp nước Sông Hỏa. Kết nối thoại hoạt động bình thường.",
            )
            .await
            {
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
            Err(e) => json_resp("400 Bad Request", &json!({ "ok": false, "error": e.to_string() })),
        },
        _ => json_resp(
            "404 Not Found",
            &json!({ "error": format!("Not found: {method} {path}") }),
        ),
    }
}

fn json_resp<T: serde::Serialize>(status: &'static str, value: &T) -> (&'static str, &'static str, Vec<u8>) {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    (status, "application/json; charset=utf-8", bytes)
}

/// Renders a crisp 1280x720 synthetic SCADA layout preview for Tab 6 ROI calibration when running
/// in simulation/headless mode without a live display.
fn render_simulated_scada_canvas(snap: &crate::songhoa::events::TelemetrySnapshot) -> image::RgbaImage {
    use image::{Rgba, RgbaImage};
    let mut img = RgbaImage::from_pixel(1280, 720, Rgba([226, 232, 240, 255]));

    let mut fill_rect = |x0: u32, y0: u32, w: u32, h: u32, color: Rgba<u8>| {
        for y in y0..(y0 + h).min(img.height()) {
            for x in x0..(x0 + w).min(img.width()) {
                img.put_pixel(x, y, color);
            }
        }
    };

    // Header bar
    fill_rect(0, 0, 1280, 46, Rgba([30, 58, 138, 255]));
    // Zone 1 Raw water tank (amber water + 3 pumps)
    fill_rect(120, 240, 190, 210, Rgba([217, 119, 6, 255]));
    let pump_color = |st: crate::songhoa::events::PumpStatus| match st {
        crate::songhoa::events::PumpStatus::Running => Rgba([22, 196, 72, 255]),
        crate::songhoa::events::PumpStatus::Stopped => Rgba([220, 38, 38, 255]),
        crate::songhoa::events::PumpStatus::Alarm => Rgba([245, 195, 20, 255]),
        crate::songhoa::events::PumpStatus::Unknown => Rgba([100, 116, 139, 255]),
    };
    fill_rect(155, 385, 34, 48, pump_color(snap.pump_p0101));
    fill_rect(200, 385, 34, 48, pump_color(snap.pump_p0102));
    fill_rect(245, 385, 34, 48, pump_color(snap.pump_p0103));

    // Zone 2 FM21 black box
    fill_rect(330, 280, 75, 42, Rgba([15, 23, 42, 255]));
    // Zone 3 pH51 display
    fill_rect(470, 480, 82, 28, Rgba([15, 23, 42, 255]));
    // Zone 4 NoxPlayer Tiandy camera window + green LCD
    fill_rect(735, 185, 380, 260, Rgba([12, 16, 22, 255]));
    fill_rect(900, 300, 155, 58, Rgba([34, 197, 94, 255]));
    // Zone 5 Clo710
    fill_rect(960, 500, 75, 28, Rgba([15, 23, 42, 255]));
    // Zone 6 PS7016 / SV
    fill_rect(1015, 545, 95, 48, Rgba([15, 23, 42, 255]));
    // Zone 7 Login & Zone 8 Control toolbar icons
    fill_rect(200, 625, 48, 48, Rgba([37, 99, 235, 255]));
    fill_rect(365, 625, 48, 48, Rgba([13, 148, 136, 255]));

    img
}
