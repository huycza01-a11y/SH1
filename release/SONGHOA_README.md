# SCADA Sông Hỏa — Ứng dụng 12-Agent Desktop Control (nền DeskDive Rust)

Ứng dụng giám sát thị giác thời gian thực và hỗ trợ điều khiển tự động có khóa an toàn cho **Hệ thống Cấp nước Sông Hỏa** (UltraViewer SCADA + Camera Tiandy Trạm Phước Thuận trên NoxPlayer), phát triển trên nền tảng mã nguồn mở **DeskDive v0.4.2** (Rust native `<6ms` capture, Windows/Linux/macOS).

## Kiến trúc 12 Agent Độc lập (1 Việc = 1 Agent)

Tất cả 6 agent đọc cùng dùng chung 1 **Frame Hub** (`<6ms` chụp 1 lần mỗi chu kỳ), 3 agent thao tác GUI dùng chung 1 **Input Mutex + Human Mouse Override**, và mỗi agent đều có **công tắc Bật/Tắt riêng** trên Dashboard:

### Nhóm 1 — Giám sát 6 vùng (6 Agent chỉ đọc, chạy song song)
1. **Agent 1 (`agent_01_pump1_monitor`)**: Chỉ đọc màu HSV 3 bơm cấp 1 (`P0101–P0103`) & giờ chạy tích lũy.
2. **Agent 2 (`agent_02_flow_fm21`)**: Chỉ đọc OCR lưu lượng `FM21` (`m³/h` & tổng `m³`, lọc `Median-3`).
3. **Agent 3 (`agent_03_ph51`)**: Chỉ đọc OCR `pH51` nước sạch sau xử lý (lọc `Median-3`).
4. **Agent 4 (`agent_04_pt_camera`)**: Chỉ đọc cửa sổ `NoxPlayer1 / Tiandy`, kiểm tra liveness timestamp, lưu lượng & áp suất Trạm Phước Thuận.
5. **Agent 5 (`agent_05_clo710`)**: Chỉ đọc OCR Clo dư `Clo710` (lọc `Median-3`).
6. **Agent 6 (`agent_06_station_pressure`)**: Chỉ đọc OCR áp suất thực tế `PS7016` & áp suất đặt `SV` tại trạm bơm.

### Nhóm 2 — Quyết định & An toàn (1 Agent)
7. **Agent 7 (`agent_07_watchdog`)**: Gom dữ liệu từ Agent 1–6, chạy `debounce`, khóa tự động hạ áp khi mất camera, liên động áp Phước Thuận > `3.5 bar`, `Hard Limits`, `HITL` và `Kill Switch`.

### Nhóm 3 — Thao tác GUI SCADA (3 Agent, dùng chung khóa chuột `Input Mutex`)
8. **Agent 8 (`agent_08_auth_zone7`)**: Chỉ mở Login Vùng 7, copy User dán xuống Password (không ghi mật khẩu vào log).
9. **Agent 9 (`agent_09_pump1_control`)**: Chỉ bật/tắt bơm cấp 1 (`P0101–P0103`) tại Vùng 8A & xác minh Vùng 1–2.
10. **Agent 10 (`agent_10_sv_control`)**: Chỉ chỉnh áp suất đặt `SV` bơm cấp 2 (`±0.1 bar` trong Hard Limits) tại Vùng 8B & xác minh Vùng 6.

### Nhóm 4 — Giao tiếp Discord (2 Agent)
11. **Agent 11 (`agent_11_discord_text`)**: Chỉ gửi báo cáo định kỳ, cảnh báo kèm ảnh chụp PNG và nhật ký lệnh lên Discord.
12. **Agent 12 (`agent_12_discord_voice`)**: Chỉ join Voice Channel `Trực Ca Sông Hỏa`, phát còi + TTS tiếng Việt lặp lại tới khi `/ack` (qua `scripts/discord_voice_bridge.py`).

## Cách chạy nhanh trên Windows 10/11

### 1. Chạy thử nghiệm (Mô phỏng — không chạm chuột/SCADA)
```powershell
deskdive.exe songhoa --simulate
```
Mở `http://127.0.0.1:7860` để theo dõi đủ 12 Agent, bật/tắt từng Agent, bấm thử các kịch bản kiểm thử và chỉnh 6 Tab Cài đặt.

### 2. Chạy thực tế cùng màn hình SCADA & NoxPlayer
```powershell
deskdive.exe songhoa
```
1. Vào **Cài đặt 6 Tab → Tab 6 (Hiệu chỉnh 8 Vùng ROI)** → bấm **Chụp lại màn hình SCADA** → kéo chuột khoanh 8 vùng và bấm **Lưu cài đặt (Hot-Reload)**.
2. Vào **Tab 4** chọn chế độ **Xác nhận HITL** và cấu hình Vision model (**Ollama local** như `qwen2.5vl:7b` hoặc **Gemini / OpenAI-compat**).
3. Vào **Tab 5** nhập Webhook/Bot Token Discord và bấm **Test gửi tin nhắn**.

### 3. Chạy cầu nối Gọi thoại Discord (tùy chọn cho Agent 12)
```powershell
pip install "discord.py[voice]" edge-tts aiohttp PyNaCl
$env:DISCORD_BOT_TOKEN="YOUR_BOT_TOKEN"
python scripts/discord_voice_bridge.py
```
