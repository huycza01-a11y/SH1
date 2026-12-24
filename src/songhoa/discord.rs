use reqwest::Client;
use serde_json::json;

use crate::songhoa::events::{SystemState, TelemetrySnapshot};
use crate::songhoa::settings::{SongHoaSettings, vn_clock_now};

/// Gửi thông điệp / cảnh báo lên Discord Webhook với Rich Embed màu sắc chuẩn Section 6:
/// - CRITICAL: Đỏ (0xE74C3C)
/// - WARNING: Cam/Vàng (0xF39C12)
/// - INFO: Xanh (0x2ECC71)
pub async fn send_discord_webhook(
    client: &Client,
    webhook_url: &str,
    content: &str,
    embed_title: &str,
    embed_desc: &str,
    color: u32,
    attachment_png: Option<(&str, Vec<u8>)>,
) -> Result<String, String> {
    let url = webhook_url.trim();
    if url.is_empty() {
        return Err("Chưa cài đặt Discord Webhook URL.".into());
    }

    if let Some((filename, bytes)) = attachment_png {
        let boundary = "---------------------------songhoascada7890123456";
        let payload = json!({
            "content": content,
            "embeds": [{
                "title": embed_title,
                "description": embed_desc,
                "color": color,
                "image": {
                    "url": format!("attachment://{filename}")
                }
            }]
        });

        let mut body = Vec::new();
        // Part 1: payload_json
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"payload_json\"\r\n");
        body.extend_from_slice(b"Content-Type: application/json; charset=utf-8\r\n\r\n");
        body.extend_from_slice(payload.to_string().as_bytes());
        body.extend_from_slice(b"\r\n");

        // Part 2: file attachment
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"files[0]\"; filename=\"{filename}\"\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(b"Content-Type: image/png\r\n\r\n");
        body.extend_from_slice(&bytes);
        body.extend_from_slice(b"\r\n");

        // Terminating boundary
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

        let res = client
            .post(url)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| format!("Lỗi gửi Discord multipart: {e}"))?;

        if res.status().is_success() || res.status().as_u16() == 204 {
            Ok("Gửi cảnh báo kèm ảnh crop ROI thành công.".into())
        } else {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            Err(format!("Discord Webhook lỗi {status}: {body}"))
        }
    } else {
        let body = json!({
            "content": content,
            "embeds": [{
                "title": embed_title,
                "description": embed_desc,
                "color": color
            }]
        });

        let res = client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Lỗi gửi Discord: {e}"))?;

        if res.status().is_success() || res.status().as_u16() == 204 {
            Ok("Gửi thông điệp Discord thành công.".into())
        } else {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            Err(format!("Discord Webhook lỗi {status}: {body}"))
        }
    }
}

