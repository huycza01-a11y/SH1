# SCADA Sông Hỏa — Hệ Thống Giám Sát Tự Động & Báo Cáo Discord

Hệ thống giám sát thị giác máy tính tự động, đọc chỉ số đồng hồ thời gian thực và đẩy báo cáo/cảnh báo qua Discord Webhook cho **Nhà máy nước Sông Hỏa** (SCADA UltraViewer + Camera Tiandy Hồ Cốc trên NoxPlayer).

Xây dựng theo tài liệu đặc tả chuẩn: **`Scada_Songhoa_Multiagent_Workflow-y0csxq.md`**.

---

## 1. Điểm Cốt Lõi & Tính Năng Nổi Bật v2.5.0

1. **Giao Diện Windows Native GUI Thân Thuộc & Tiện Lợi**:
   - Được đóng gói thành tệp thực thi **`SCADA_SongHoa.exe`** chạy trực tiếp trên Windows (thư mục `dist/`).
   - Tự động mở cửa sổ giao diện đồ họa Windows bản địa (WebView2) mượt mà, phản hồi tức thì.
   - Kèm file chạy nhanh `run_scada.bat` và file hướng dẫn sử dụng.

2. **Logo Cyber Hydro-Aegis Core Cực Ngầu & Giao Diện Mượt Mà (Fluid Animations)**:
   - **Logo Cyber Reactor Emblem**: Thiết kế lõi năng lượng thủy lực tương lai với turbine 3 cánh xoay mượt mà, viền giáp lục giác ánh neon cyan/white và các node đo đạc 4 phương.
   - **Hiệu ứng chuyển động mượt mà**: Hiệu ứng thở hạt nhân quang học (`coreBreathe`), vòng đệm xoay (`vortexRotate`), xung nhịp nhấp nháy (`pingRing`), thẻ giám sát nâng cao nhẹ khi hover với viền sáng cyan.
   - **Theme Xanh Da Trời Thân Thiện (Sky Blue)**:
     - ☀️ **Sky Vivid** (Mặc định: Xanh da trời tươi sáng, độ tương phản cao, thẻ trắng viền xanh thanh lịch).
     - 🌙 **Sky Deep** (Xanh biển sâu phòng điều khiển ban đêm, phát quang neon dịu mắt).
     - ❄️ **Sky Frost** (Xanh lam băng tuyết Bắc Âu mát mẻ).

3. **Dự Báo Lưu Lượng Cấp 1 & Cấp 2 — Dự Báo Đầy Bể Trước 18H Hằng Ngày**:
   - Tự động đối chiếu lưu lượng bơm vào Cấp 1 (`FM02`) và lưu lượng cấp mạng lưới Cấp 2 (`FM710`) để tính chênh lệch dòng chảy nạp bể $\Delta Q = Q_{\text{vào}} - Q_{\text{ra}}$.
   - Dự báo chính xác thời gian bể sạch $2000\text{ m}^3$ sẽ đầy nước ($T_{\text{đầy}}$) và đưa ra khuyến nghị vận hành (chủ động tắt bơm cấp 1 trước 60 phút để tránh lãng phí nước sạch).
   - Tự động biên soạn và phát báo cáo phân tích đồ họa chi tiết lên kênh Discord vào lúc **17:00 hằng ngày** (trước mốc 18:00).
   - Cung cấp nút bấm **"Gửi Báo Cáo & Dự Báo Trước 18H Lên Discord Ngay"** trên giao diện để vận hành viên gửi đột xuất bất kỳ lúc nào.

4. **100% Offline Local Native Computer Vision — Không Cần Model API Ngoài**:
   - **Phân loại màu HSV**: Tự động nhận diện trạng thái bơm theo quy chuẩn SCADA Việt Nam: **Màu Đỏ = Đang Chạy**, **Màu Xanh Lá = Đang Dừng**, **Màu Vàng = Báo Động**.
   - **Nhận diện số cục bộ (`parse_digits_locally`)**: Phân đoạn ngưỡng nhị phân tự thích nghi (Adaptive Thresholding) và phân tích ma trận 3x3 để đọc chỉ số hiển thị điện tử 100% offline, không tốn chi phí và không phụ thuộc mạng ngoài.

