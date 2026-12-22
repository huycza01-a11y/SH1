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
        format!("Giao diện SCADA Sông Hỏa đang chạy tại http://{local_addr}"),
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
    let session_token = extract_session_token(&head);

    let (status, content_type, set_cookie, resp_bytes) =
        route(method, path, body, session_token.as_deref(), &rt).await;
    let cookie_hdr = match set_cookie {
        Some(c) => format!("Set-Cookie: {c}\r\n"),
        None => String::new(),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{cookie_hdr}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        resp_bytes.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&resp_bytes).await?;
    stream.flush().await
}

fn extract_session_token(headers: &str) -> Option<String> {
    for line in headers.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("x-songhoa-token") {
                let tok = v.trim();
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
            if k.trim().eq_ignore_ascii_case("cookie") {
                for part in v.split(';') {
                    if let Some((ck, cv)) = part.trim().split_once('=')
                        && ck.trim() == "songhoa_session"
                        && !cv.trim().is_empty()
                    {
                        return Some(cv.trim().to_string());
                    }
                }
            }
        }
    }
    None
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn is_authorized(rt: &Arc<SongHoaRuntime>, token: Option<&str>) -> bool {
    let cfg = rt.current_settings();
    if !cfg.security.app_lock_enabled {
        return true;
    }
    if cfg.security.password_hash.is_empty() {
        return false;
    }
    let Some(tok) = token else { return false };
    let mut mgr = rt.sessions.lock().await;
    mgr.validate_and_touch(tok, cfg.security.session_timeout_min)
}

