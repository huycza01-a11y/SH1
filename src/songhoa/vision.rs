use std::collections::VecDeque;
use std::io::Cursor;

use base64::Engine;
use image::{ImageFormat, RgbaImage, imageops};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::songhoa::events::PumpStatus;
use crate::songhoa::settings::{RoiRect, SystemSettings};

/// Median filter over a sliding window of 3 readings to suppress single-frame OCR glitches.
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

pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("PNG encode error: {e}"))?;
    Ok(out.into_inner())
}

/// Classify raw water pump status (`P0101` / `P0102` / `P0103`) directly via HSV color masking.
/// - Green pixels (H 75..165, S >= 0.30, V >= 0.25) -> Running
/// - Red pixels (H <= 22 or H >= 338, S >= 0.35, V >= 0.25) -> Stopped
/// - Yellow/Amber pixels (H 23..68, S >= 0.40, V >= 0.40) -> Alarm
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
    let summary = format!("green={green}, red={red}, yellow={yellow} / {total}px");
    if green >= min_hits && green >= red && green >= yellow {
        (PumpStatus::Running, summary)
    } else if red >= min_hits && red > green && red >= yellow {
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VisionOcrReading {
    pub fm21_flow_m3h: Option<f64>,
    pub fm21_total_m3: Option<f64>,
    pub ph51: Option<f64>,
    pub clo710_mg_l: Option<f64>,
    pub ps7016_bar: Option<f64>,
    pub sv_bar: Option<f64>,
    pub pt_flow_m3h: Option<f64>,
    pub pt_total_m3: Option<f64>,
    pub pt_pressure_bar: Option<f64>,
    pub pt_cam_timestamp: Option<String>,
}

/// Calls the configured Vision/OCR model (Ollama, OpenAI-compat, or Gemini) with a cropped ROI
/// PNG and parses JSON output.
pub async fn ocr_roi_with_vision(
    client: &Client,
    sys: &SystemSettings,
    crop: &RgbaImage,
    instruction: &str,
) -> Result<Value, String> {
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
            // openai_compat (OpenAI, DeepSeek, OpenRouter, vLLM, LM Studio)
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
        let green_img = RgbaImage::from_pixel(24, 24, Rgba([20, 210, 80, 255]));
        assert_eq!(classify_pump_hsv(&green_img).0, PumpStatus::Running);

        let red_img = RgbaImage::from_pixel(24, 24, Rgba([225, 35, 35, 255]));
        assert_eq!(classify_pump_hsv(&red_img).0, PumpStatus::Stopped);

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
}
