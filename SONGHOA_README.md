# SCADA Sông Hỏa — Ứng dụng 5-Agent Desktop Control (nền DeskDive Rust)

Ứng dụng giám sát thị giác thời gian thực và hỗ trợ điều khiển tự động có khóa an toàn cho **Hệ thống Cấp nước Sông Hỏa** (UltraViewer SCADA + Camera Tiandy Trạm Phước Thuận trên NoxPlayer), phát triển trực tiếp trên nền tảng mã nguồn mở **DeskDive v0.4.2** (Rust native `<6ms` capture, Windows/Linux/macOS).

## 5 Phân hệ Multi-Agent độc lập

1. **Vision & OCR Monitor Agent**: Chụp màn hình định kỳ, phân loại màu 3 bơm cấp 1 (`P0101–P0103`) bằng **HSV Color Masking**, đọc OCR `FM21`, `pH51`, `Camera Phước Thuận (Tiandy)`, `Clo710`, `PS7016 / SV` với bộ lọc trung vị `Median-3` và kiểm tra luồng sống (Liveness Check) camera.
2. **Rule Engine & Safety Watchdog**: Đối chiếu toàn bộ ngưỡng **Hot-Reload** từ Màn hình Cài đặt, chống nhiễu `debounce`, khóa tự động hạ áp khi mất camera, và kích hoạt liên động hạ áp `SV` từng bước (`-0.1 bar` + `cooldown`) khi áp Phước Thuận vượt `3.5 bar`.
3. **Discord Bot & Voice Alert Agent**: Gửi báo cáo định kỳ & cảnh báo kèm ảnh chụp vùng lỗi lên Discord (`Webhook` hoặc `Bot Token`), kích hoạt gọi thoại phát TTS tiếng Việt qua `scripts/discord_voice_bridge.py` lặp lại cho đến khi `/ack`.
4. **SCADA Auth Agent (Vùng 7)**: Tự động mở hộp thoại Login tại Vùng 7, copy User ô trên dán xuống ô Password và đăng nhập (không ghi mật khẩu ra file log).
5. **Dedicated Control Agent (Vùng 8)**: Thực thi nguyên tử sau khóa `Input Mutex` + **Human Mouse Override** + **Hard Limits (`SV_min – SV_max`)** + **Kill Switch**, điều khiển tắt/mở bơm cấp 1 (`8A`) và chỉnh áp suất `SV` bơm cấp 2 (`8B`).

## Cách chạy nhanh trên Windows 10/11

### 1. Chạy thử nghiệm (Mô phỏng — không chạm chuột/SCADA)
```powershell
deskdive.exe songhoa --simulate
```
Mở trình duyệt tại `http://127.0.0.1:7860` để xem Dashboard, bấm thử các kịch bản kiểm thử (*Áp Phước Thuận 3.7 bar*, *Clo thấp 0.22*, *pH 10.9*...), duyệt lệnh HITL và chỉnh 6 Tab Cài đặt.

### 2. Chạy thực tế cùng màn hình SCADA & NoxPlayer
```powershell
deskdive.exe songhoa
```
1. Vào **Cài đặt 6 Tab → Tab 6 (Hiệu chỉnh 8 Vùng ROI)** → bấm **Chụp lại màn hình SCADA** → kéo chuột khoanh chính xác 8 vùng và bấm **Lưu cài đặt (Hot-Reload)**.
2. Vào **Tab 4** chọn chế độ **Xác nhận HITL** (khuyên dùng giai đoạn đầu) và cấu hình Vision model (**Ollama local** như `qwen2.5vl:7b` hoặc **Gemini / OpenAI-compat**).
3. Vào **Tab 5** nhập Webhook/Bot Token Discord và bấm **Test gửi tin nhắn**.

### 3. Chạy cầu nối Gọi thoại Discord (tùy chọn)
```powershell
pip install "discord.py[voice]" edge-tts aiohttp PyNaCl
$env:DISCORD_BOT_TOKEN="YOUR_BOT_TOKEN"
python scripts/discord_voice_bridge.py
```