async fn route(
    method: &str,
    path: &str,
    body: &[u8],
    token: Option<&str>,
    rt: &Arc<SongHoaRuntime>,
) -> (&'static str, &'static str, Option<String>, Vec<u8>) {
    // Public routes: UI HTML & Auth status/setup/login/logout
    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            return (
                "200 OK",
                "text/html; charset=utf-8",
                None,
                INDEX_HTML.as_bytes().to_vec(),
            );
        }
        ("GET", "/api/auth/status") => {
            let cfg = rt.current_settings();
            let configured = !cfg.security.password_hash.is_empty();
            let authenticated = is_authorized(rt, token).await;
            let lockout_sec = rt.sessions.lock().await.lockout_remaining_sec();
            let (st, ct, bytes) = json_resp(
                "200 OK",
                &json!({
                    "lock_enabled": cfg.security.app_lock_enabled,
                    "configured": configured,
                    "authenticated": authenticated,
                    "lockout_sec": lockout_sec,
                    "session_timeout_min": cfg.security.session_timeout_min,
                }),
            );
            return (st, ct, None, bytes);
        }
        ("POST", "/api/auth/setup") => {
            #[derive(Deserialize)]
            struct SetupReq {
                password: String,
            }
            let cfg_cur = rt.current_settings();
            if !cfg_cur.security.password_hash.is_empty() {
                let (st, ct, b) = json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": "Mật khẩu ứng dụng đã được thiết lập." }),
                );
                return (st, ct, None, b);
            }
            let Ok(req) = serde_json::from_slice::<SetupReq>(body) else {
                let (st, ct, b) = json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": "Dữ liệu không hợp lệ." }),
                );
                return (st, ct, None, b);
            };
            if !crate::songhoa::auth::is_valid_pin4(req.password.trim()) {
                let (st, ct, b) = json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": "Mã PIN phải gồm đúng 4 chữ số từ 0-9." }),
                );
                return (st, ct, None, b);
            }
            let salt = crate::songhoa::auth::generate_salt();
            let hash = crate::songhoa::auth::hash_password(req.password.trim(), &salt);
            let mut next = cfg_cur;
            next.security.app_lock_enabled = true;
            next.security.password_salt = salt;
            next.security.password_hash = hash;
            if let Err(rep) = rt.update_settings(next.clone(), "AuthSetup").await {
                let (st, ct, b) = json_resp(
                    "500 Internal Server Error",
                    &json!({ "ok": false, "error": rep.errors.join("; ") }),
                );
                return (st, ct, None, b);
            }
            let tok = rt
                .sessions
                .lock()
                .await
                .issue_session(next.security.session_timeout_min);
            let cookie = format!("songhoa_session={tok}; Path=/; HttpOnly; SameSite=Strict");
            let (st, ct, b) = json_resp("200 OK", &json!({ "ok": true }));
            return (st, ct, Some(cookie), b);
        }
        ("POST", "/api/auth/login") => {
            #[derive(Deserialize)]
            struct LoginReq {
                password: String,
            }
            let lockout = rt.sessions.lock().await.lockout_remaining_sec();
            if lockout > 0 {
                let (st, ct, b) = json_resp(
                    "429 Too Many Requests",
                    &json!({
                        "ok": false,
                        "lockout_sec": lockout,
                        "error": format!("Nhập sai quá nhiều lần. Vui lòng thử lại sau {lockout} giây.")
                    }),
                );
                return (st, ct, None, b);
            }
            let Ok(req) = serde_json::from_slice::<LoginReq>(body) else {
                let (st, ct, b) = json_resp(
                    "400 Bad Request",
                    &json!({ "ok": false, "error": "Dữ liệu không hợp lệ." }),
                );
                return (st, ct, None, b);
            };
            let cfg = rt.current_settings();
            if crate::songhoa::auth::verify_password(
                req.password.trim(),
                &cfg.security.password_salt,
                &cfg.security.password_hash,
            ) {
                let tok = rt
                    .sessions
                    .lock()
                    .await
                    .issue_session(cfg.security.session_timeout_min);
                rt.push_log("Auth", "info", "Mở khóa ứng dụng thành công.".into())
                    .await;
                let cookie = format!("songhoa_session={tok}; Path=/; HttpOnly; SameSite=Strict");
                let (st, ct, b) = json_resp("200 OK", &json!({ "ok": true }));
                return (st, ct, Some(cookie), b);
            }
            let lock_now = rt.sessions.lock().await.record_failure();
            rt.push_log("Auth", "warn", "Đăng nhập ứng dụng thất bại (sai mật khẩu).".into())
                .await;
            let err_msg = if lock_now > 0 {
                format!("Sai mật khẩu 5 lần liên tiếp. Đã tạm khóa {lock_now} giây.")
            } else {
                "Mật khẩu không đúng. Vui lòng kiểm tra lại.".to_string()
            };
            let (st, ct, b) = json_resp(
                "401 Unauthorized",
                &json!({ "ok": false, "lockout_sec": lock_now, "error": err_msg }),
            );
            return (st, ct, None, b);
        }
        ("POST", "/api/auth/logout") => {
            if let Some(tok) = token {
                rt.sessions.lock().await.revoke(tok);
            }
            let cookie = "songhoa_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict".to_string();
            let (st, ct, b) = json_resp("200 OK", &json!({ "ok": true }));
            return (st, ct, Some(cookie), b);
        }
        _ => {}
    }

    // All remaining /api/* endpoints require an active authenticated session
    if !is_authorized(rt, token).await {
        let (st, ct, b) = json_resp(
            "401 Unauthorized",
            &json!({ "ok": false, "locked": true, "error": "Ứng dụng đang khóa. Vui lòng nhập mật khẩu." }),
        );
        return (st, ct, None, b);
    }

    // Authenticated change-password endpoint
    if method == "POST" && path == "/api/auth/change-password" {
        #[derive(Deserialize)]
        struct ChangeReq {
            current_password: String,
            new_password: String,
        }
        let Ok(req) = serde_json::from_slice::<ChangeReq>(body) else {
            let (st, ct, b) = json_resp(
                "400 Bad Request",
                &json!({ "ok": false, "error": "Dữ liệu không hợp lệ." }),
            );
            return (st, ct, None, b);
        };
        if !crate::songhoa::auth::is_valid_pin4(req.new_password.trim()) {
            let (st, ct, b) = json_resp(
                "400 Bad Request",
                &json!({ "ok": false, "error": "Mã PIN mới phải gồm đúng 4 chữ số từ 0-9." }),
            );
            return (st, ct, None, b);
        }
        let mut cfg = rt.current_settings();
        if !cfg.security.password_hash.is_empty()
            && !crate::songhoa::auth::verify_password(
                req.current_password.trim(),
                &cfg.security.password_salt,
                &cfg.security.password_hash,
            )
        {
            let (st, ct, b) = json_resp(
                "401 Unauthorized",
                &json!({ "ok": false, "error": "Mật khẩu hiện tại không đúng." }),
            );
            return (st, ct, None, b);
        }
        let salt = crate::songhoa::auth::generate_salt();
        let hash = crate::songhoa::auth::hash_password(req.new_password.trim(), &salt);
        cfg.security.password_salt = salt;
        cfg.security.password_hash = hash;
        if let Err(rep) = rt.update_settings(cfg.clone(), "ChangePassword").await {
            let (st, ct, b) = json_resp(
                "500 Internal Server Error",
                &json!({ "ok": false, "error": rep.errors.join("; ") }),
            );
            return (st, ct, None, b);
        }
        let mut mgr = rt.sessions.lock().await;
        mgr.revoke_all();
        let tok = mgr.issue_session(cfg.security.session_timeout_min);
        let cookie = format!("songhoa_session={tok}; Path=/; HttpOnly; SameSite=Strict");
        let (st, ct, b) = json_resp(
            "200 OK",
            &json!({ "ok": true, "message": "Đã đổi mật khẩu mở ứng dụng thành công!" }),
        );
        return (st, ct, Some(cookie), b);
    }

    let (st, ct, bytes) = route_protected(method, path, body, rt).await;
    (st, ct, None, bytes)
}

