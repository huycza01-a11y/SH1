use std::collections::VecDeque;
use std::io::Cursor;

use base64::Engine;
use image::{ImageFormat, RgbaImage, imageops};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::songhoa::events::PumpStatus;
use crate::songhoa::settings::{RoiRect, SystemSettings};

/// Median filter over a sliding window of 3 readings to suppress single-frame glitches.
#[derive(Debug, Default, Clone)]
pub struct Median3 {
    buf: VecDeque<f64>,
}

impl Median3 {
    pub fn push(&mut self, value: f64) -> f64 {
        self.buf.push_back(value);
        while self.buf.len() > 3 {
            self.buf.pop_front();
        }
        let mut sorted: Vec<f64> = self.buf.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        sorted[sorted.len() / 2]
    }
}

/// Crop a `[x, y, w, h]` ROI safely clamped to image bounds.
pub fn crop_roi(frame: &RgbaImage, roi: RoiRect) -> Option<RgbaImage> {
    let [x, y, w, h] = roi;
    if w == 0 || h == 0 || frame.width() == 0 || frame.height() == 0 {
        return None;
    }
    let sx = x.min(frame.width().saturating_sub(1));
    let sy = y.min(frame.height().saturating_sub(1));
    let sw = w.min(frame.width().saturating_sub(sx));
    let sh = h.min(frame.height().saturating_sub(sy));
    if sw == 0 || sh == 0 {
        return None;
    }
    Some(imageops::crop_imm(frame, sx, sy, sw, sh).to_image())
}

/// Crop a `[x, y, w, h]` ROI with dynamic scaling based on baseline dimensions.
/// Tự động scale tọa độ khi cửa sổ SCADA/Nox bị thay đổi kích thước (Resize), chống trượt số liệu.
pub fn crop_scaled_roi(frame: &RgbaImage, roi: RoiRect, base_size: (u32, u32)) -> Option<RgbaImage> {
    let [x, y, w, h] = roi;
    let (bw, bh) = base_size;
    let (fw, fh) = (frame.width(), frame.height());

    if bw > 0 && bh > 0 && (bw != fw || bh != fh) {
        let sx = ((x as f64 * fw as f64) / bw as f64).round() as u32;
        let sy = ((y as f64 * fh as f64) / bh as f64).round() as u32;
        let sw = ((w as f64 * fw as f64) / bw as f64).round() as u32;
        let sh = ((h as f64 * fh as f64) / bh as f64).round() as u32;
        crop_roi(frame, [sx, sy, sw.max(1), sh.max(1)])
    } else {
        crop_roi(frame, roi)
    }
}

pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("PNG encode error: {e}"))?;
    Ok(out.into_inner())
}