5. **Supervisor Agent: Tự Nhận Diện Tắt Máy Ban Đêm (Auto-Standby Guard)**:
   - Khi nhà máy ngừng hoạt động ban đêm hoặc bảo trì: Tự động phát hiện khi **cả 3 bơm cấp 1 (P0101, P0102, P0103) và toàn bộ 8 bơm hóa chất (PAC, Xút, Clorator)** dừng liên tục trong **15 phút**.
   - Chuyển máy trạng thái: `ACTIVE` $\to$ `SHUTDOWN_PENDING` $\to$ `STANDBY` để triệt tiêu báo động giả ban đêm.
   - Khi có bơm khởi động lại: Chuyển sang `WARMUP` trong 3 phút để hệ thống ổn định trước khi bật lại toàn bộ cảnh báo.

6. **Tự Động Bắn Discord Webhook Kèm Ảnh Bằng Chứng (Rich Embeds)**:
   - Kênh Webhook cấu hình sẵn:
     ```text
     https://discord.com/api/webhooks/1585532535704649888/ugfssc9skoH6wH7eElikex3ggHdfjZvf-8zLj9pQdshtw8SO5LwLXTN5ITHKewdZjeDG
     ```
   - Tự động cắt ảnh ROI vùng lỗi (crop ROI) gửi kèm tin nhắn để làm bằng chứng xác thực.

---

## 2. Kiến Trúc 1 Supervisor + 7 Agent Giám Sát

| Agent | Tên / Vị Trí | Đối Tượng Giám Sát | Ngưỡng & Quy Tắc Cảnh Báo | Mức Độ |
|---|---|---|---|---|
| **Supervisor** | `supervisor_night_guard` | Toàn bộ 11 bơm (3 cấp 1 + 8 hóa chất) | Tự phát hiện tắt máy ban đêm (15 phút) $\to$ Standby triệt tiêu báo động giả. Bơm chạy lại $\to$ Warmup 3 phút. | 🛡️ Quản trị hệ thống |
| **Ô 1** | `agent_01_stage1_pumps` | 3 Bơm cấp 1 (`P0101`, `P0102`, `P0103`) | Đối chiếu lịch 3 ca trực:<br>• Ca 1 (03:00–10:00): Bơm 3, 1<br>• Ca 2 (10:00–17:00): Bơm 1, 2<br>• Ca 3 (17:00–03:00): Bơm 2, 3<br>Ân hạn chuyển ca: **60 phút**. Báo động nếu chạy sai bơm. | 🟠 WARNING |
| **Ô 2** | `agent_02_stage1_flow` | Lưu lượng cấp 1 `FM02` ($m^3/h$, tổng $m^3$) & Bể $2000\text{ m}^3$ | • **Cảnh báo chạy thấp**: $Q < 200\text{ m}^3/\text{h}$ liên tiếp 3 chu kỳ.<br>• **Mất lưu lượng khẩn cấp**: $Q < 50\text{ m}^3/\text{h}$ liên tiếp 3 chu kỳ (Gọi trực ca).<br>• Tính cân đối lưu lượng với Ô 6.<br>• Dự báo thời gian tràn bể $2000\text{ m}^3$: Cảnh báo nếu $T_{\text{tràn}} \le 1.5\text{h}$ hoặc dung tích $\ge 90\%$. | 🔴 CRITICAL (Gọi trực ca) / 🟠 WARNING |
| **Ô 3** | `agent_0clean_ph` | pH nước sạch `pH51` | Dải chuẩn SCADA: **$10.0 - 10.8$**.<br>Báo động nếu ra ngoài dải liên tiếp 3 chu kỳ. | 🟠 WARNING |
| **Ô 4** | `agent_04_camera_ho_coc` | Camera Tiandy trên NoxPlayer (Trạm Hồ Cốc) | • Watchdog liveness: Tự động click đúp nút refresh `↻` khi video đứng hình (tối đa 3 lần, cooldown 8s).<br>• Đọc áp cơ $P_{\text{cam}}$ & lưu lượng Siemens $Q_{\text{cam}}$: Báo động nếu $P_{\text{cam}} > 3.5\text{ bar}$ liên tiếp 2 chu kỳ. | 🔴 CRITICAL (Gọi trực ca) / 🟠 WARNING |
| **Ô 5** | `agent_05_clean_chlorine` | Hàm lượng Clo dư `Clo710` | Dải chuẩn an toàn: **$0.20 - 0.80\text{ mg/L}$**.<br>Báo động nếu ra ngoài dải liên tiếp 3 chu kỳ. | 🟠 WARNING |
| **Ô 6** | `agent_06_stage2_flow` | Lưu lượng cấp 2 `FM710` ra mạng lưới | • Đọc $Q_{\text{ra}}$ ($m^3/h$) và tổng $m^3$ xuất hôm nay, giờ chạy máy hôm nay.<br>• Cảnh báo nhắc vận hành viên tắt bơm cấp 1 trước khi đầy bể 2000m³ (trước 60 phút). | 🟠 WARNING |
| **Ô 7** | `agent_07_stage2_pressure` | Áp suất đầu đẩy `PS7016` vs Cài đặt `SV` | Giám sát độ lệch: $|\text{PS7016} - \text{SV}| > 0.3\text{ bar}$ kéo dài liên tục quá **120 giây** (chống rung áp debounce). | 🟠 WARNING |