async fn route_protected(
    method: &str,
    path: &str,
    body: &[u8],
    rt: &Arc<SongHoaRuntime>,
) -> (&'static str, &'static str, Vec<u8>) {
    match (method, path) {
        ("GET", "/api/state") => {
            let telemetry = rt.telemetry.read().await.clone();
            let alerts = rt.alerts.read().await.clone();
            let proposals = rt.proposals.read().await.clone();
            let agents = rt.agents.read().await.clone();
            let logs: Vec<_> = rt.logs.read().await.iter().take(40).cloned().collect();
            let settings = rt.current_settings();
            let payload = json!({
                "telemetry": telemetry,
                "alerts": alerts,
                "proposals": proposals,
                "agents": agents,
                "logs": logs,
                "mode": settings.system.mode,
                "simulate": rt.is_simulated(),
                "can_live": rt.desktop.is_some(),
                "server_time": now_iso(),
            });
            json_resp("200 OK", &payload)
        }
        ("GET", "/api/settings") => {
            let mut settings = rt.current_settings();
            // Never leak password hash/salt to browser JSON
            settings.security.password_salt.clear();
            settings.security.password_hash.clear();
            json_resp("200 OK", &settings)
        }
        ("POST", "/api/settings") => match serde_json::from_slice::<SongHoaSettings>(body) {
            Ok(mut new_cfg) => {
                // Preserve existing salted password hash/salt when saving general settings
                let cur = rt.current_settings();
                new_cfg.security.password_salt = cur.security.password_salt;
                new_cfg.security.password_hash = cur.security.password_hash;
                match rt.update_settings(new_cfg, "SettingsUI").await {
                    Ok(report) => json_resp("200 OK", &json!({ "ok": true, "validation": report })),
                    Err(report) => json_resp(
                        "400 Bad Request",
                        &json!({ "ok": false, "validation": report }),
                    ),
                }
            }
            Err(e) => json_resp(
                "400 Bad Request",
                &json!({ "ok": false, "error": format!("JSON không hợp lệ: {e}") }),
            ),
        },
        ("POST", "/api/settings/reset") => {
            let cur = rt.current_settings();
            let mut default_cfg = SongHoaSettings::default();
            // Keep operator's app password intact on settings reset
            default_cfg.security = cur.security;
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
        ("GET", "/api/schedule/now") => {
            let cfg = rt.current_settings();
            let (h, m, now_min) = crate::songhoa::settings::vn_clock_now();
            let active_timer = cfg
                .agent_10_pressure_timer
                .find_slot_for_minute(now_min)
                .map(|(idx, s)| json!({ "index": idx, "label": s.label, "start": s.start, "end": s.end, "default_bar": s.default_bar }));
            let active_shift = cfg
                .agent_11_raw_pump_scheduler
                .find_shift_for_minute(now_min)
                .map(|(idx, sh)| json!({ "index": idx, "start": sh.start, "end": sh.end, "pumps": sh.pumps, "transition_off": sh.transition_off, "transition_on": sh.transition_on }));
            json_resp(
                "200 OK",
                &json!({
                    "vn_time": format!("{h:02}:{m:02} (GMT+7)"),
                    "active_timer_slot": active_timer,
                    "active_pump_shift": active_shift,
                }),
            )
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
        ("POST", "/api/runtime/simulate") => {
            #[derive(Deserialize)]
            struct SimToggle {
                simulate: bool,
            }
            match serde_json::from_slice::<SimToggle>(body) {
                Ok(req) => {
                    let actual = rt.set_simulated(req.simulate);
                    rt.push_log(
                        "Runtime",
                        "info",
                        if actual {
                            "Đã chuyển sang chế độ Mô phỏng (Simulation / Test).".to_string()
                        } else {
                            "Đã chuyển sang chế độ Live Desktop Capture (<6ms).".to_string()
                        },
                    )
                    .await;
                    json_resp("200 OK", &json!({ "ok": true, "simulate": actual }))
                }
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