/// Định dạng bản tin báo cáo định kỳ theo đúng mẫu Section 6
pub fn format_periodic_report(snap: &TelemetrySnapshot, cfg: &SongHoaSettings) -> String {
    let state_str = match snap.system_state {
        SystemState::Active => "ACTIVE",
        SystemState::ShutdownPending => "SHUTDOWN_PENDING",
        SystemState::Standby => "STANDBY (Tắt đêm)",
        SystemState::Warmup => "WARMUP (Khởi động)",
    };

    let p_run = snap.running_stage1_pumps();
    let p_str = if p_run.is_empty() {
        "Dừng toàn bộ".to_string()
    } else {
        p_run.join(", ")
    };

    let fm02 = snap
        .fm02_flow_m3h
        .map(|v| format!("{v:.1} m³/h"))
        .unwrap_or_else(|| "--".into());
    let fm710 = snap
        .fm710_flow_m3h
        .map(|v| format!("{v:.1} m³/h"))
        .unwrap_or_else(|| "--".into());
    let diff = snap.flow_balance_m3h;

    let overflow_str = match snap.tank_time_to_overflow_hours {
        Some(hrs) => {
            let h = hrs.floor() as u64;
            let m = ((hrs - hrs.floor()) * 60.0).round() as u64;
            format!(
                "⚠️ Dự kiến đầy trong {h} giờ {m} phút (mức hiện tại {t:.0} m³)",
                t = snap.tank_estimated_volume_m3
            )
        }
        None => format!(
            "Chưa có nguy cơ tràn (mức hiện tại {t:.0} m³)",
            t = snap.tank_estimated_volume_m3
        ),
    };

    let ph_val = snap.ph51.unwrap_or(0.0);
    let ph_status = if (cfg.agent_3_clean_ph.ph_min..=cfg.agent_3_clean_ph.ph_max).contains(&ph_val)
    {
        format!(
            "pH51 = {ph_val:.1} (Đạt chuẩn {min:.1}–{max:.1})",
            min = cfg.agent_3_clean_ph.ph_min,
            max = cfg.agent_3_clean_ph.ph_max
        )
    } else {
        format!(
            "pH51 = {ph_val:.1} (⚠️ Ngoài dải {min:.1}–{max:.1})",
            min = cfg.agent_3_clean_ph.ph_min,
            max = cfg.agent_3_clean_ph.ph_max
        )
    };

    let clo_val = snap.clo710_mg_l.unwrap_or(0.0);
    let clo_status = if (cfg.agent_5_clean_chlorine.clo_min_mgl
        ..=cfg.agent_5_clean_chlorine.clo_max_mgl)
        .contains(&clo_val)
    {
        format!(
            "Clo710 = {clo_val:.2} mg/L (Đạt chuẩn {min:.1}–{max:.1})",
            min = cfg.agent_5_clean_chlorine.clo_min_mgl,
            max = cfg.agent_5_clean_chlorine.clo_max_mgl
        )
    } else {
        format!(
            "Clo710 = {clo_val:.2} mg/L (⚠️ Ngoài dải {min:.1}–{max:.1})",
            min = cfg.agent_5_clean_chlorine.clo_min_mgl,
            max = cfg.agent_5_clean_chlorine.clo_max_mgl
        )
    };

    let cam_p = snap
        .cam_pressure_bar
        .map(|v| format!("{v:.2} bar"))
        .unwrap_or_else(|| "--".into());
    let cam_q = snap
        .cam_flow_m3h
        .map(|v| format!("{v:.1} m³/h"))
        .unwrap_or_else(|| "--".into());
    let cam_status = if snap.cam_alive {
        "Online"
    } else {
        "MẤT TÍN HIỆU"
    };

    let ps = snap.ps7016_bar.unwrap_or(0.0);
    let sv = snap.sv_bar.unwrap_or(0.0);
    let ps_diff = (ps - sv).abs();

    format!(
        "**[BÁO CÁO SCADA SÔNG HỎA]** {time} — Trạng thái: **{state_str}**\n\
        • **Ô 1 (Bơm cấp 1):** Đang chạy `{p_str}`\n\
        • **Ô 2 & Ô 6 (Cân đối bể 2000 m³):**\n\
          - Cấp 1 (`FM02`): `{fm02}` | Cấp 2 (`FM710`): `{fm710}` | Chênh lệch: `{diff:+.1} m³/h`\n\
          - Tổng vào / ra hôm nay: `{tot_in:.0} m³` / `{tot_out:.0} m³` | Giờ chạy: `{run:.1} giờ`\n\
          - Dự đoán đầy bể 2000 m³: {overflow_str}\n\
        • **Ô 3 (pH nước sạch):** {ph_status}\n\
        • **Ô 4 (Camera Hồ Cốc):** Áp suất `{cam_p}` | Lưu lượng `{cam_q}` | Cam: `{cam_status}`\n\
        • **Ô 5 (Clo nước sạch):** {clo_status}\n\
        • **Ô 7 (Áp suất cấp 2):** `PS7016 = {ps:.2} bar` / `SV = {sv:.2} bar` (Lệch `{ps_diff:.2} bar`)\n",
        time = snap.timestamp,
        tot_in = snap.total_in_today_m3,
        tot_out = snap.total_out_today_m3,
        run = snap.runtime_hours_today,
    )
}

/// Phát cuộc gọi / âm thanh cảnh báo tới người trực ca
pub async fn trigger_call_oncall(
    client: &Client,
    cfg: &SongHoaSettings,
    reason: &str,
) -> Result<String, String> {
    let target = cfg.system.on_call_target.trim();
    tracing::warn!("🚨 [KHẨN CẤP] Gọi trực ca: {reason} (Mục tiêu: {target})");

    // Nếu có voice bridge URL, gọi phát âm thanh TTS
    let bridge_url = "http://127.0.0.1:7861/call";
    let _ = client
        .post(bridge_url)
        .json(&json!({
            "target": target,
            "reason": reason,
            "tts": format!("Cảnh báo khẩn cấp hệ thống cấp nước Sông Hỏa: {reason}"),
        }))
        .send()
        .await;

    Ok(format!(
        "Đã kích hoạt cảnh báo khẩn cấp tới trực ca: {reason}"
    ))
}

