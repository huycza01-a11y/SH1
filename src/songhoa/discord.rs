use reqwest::Client;
use serde_json::json;

use crate::songhoa::events::{AlertEvent, AlertSeverity, TelemetrySnapshot};
use crate::songhoa::settings::DiscordSettings;

#[derive(Debug, Clone, Copy)]
pub enum DiscordTarget {
    Report,
    Alert,
    Control,
}

/// Sends a Discord message (optionally with a cropped ROI PNG screenshot) via either
/// configured Webhook URL or Bot Token + Channel ID.
pub async fn send_discord_message(
    client: &Client,
    cfg: &DiscordSettings,
    target: DiscordTarget,
    content: &str,
    attachment_png: Option<(&str, Vec<u8>)>,
) -> Result<String, String> {
    let (webhook_url, channel_id) = match target {
        DiscordTarget::Report => (&cfg.webhook_report_url, &cfg.report_channel_id),
        DiscordTarget::Alert => (&cfg.webhook_alert_url, &cfg.alert_channel_id),
        DiscordTarget::Control => (&cfg.webhook_control_url, &cfg.control_channel_id),
    };

    if !webhook_url.trim().is_empty() {
        return post_multipart_or_json(client, webhook_url.trim(), None, content, attachment_png)
            .await;
    }

    if !cfg.bot_token.trim().is_empty() && !channel_id.trim().is_empty() {
        let url = format!(
            "https://discord.com/api/v10/channels/{}/messages",
            channel_id.trim()
        );
        let auth = format!("Bot {}", cfg.bot_token.trim());
        return post_multipart_or_json(client, &url, Some(&auth), content, attachment_png).await;
    }

    Err("Chưa cấu hình Webhook URL hoặc Bot Token + Channel ID trong Tab Cài đặt 5.".into())
}

async fn post_multipart_or_json(
    client: &Client,
    url: &str,
    auth_header: Option<&str>,
    content: &str,
    attachment_png: Option<(&str, Vec<u8>)>,
) -> Result<String, String> {
    let mut req = client.post(url);
    if let Some(auth) = auth_header {
        req = req.header("Authorization", auth);
    }

    let resp = if let Some((filename, bytes)) = attachment_png {
        let boundary = "----DeskDiveSongHoaBoundary7MA4YWxkTrZu0gW";
        let payload = json!({ "content": content }).to_string();
        let mut body = Vec::with_capacity(bytes.len() + payload.len() + 256);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            b"Content-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n",
        );
        body.extend_from_slice(payload.as_bytes());
        body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"files[0]\"; filename=\"{filename}\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        req.header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Lỗi gửi Discord: {e}"))?
    } else {
        req.json(&json!({ "content": content }))
            .send()
            .await
            .map_err(|e| format!("Lỗi gửi Discord: {e}"))?
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Discord HTTP {status}: {body}"));
    }
    Ok("Đã gửi tin nhắn Discord thành công.".into())
}

/// Triggers the companion Discord Voice Alert bridge (`scripts/discord_voice_bridge.py`)
/// to join `voice_channel_id` and play siren + Vietnamese TTS.
pub async fn trigger_voice_alert(
    client: &Client,
    cfg: &DiscordSettings,
    spoken_text: &str,
) -> Result<String, String> {
    let bridge = cfg.voice_bridge_url.trim().trim_end_matches('/');
    if bridge.is_empty() {
        return Err("Chưa cấu hình Voice Bridge URL (mặc định http://127.0.0.1:7861).".into());
    }
    let url = format!("{bridge}/speak");
    let body = json!({
        "voice_channel_id": cfg.voice_channel_id,
        "text": spoken_text,
        "tts_voice": cfg.tts_voice,
    });
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Không kết nối được Discord Voice Bridge tại {url} (chạy `python scripts/discord_voice_bridge.py`): {e}"
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("Voice Bridge HTTP {status}: {text}"));
    }
    Ok("Đã kích hoạt phát còi + giọng đọc cảnh báo trên Discord Voice Channel.".into())
}

pub fn format_periodic_report(snap: &TelemetrySnapshot) -> String {
    format!(
        "📊 **BÁO CÁO ĐỊNH KỲ — HỆ THỐNG CẤP NƯỚC SÔNG HỎA** (`{}`)\n\
        • **Vùng 1 (Bơm cấp 1)**: P0101=`{:?}` | P0102=`{:?}` | P0103=`{:?}` (Đang chạy: `{}`)\n\
        • **Vùng 2 (FM21)**: Lưu lượng=`{}` m³/h | Tổng=`{}` m³\n\
        • **Vùng 3 (pH51)**: pH=`{}` | NTU51=`{}`\n\
        • **Vùng 4 (Trạm Phước Thuận)**: Lưu lượng=`{}` m³/h | Áp=`{}` bar | Camera=`{}`\n\
        • **Vùng 5 (Clo710)**: `{}` mg/L\n\
        • **Vùng 6 (Trạm bơm)**: PS7016=`{}` bar | SV=`{}` bar",
        snap.timestamp,
        snap.pump_p0101,
        snap.pump_p0102,
        snap.pump_p0103,
        snap.running_pump_count(),
        fmt_opt(snap.fm21_flow_m3h),
        fmt_opt(snap.fm21_total_m3),
        fmt_opt(snap.ph51),
        fmt_opt(snap.ntu51),
        fmt_opt(snap.pt_flow_m3h),
        fmt_opt(snap.pt_pressure_bar),
        if snap.pt_cam_alive { "ONLINE" } else { "MẤT TÍN HIỆU" },
        fmt_opt(snap.clo710_mg_l),
        fmt_opt(snap.ps7016_bar),
        fmt_opt(snap.sv_bar),
    )
}

pub fn format_alert_message(alert: &AlertEvent, oncall_role_id: &str) -> String {
    let icon = match alert.severity {
        AlertSeverity::Critical => "🚨 **[CRITICAL]**",
        AlertSeverity::Warn => "⚠️ **[WARN]**",
        AlertSeverity::Info => "ℹ️ **[INFO]**",
    };
    let mention = if !oncall_role_id.trim().is_empty() && alert.severity == AlertSeverity::Critical
    {
        format!("<@&{}> ", oncall_role_id.trim())
    } else {
        String::new()
    };
    format!(
        "{mention}{icon} **{}** (`{}`)\n{}\n_Gõ `/ack` hoặc bấm Xác nhận trên Dashboard để tắt lặp còi thoại._",
        alert.zone, alert.timestamp, alert.message
    )
}

fn fmt_opt(v: Option<f64>) -> String {
    match v {
        Some(n) => format!("{n:.2}"),
        None => "N/A".to_string(),
    }
}