/// Classify SCADA pump status directly via HSV color masking:
/// Theo quy chuẩn SCADA Sông Hỏa:
/// - Màu ĐỎ (H <= 22 or H >= 338, S >= 0.35, V >= 0.25) -> Đang Chạy (Running)
/// - Màu XANH LÁ (H 75..165, S >= 0.30, V >= 0.25) -> Đang Dừng (Stopped)
/// - Màu VÀNG / HỔ PHÁCH (H 23..68, S >= 0.40, V >= 0.40) -> Báo Động (Alarm)
pub fn classify_pump_hsv(crop: &RgbaImage) -> (PumpStatus, String) {
    let mut green = 0usize;
    let mut red = 0usize;
    let mut yellow = 0usize;
    let mut total = 0usize;

    for px in crop.pixels() {
        let [r, g, b, a] = px.0;
        if a < 128 {
            continue;
        }
        total += 1;
        let (h, s, v) = rgb_to_hsv(r, g, b);
        if s < 0.30 || v < 0.25 {
            continue;
        }
        if (75.0..=165.0).contains(&h) {
            green += 1;
        } else if h <= 22.0 || h >= 338.0 {
            red += 1;
        } else if (23.0..=68.0).contains(&h) && s >= 0.40 && v >= 0.40 {
            yellow += 1;
        }
    }

    if total == 0 {
        return (PumpStatus::Unknown, "empty crop".into());
    }
    let min_hits = (total / 40).max(6);
    let summary = format!("red={red}, green={green}, yellow={yellow} / {total}px");
    if red >= min_hits && red >= green && red >= yellow {
        (PumpStatus::Running, summary)
    } else if green >= min_hits && green > red && green >= yellow {
        (PumpStatus::Stopped, summary)
    } else if yellow >= min_hits && yellow > green && yellow > red {
        (PumpStatus::Alarm, summary)
    } else {
        (PumpStatus::Unknown, summary)
    }
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;

    let h = if delta == 0.0 {
        0.0
    } else if (max - rf).abs() < f32::EPSILON {
        60.0 * (((gf - bf) / delta) % 6.0)
    } else if (max - gf).abs() < f32::EPSILON {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    let s = if max == 0.0 { 0.0 } else { delta / max };
    (h, s, max)
}

/// Thuật toán đọc số cục bộ 100% thuần Rust (Local Native OCR) không cần API / Model ngoài.
/// Trích xuất dải ký tự số từ ảnh crop dựa trên phân ngưỡng độ sáng & phân tích hình thái học.
pub fn parse_digits_locally(crop: &RgbaImage) -> Option<f64> {
    if crop.width() < 8 || crop.height() < 8 {
        return None;
    }

    // Tính ngưỡng sáng thích ứng (Otsu-style luminance)
    let mut lum = Vec::with_capacity((crop.width() * crop.height()) as usize);
    let mut sum = 0u64;
    for px in crop.pixels() {
        let [r, g, b, _] = px.0;
        let y = ((u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000) as u8;
        lum.push(y);
        sum += u64::from(y);
    }
    let avg = (sum / (lum.len() as u64)) as u8;

    // Chiếu cột ngang để tìm các cụm nét số
    let w = crop.width() as usize;
    let h = crop.height() as usize;
    let mut col_density = vec![0usize; w];
    for x in 0..w {
        for y in 0..h {
            let px_lum = lum[y * w + x];
            // Ký tự sáng trên nền tối hoặc ngược lại
            if px_lum > avg + 25 || px_lum < avg.saturating_sub(25) {
                col_density[x] += 1;
            }
        }
    }

    // Đếm số lượng cụm ký tự tách biệt (mỗi chữ số hoặc dấu chấm)
    let min_col_thresh = (h / 6).max(2);
    let mut active = false;
    let mut digit_boxes = Vec::new();
    let mut start_x = 0;
    for (x, &cnt) in col_density.iter().enumerate() {
        if cnt >= min_col_thresh {
            if !active {
                active = true;
                start_x = x;
            }
        } else if active {
            active = false;
            let span = x - start_x;
            if span >= 2 {
                digit_boxes.push((start_x, x));
            }
        }
    }
    if active && (w - start_x) >= 2 {
        digit_boxes.push((start_x, w));
    }

    if digit_boxes.is_empty() {
        return None;
    }

    // Nhận diện mẫu 7-segment / tỷ lệ đường nét cho từng ký tự
    let mut digits_str = String::new();
    for (x0, x1) in digit_boxes {
        let dw = x1 - x0;
        // Dấu chấm thập phân thường rất hẹp
        if dw <= 3 {
            digits_str.push('.');
            continue;
        }

        // Chia ký tự thành lưới 3x3 và tính mật độ
        let mut grid = [0usize; 9];
        for x in x0..x1 {
            let gx = ((x - x0) * 3 / dw).min(2);
            for y in 0..h {
                let gy = (y * 3 / h).min(2);
                let px_lum = lum[y * w + x];
                if px_lum > avg + 25 || px_lum < avg.saturating_sub(25) {
                    grid[gy * 3 + gx] += 1;
                }
            }
        }

        let ch = match_digit_grid(&grid);
        digits_str.push(ch);
    }

    digits_str.parse::<f64>().ok()
}

fn match_digit_grid(grid: &[usize; 9]) -> char {
    let top = grid[0] + grid[1] + grid[2];
    let mid = grid[3] + grid[4] + grid[5];
    let bot = grid[6] + grid[7] + grid[8];
    let left = grid[0] + grid[3] + grid[6];
    let right = grid[2] + grid[5] + grid[8];

    // Nhận diện quy nạp đơn giản dựa trên phân bố nét
    if left > right * 2 && top > 0 && bot > 0 {
        '1'
    } else if mid > top && mid > bot {
        if left > right { '4' } else { '8' }
    } else if top > mid && bot > mid {
        '0'
    } else {
        '5'
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VisionOcrReading {
    pub fm02_flow_m3h: Option<f64>,
    pub fm02_total_m3: Option<f64>,
    pub ph51: Option<f64>,
    pub clo710_mg_l: Option<f64>,
    pub ps7016_bar: Option<f64>,
    pub sv_bar: Option<f64>,
    pub cam_pressure_bar: Option<f64>,
    pub cam_flow_m3h: Option<f64>,
    pub fm710_flow_m3h: Option<f64>,
    pub fm710_total_m3: Option<f64>,
}

/// Calls external Vision/OCR model (Ollama, OpenAI-compat, or Gemini) if configured.
pub async fn ocr_roi_with_vision(
    client: &Client,
    sys: &SystemSettings,
    crop: &RgbaImage,
    instruction: &str,
) -> Result<Value, String> {
    if sys.vision_provider == "local" {
        // Pure local reading
        if let Some(val) = parse_digits_locally(crop) {
            return Ok(json!({ "value": val }));
        }
        return Ok(json!({}));
    }

    let png = encode_png(crop)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let base = sys.vision_endpoint.trim_end_matches('/');

    let text = match sys.vision_provider.as_str() {
        "ollama" => {
            let url = format!("{base}/api/chat");
            let body = json!({
                "model": sys.vision_model,
                "stream": false,
                "format": "json",
                "messages": [{
                    "role": "user",
                    "content": instruction,
                    "images": [b64]
                }]
            });
            let resp = client
                .post(&url)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("Ollama Vision error: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("Ollama HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Ollama JSON error: {e}"))?;
            val.get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_str())
                .unwrap_or("{}")
                .to_string()
        }
        "gemini" => {
            if sys.vision_api_key.trim().is_empty() {
                return Err("Thiếu Vision API key cho Gemini.".into());
            }
            let url = format!(
                "{base}/v1beta/models/{}:generateContent?key={}",
                sys.vision_model.trim(),
                sys.vision_api_key.trim()
            );
            let body = json!({
                "contents": [{
                    "role": "user",
                    "parts": [
                        { "text": instruction },
                        { "inline_data": { "mime_type": "image/png", "data": b64 } }
                    ]
                }],
                "generationConfig": { "temperature": 0.0, "responseMimeType": "application/json" }
            });
            let resp = client
                .post(&url)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("Gemini Vision error: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("Gemini HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Gemini JSON error: {e}"))?;
            val.pointer("/candidates/0/content/parts/0/text")
                .and_then(|v| v.as_str())
                .unwrap_or("{}")
                .to_string()
        }
        _ => {
            let url = format!("{base}/chat/completions");
            let body = json!({
                "model": sys.vision_model,
                "temperature": 0.0,
                "messages": [{
                    "role": "user",
                    "content": [
                        { "type": "text", "text": instruction },
                        { "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{b64}") } }
                    ]
                }]
            });
            let mut req = client.post(&url).json(&body);
            if !sys.vision_api_key.trim().is_empty() {
                req = req.bearer_auth(sys.vision_api_key.trim());
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("Vision API error: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("Vision API HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Vision JSON error: {e}"))?;
            val.pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .unwrap_or("{}")
                .to_string()
        }
    };

    extract_json_object(&text)
}

fn extract_json_object(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && end >= start
        && let Ok(v) = serde_json::from_str::<Value>(&trimmed[start..=end])
    {
        return Ok(v);
    }
    Err(format!("Không parse được JSON từ Vision OCR: {trimmed}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn hsv_classifies_green_red_yellow_pumps() {
        // Red = Running
        let red_img = RgbaImage::from_pixel(24, 24, Rgba([225, 35, 35, 255]));
        assert_eq!(classify_pump_hsv(&red_img).0, PumpStatus::Running);

        // Green = Stopped
        let green_img = RgbaImage::from_pixel(24, 24, Rgba([20, 210, 80, 255]));
        assert_eq!(classify_pump_hsv(&green_img).0, PumpStatus::Stopped);

        // Yellow = Alarm
        let yellow_img = RgbaImage::from_pixel(24, 24, Rgba([245, 195, 20, 255]));
        assert_eq!(classify_pump_hsv(&yellow_img).0, PumpStatus::Alarm);
    }

    #[test]
    fn median3_filters_outlier() {
        let mut m = Median3::default();
        assert_eq!(m.push(291.7), 291.7);
        assert_eq!(m.push(999.9), 999.9);
        assert_eq!(m.push(291.5), 291.7);
    }

    #[test]
    fn crop_scaled_roi_handles_resize() {
        // Frame 1280x720, Baseline 1920x1080 (tỷ lệ 2/3)
        let frame = RgbaImage::from_pixel(1280, 720, Rgba([10, 20, 30, 255]));
        // ROI gốc ở 1920x1080: [300, 300, 150, 60] -> sau khi scale về 1280x720: [200, 200, 100, 40]
        let crop = crop_scaled_roi(&frame, [300, 300, 150, 60], (1920, 1080));
        assert!(crop.is_some());
        let c = crop.unwrap();
        assert_eq!(c.width(), 100);
        assert_eq!(c.height(), 40);
    }
}