---

## 3. Hướng Dẫn Sử Dụng & Khởi Chạy

### 🚀 Cách 1: Chạy trực tiếp trên Windows (Khuyên dùng)
1. Tải file thực thi từ GitHub:
   - File chạy độc lập: [Tải SCADA_SongHoa.exe (3.1 MB)](https://raw.githubusercontent.com/huycza01-a11y/SH1/main/dist/SCADA_SongHoa.exe)
   - Hoặc trọn gói nén: [Tải SCADA_SongHoa_v2.5.0_Windows_x64.zip (1.6 MB)](https://raw.githubusercontent.com/huycza01-a11y/SH1/main/dist/SCADA_SongHoa_v2.5.0_Windows_x64.zip)
2. Nhấp đúp chuột vào tệp:
   ```text
   SCADA_SongHoa.exe
   hoặc
   run_scada.bat
   ```
3. Cửa sổ điều hành desktop sẽ tự động xuất hiện với đầy đủ tính năng giám sát, giao diện động và bảng dự báo.

### 🐧 Cách 2: Chạy từ mã nguồn qua Terminal (Linux/Windows)
```bash
# Khởi chạy chế độ giám sát thực tế (Live SCADA Capture):
cargo run --bin SCADA_SongHoa

# Hoặc khởi chạy chế độ mô phỏng kiểm thử (Simulation Mode):
cargo run --bin SCADA_SongHoa -- --simulate
```
Giao diện Web phụ trợ luôn khả dụng tại: `http://127.0.0.1:7860`.

---

## 4. Quản Lý Cài Đặt (Hot-Reload)
Người vận hành có thể hiệu chỉnh trực tiếp trên giao diện Dashboard qua 4 Tab cài đặt:
- **Tab 1: Cấu hình Hệ thống & Báo cáo Discord**: Nhập Webhook URL, số điện thoại trực ca, chu kỳ báo cáo định kỳ (60 phút).
- **Tab 2: Tự Nhận Diện Tắt Máy Ban Đêm**: Bật/tắt Auto-Standby Guard, thời gian đếm ngược (15 phút), thời gian Warmup (3 phút).
- **Tab 3: Ngưỡng Cảnh Báo Ô 1 → Ô 7**: Tinh chỉnh ngưỡng cho từng Agent riêng biệt.
- **Tab 4: Hiệu Chỉnh Vùng ROI & Tọa Độ**: Kéo chuột trên ảnh chụp màn hình SCADA để gán vùng nhận diện, bấm click để gán tọa độ nút Refresh `↻` NoxPlayer.

Mọi thay đổi khi bấm **"Lưu Cài Đặt"** sẽ kích hoạt cơ chế **Hot-Reload** ngay lập tức mà không cần khởi động lại ứng dụng.