/// Định dạng báo cáo dự báo lưu lượng Cấp 1 & Cấp 2 trong ngày và dự báo thời điểm đầy bể 2000m³ trước 18h hằng ngày
pub fn format_daily_tank_forecast_report(
    snap: &TelemetrySnapshot,
    cfg: &SongHoaSettings,
) -> (String, String, u32) {
    let q1 = snap.fm02_flow_m3h.unwrap_or(0.0);
    let q2 = snap.fm710_flow_m3h.unwrap_or(0.0);
    let tot_in = snap.total_in_today_m3;
    let tot_out = snap.total_out_today_m3;
    let v_tank = snap.tank_estimated_volume_m3;
    let cap = cfg.agent_2_stage1_flow.tank_capacity_m3.max(100.0);
    let delta_q = snap.flow_balance_m3h;
    let pct = (v_tank / cap * 100.0).clamp(0.0, 100.0);
    let (cur_h, cur_m, _) = vn_clock_now();

    if delta_q > 1.0 && v_tank < cap {
        let hours_left = (cap - v_tank) / delta_q;
        let h = hours_left.floor() as u64;
        let m = ((hours_left - hours_left.floor()) * 60.0).round() as u64;

        let total_mins = (cur_h as u64) * 60 + (cur_m as u64) + (h * 60 + m);
        let full_h = (total_mins / 60) % 24;
        let full_m = total_mins % 60;

        let (rec, color) = if hours_left <= 1.5 {
            (
                format!("⚠️ **KHUYẾN NGHỊ:** Bể sắp đầy trong **{h} giờ {m} phút**! Vận hành viên cần tắt bớt 1 bơm cấp 1 trước 18:00 để chống tràn và tối ưu hóa chi phí điện năng."),
                0xF39C12, // Orange
            )
        } else {
            (
                format!("ℹ️ **KHUYẾN NGHỊ:** Tiếp tục duy trì lưu lượng hiện tại. Dự kiến tắt bơm cấp 1 vào khoảng `{full_h:02}:{full_m:02}` khi bể đạt ngưỡng an toàn 95%."),
                0x3498DB, // Blue
            )
        };

        (
            format!("📊 [DỰ BÁO LƯU LƯỢNG & ĐẦY BỂ 2000 M³] — Trước 18:00 ({cur_h:02}:{cur_m:02})"),
            format!(
                "**1. Lưu Lượng & Sản Lượng Tích Lũy Trong Ngày:**\n\
                • **Cấp 1 nước thô (`FM02`):** `{q1:.1} m³/h` | Tổng đã bơm: `{tot_in:.0} m³`\n\
                • **Cấp 2 nước sạch (`FM710`):** `{q2:.1} m³/h` | Tổng đã cấp: `{tot_out:.0} m³`\n\
                • **Chênh lệch vào/ra (ΔQ):** `{delta_q:+.1} m³/h` (Nước vào > nước ra)\n\n\
                **2. Tình Trạng Bể Chứa Nước Sạch 2000 m³:**\n\
                • Dung tích thực tế: `{v_tank:.0} / {cap:.0} m³` (**{pct:.1}%**)\n\
                • **Dự báo thời điểm đầy bể:** **Lúc `{full_h:02}:{full_m:02}`** (còn `{h} giờ {m} phút`)\n\n\
                **3. Kế Hoạch Vận Hành:**\n\
                {rec}"
            ),
            color,
        )
    } else if delta_q <= 0.0 {
        (
            format!("📊 [BÁO CÁO CÂN ĐỐI LƯU LƯỢNG NGÀY] — Trước 18:00 ({cur_h:02}:{cur_m:02})"),
            format!(
                "**1. Lưu Lượng & Sản Lượng Hôm Nay:**\n\
                • **Cấp 1 nước thô (`FM02`):** `{q1:.1} m³/h` | Tổng đã bơm: `{tot_in:.0} m³`\n\
                • **Cấp 2 nước sạch (`FM710`):** `{q2:.1} m³/h` | Tổng đã cấp: `{tot_out:.0} m³`\n\
                • **Chênh lệch vào/ra (ΔQ):** `{delta_q:+.1} m³/h`\n\n\
                **2. Tình Trạng Bể Chứa 2000 m³:**\n\
                • Dung tích hiện tại: `{v_tank:.0} / {cap:.0} m³` (**{pct:.1}%**)\n\
                • **Không có nguy cơ tràn bể** (Lưu lượng cấp mạng lưới đang cân bằng hoặc tiêu thụ nhiều hơn bơm nước thô).\n\n\
                **3. Khuyến Nghị:** Tiếp tục chạy luân phiên 3 ca theo lịch quy chuẩn."
            ),
            0x2ECC71, // Green
        )
    } else {
        (
            format!("🚨 [CẢNH BÁO: BỂ ĐÃ ĐẦY] — Trước 18:00 ({cur_h:02}:{cur_m:02})"),
            format!(
                "⚠️ **Bể 2000 m³ hiện đã đạt dung tích tối đa ({v_tank:.0} m³)!**\n\
                Vận hành viên cần tắt ngay bơm cấp 1 để chống tràn nước sạch."
            ),
            0xE74C3C, // Red
        )
    }
}

