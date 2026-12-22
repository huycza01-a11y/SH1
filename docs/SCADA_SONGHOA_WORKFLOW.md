# Đặc tả Ứng dụng Desktop & Workflow AI Agent — Hệ thống Xử lý Nước Cấp Sông Hỏa

## 1. Tổng quan Ứng dụng

Ứng dụng Desktop tự động hóa giám sát và điều khiển vận hành cho **Hệ thống Cấp nước Sông Hỏa** (giao diện SCADA vận hành qua UltraViewer kết hợp camera đồng hồ Trạm Phước Thuận trên giả lập NoxPlayer / ứng dụng Tiandy). Hệ thống được thiết kế theo mô hình **Multi-Agent tách biệt vai trò**, trong đó phân hệ điều khiển bên trong **Tab Vùng 8** được tách thành **2 Agent chuyên trách độc lập**:

- **Agent Ô 10 (Chỉnh Áp Suất Theo Khung Giờ)**: Tự động nhập giá trị áp suất vào đúng ô khung giờ real-time trên bảng `Timer` khi áp suất đồng hồ Trạm Phước Thuận vượt `3.5 bar` (giảm về `3.0 bar`).
- **Agent Ô 11 (Bật/Tắt Luân Phiên Bơm Cấp 1)**: Tự động chuyển cặp 2 bơm cấp 1 (`P0101`, `P0102`, `P0103`) theo 3 khung giờ cố định, kiểm tra lưu lượng `> 250 m³/h` kèm độ trễ `20 giây` và tự bật/tắt lại bơm nếu không lên lưu lượng.

Toàn bộ **thông số cảnh báo, ngưỡng liên động, lịch bơm và giới hạn an toàn** đều được quản lý trực tiếp trong **Màn hình Cài đặt (Settings UI)** với cơ chế áp dụng ngay (Hot-Reload) mà không cần sửa mã nguồn.

## 2. Kiến trúc Hệ thống & Phân tách Agent

Để tránh xung đột thao tác chuột/bàn phím trên cửa sổ UltraViewer và đảm bảo an toàn vận hành, hệ thống gồm **6 Agent độc lập** giao tiếp qua Local Event Bus (có khóa hàng đợi GUI Mutex dùng chung khi thao tác SCADA) và đọc cấu hình động từ **Settings Store**:

```mermaid
flowchart LR
    S["Màn hình Cài đặt (Settings UI / Hot-Reload)"] -.->|"Ngưỡng, Lịch ca, ROI, Discord"| C
    A["SCADA (UltraViewer) & NoxPlayer (Tiandy)"] --> B["1. Vision & OCR Monitor Agent (Vùng 1–6)"]
    B --> C["2. Rule Engine & Safety Watchdog"]
    C -->|"Báo cáo / Cảnh báo / Gọi"| D["3. Discord Bot & Voice Alert Agent"]
    C -->|"Cấp quyền phiên"| E["4. SCADA Auth Agent (Vùng 7)"]
    E -->|"GUI Mutex Lock (Tab Vùng 8)"| F1["5. Agent Ô 10: Chỉnh Áp Suất Timer"]
    E -->|"GUI Mutex Lock (Tab Vùng 8)"| F2["6. Agent Ô 11: Bật/Tắt Bơm Cấp 1"]
    F1 -->|"Ghi Setpoint khung giờ + Verify"| A
    F2 -->|"Chuyển ca + Check FM21 > 250 m3/h"| A
    D -->|"Xác nhận HITL / Dừng khẩn cấp"| C
```

| Phân hệ Agent | Phạm vi trên SCADA | Vai trò chính | Quyền hạn |
| :--- | :--- | :--- | :--- |
| **1. Vision & OCR Monitor Agent** | Vùng 1–6 | Chụp ROI định kỳ từ SCADA & NoxPlayer; đọc màu bơm, số liệu `FM21`, `pH51`, `Clo710`, `PS7016`/`SV` và camera Phước Thuận. | Chỉ đọc (Read-only) |
| **2. Rule Engine & Safety Watchdog** | Toàn hệ thống | So sánh ngưỡng từ Cài đặt, chống nhiễu (debounce), cấp khóa GUI Mutex và giám sát khóa an toàn. | Đánh giá & Điều phối |
| **3. Discord Bot & Voice Alert Agent** | Kênh Text & Voice | Gửi báo cáo định kỳ, cảnh báo sự cố kèm ảnh, gọi/phát âm thanh TTS trên Voice Channel và nhận lệnh vận hành viên. | Giao tiếp người vận hành |
| **4. SCADA Auth Agent** | Vùng 7 | Tự động đăng nhập SCADA theo quy tắc sao chép User ở ô trên dán xuống ô Password khi hết phiên hoặc trước khi điều khiển. | Chỉ thao tác hộp thoại Login |
| **5. Agent Ô 10 — Chỉnh Áp Suất Tự Động** | Ô 10 (trong Vùng 8) | Dựa vào áp suất đồng hồ Phước Thuận (Vùng 4); khi `> 3.5 bar`, nhập `3.0 bar` vào đúng ô `Timer` theo khung giờ real-time. | Ghi Setpoint áp suất (có khóa) |
| **6. Agent Ô 11 — Bật/Tắt Bơm Cấp 1 Tự Động** | Ô 11 (trong Vùng 8) | Chuyển cặp bơm `3,1 → 1,2 → 2,3` theo khung giờ; kiểm tra `FM21 > 250 m³/h`, chờ `20s`, tự tắt/bật lại bơm nếu chưa đạt. | Bật/Tắt bơm cấp 1 (có khóa) |

## 3. Bản đồ Các Vùng Chức Năng (ROI Mapping: Vùng 1–8 & Ô 10–11)

| Mã vùng | Vị trí trên giao diện | Tag / Thành phần quan sát | Giá trị mẫu trong ảnh | Nhiệm vụ chính của Agent |
| :---: | :--- | :--- | :--- | :--- |
| **Vùng 1** | Màn hình chính — `BƠM NƯỚC THÔ` | `P0101` (Bơm 1), `P0102` (Bơm 2), `P0103` (Bơm 3), `LS14` | `P0101`: Chạy (xanh); `P0102`, `P0103`: Dừng (đỏ) | Theo dõi trạng thái chạy/dừng theo thứ tự `1 → 2 → 3`, đối chiếu chéo với Vùng 2 & Ô 11. |
| **Vùng 2** | Màn hình chính — Lưu lượng cấp 1 | `FM21` (lưu lượng tức thời & tổng `m³`) | Tức thời: `291.7`; Tổng: `1677722.0` | Theo dõi lưu lượng về (`m³`), báo sự cố và cấp tín hiệu kiểm tra `> 250 m³/h` cho Agent Ô 11. |
| **Vùng 3** | Màn hình chính — pH nước sạch | `pH51` (cạnh `NTU51` = `0.46`, trên Bể chứa Ngăn 1–2) | `10.9` | Theo dõi liên tục, phát hiện và báo chênh lệch bất thường / trôi đầu dò. |
| **Vùng 4** | Cửa sổ `NoxPlayer1` → App `Tiandy` | Camera đồng hồ Trạm Phước Thuận (`SongHoa`, `Channel 1`) | Lưu lượng: `237.3 m³/h`; `Totalizer 1: 8744473.1 m³` | Đọc lưu lượng & áp suất đồng hồ; báo cáo/gọi Discord; kích hoạt Agent Ô 10 khi áp `> 3.5 bar`. |
| **Vùng 5** | Màn hình chính — Clo nước sạch | `Clo710` (tuyến `MẠNG LƯỚI`) | `0.60` mg/L | Theo dõi nồng độ Clo dư; thông báo hoặc gọi Discord khi vượt ngưỡng trên hoặc thấp ngưỡng dưới. |
| **Vùng 6** | Màn hình chính — Áp suất trạm bơm | `PS7016` (thực tế) & `SV` (cài đặt), cụm bơm cấp 2 `P7010`–`P7040` | `PS7016`: `4.0` bar; `SV`: `4.0` bar | Theo dõi độ bám áp suất thực tế so với `SV` và xác nhận hiệu lực sau khi Agent Ô 10 chỉnh áp. |
| **Vùng 7** | Thanh công cụ dưới — Biểu tượng User | Nút đăng nhập SCADA | Icon người dùng | Mở hộp thoại đăng nhập, sao chép User ở ô trên dán xuống ô Password. |
| **Vùng 8** | Thanh công cụ dưới — Bánh răng & Cờ lê | Nút mở trang Cài đặt / Điều khiển SCADA | Icon Settings (chứa Ô 10 & Ô 11) | Cổng vào duy nhất để Agent Ô 10 và Agent Ô 11 thực thi thao tác điều khiển riêng biệt. |
| **Ô 10** | Trang Vùng 8 — Cột phải cùng | 9 khung giờ `Timer` (`5h30-12h` … `5h-5h30`), `Setpoit Value`, `Present Value`, nút `Setpoit`/`Timer` | `20h30-22h`: `3.6`; `Setpoit Value`: `3.6`; `Present Value`: `3.5`; chế độ `Timer` đang bật | **Agent Ô 10** nhập `3.0 bar` vào đúng khung giờ real-time khi áp Phước Thuận `> 3.5 bar`. |
| **Ô 11** | Trang Vùng 8 — Cột thứ 2 | Nút `P0101`/`P0102`/`P0103` (`AUT` & `OFF`), `No. Pump` = `2` | `P0102/03 AUT` xanh; `P0101 OFF` xanh | **Agent Ô 11** tự động tắt/mở luân phiên 2 bơm cấp 1 theo khung giờ và retry khi `FM21 <= 250 m³/h`. |

## 4. Đặc tả Chi tiết Workflow Giám sát & Đăng nhập (Vùng 1 → Vùng 7)

Mọi ngưỡng cảnh báo, thời gian chống nhiễu và cờ bật/tắt gọi thoại đều đọc động từ **Màn hình Cài đặt** (Mục 7).

### Vùng 1 — Giám sát 3 Bơm Cấp 1 (`P0101`, `P0102`, `P0103`)

- Dùng phân loại màu HSV trên 3 vị trí cố định theo thứ tự từ trái sang phải: **Bơm 1 (`P0101`)**, **Bơm 2 (`P0102`)**, **Bơm 3 (`P0103`)** (Xanh lá = `RUNNING`, Đỏ = `STOPPED / FAULT`).
- Ghi nhận cặp bơm đang chạy và phát hiện bơm tự tắt ngoài ý muốn (không trùng thời điểm Agent Ô 11 đang chuyển ca) → Cảnh báo `CRITICAL` kèm ảnh chụp lên Discord.

### Vùng 2 — Giám sát Lưu lượng Bơm Cấp 1 (`FM21` tính theo `m³`)

- Cắt ROI `FM21`, tách 2 dòng OCR: `Q_raw` (lưu lượng tức thời `m³/h`) và `Total_raw` (tổng tích lũy `m³`), lọc nhiễu bằng trung vị 3 khung hình liên tiếp.
- Báo sự cố khi: (a) Có bơm chạy nhưng `Q_raw` thấp hơn ngưỡng cài đặt quá thời gian `debounce`; (b) Tổng `Total_raw` đứng yên ($\Delta\text{Total} = 0$) quá số phút cấu hình; (c) Lưu lượng lệch bất thường so với định mức số bơm đang chạy.
- Đồng thời cung cấp giá trị `Q_raw` real-time cho **Agent Ô 11** để kiểm tra điều kiện `> 250 m³/h` sau khi bật bơm.

### Vùng 3 — Giám sát pH Nước Sạch Sau Xử Lý (`pH51`)

- Đọc `pH51` định kỳ; phát hiện chênh lệch theo 3 lớp: (a) Ngoài dải `WARN/CRITICAL` trong Cài đặt (như mức `10.9` trên ảnh mẫu); (b) Biến thiên đột biến $|\Delta\text{pH51}|$ vượt ngưỡng trong cửa sổ thời gian; (c) Lệch so với mẫu đo tay đối chứng (`/lab_ph`).
- Gửi cảnh báo chi tiết mức chênh lệch, xu hướng và gợi ý kiểm tra `BỂ PAC` / `BỂ XÚT` hoặc đầu dò `pH51`.

### Vùng 4 — Đọc Camera Đồng hồ Trạm Phước Thuận (NoxPlayer / Tiandy)

- Xác định cửa sổ `NoxPlayer1`, cắt khung hình `Tiandy` (`Channel 1`), kiểm tra **Liveness** qua timestamp góc trên trái (nếu đứng hình quá timeout cấu hình hoặc mất `4G` → báo sự cố và **khóa tạm** lệnh hạ áp của Agent Ô 10).
- Tiền xử lý ảnh (CLAHE, lọc kênh màu xanh lục LCD) để đọc đồng thời **lưu lượng** (`m³/h`, `Totalizer 1`) và **áp suất đồng hồ** (`bar`).
- Gửi báo cáo định kỳ kèm ảnh cắt camera lên Discord; kích hoạt gọi thoại khi bất thường và gửi tín hiệu áp suất real-time sang **Agent Ô 10**.

### Vùng 5 — Giám sát Clo Dư Nước Sạch Bơm Đi (`Clo710`)

- Đọc `Clo710` (`mg/L`) liên tục; phát cảnh báo `WARN` khi tiệm cận biên và gửi thông báo khẩn **kèm gọi thoại Discord** khi vượt ngưỡng trên (`> Clo_max`) hoặc xuống thấp dưới ngưỡng dưới (`< Clo_min`) duy trì quá thời gian `debounce`, đồng thời theo dõi tốc độ rơi nhanh để cảnh báo sớm sự cố `BỒN CLORATOR`.

### Vùng 6 — Giám sát Áp Suất Thực Tế Tại Trạm Bơm (`PS7016` / `SV`)

- Đọc đồng thời `PS7016`, `SV` và tần số biến tần `F_INV` cụm bơm cấp 2 (`P7010`–`P7040`).
- Cảnh báo nếu sai lệch `|PS7016 - SV|` vượt ngưỡng kéo dài; đóng vai trò vòng phản hồi xác nhận sau khi **Agent Ô 10** cập nhật áp suất trong bảng `Timer`.

### Vùng 7 — SCADA Auth Agent (Tự động Đăng nhập)

1. Đưa cửa sổ `SCADA_SONGHOA` lên tiêu điểm, nhấp biểu tượng tài khoản tại **Vùng 7**.
2. Chờ hộp thoại đăng nhập xuất hiện, chọn toàn bộ nội dung ô **User** phía trên (`Ctrl + A` → `Ctrl + C`).
3. Chuyển xuống ô **Password** phía dưới và dán (`Ctrl + V`) đúng chuỗi User vừa copy (không lưu mật khẩu dạng plain text vào log).
4. Xác nhận đăng nhập (`OK` / `Enter`) và kiểm tra hộp thoại đóng thành công trước khi cấp quyền thao tác cho **Agent Ô 10** hoặc **Agent Ô 11**.

## 5. Đặc tả Chi tiết 2 Agent Điều Khiển Riêng Trong Tab Vùng 8 (Ô 10 & Ô 11)

### 5.1. Agent Ô 10 — Chỉnh Áp Suất Tự Động Theo Khung Giờ Real-Time

Agent Ô 10 chịu trách nhiệm giữ áp suất tuyến Phước Thuận trong giới hạn an toàn bằng cách ghi trực tiếp áp suất đặt vào đúng dòng khung giờ hiện hành của bảng `Timer` tại **Ô 10** (cột phải cùng trong Tab Vùng 8).

#### Bảng ánh xạ 9 khung giờ cài sẵn trên SCADA (Ô 10)

| STT | Nhãn khung giờ trên SCADA (Ô 10) | Khoảng thời gian real-time | Giá trị mặc định (ảnh mẫu) |
| :---: | :--- | :--- | :---: |
| 1 | `Timer: 5h30-12h` | `05:30 – 11:59` | `4.0` bar |
| 2 | `Timer: 12h-15h30` | `12:00 – 15:29` | `4.0` bar |
| 3 | `Timer: 15h30-20h30` | `15:30 – 20:29` | `4.0` bar |
| 4 | `Timer: 20h30-22h` | `20:30 – 21:59` | `3.6` bar |
| 5 | `Timer: 22h-23h` | `22:00 – 22:59` | `3.4` bar |
| 6 | `Timer: 23h-3h` | `23:00 – 02:59` | `3.2` bar |
| 7 | `Timer: 3h-4h` | `03:00 – 03:59` | `3.2` bar |
| 8 | `Timer: 4h-5h` | `04:00 – 04:59` | `3.2` bar |
| 9 | `Timer: 5h-5h30` | `05:00 – 05:29` | `3.4` bar |

#### Quy trình thực thi của Agent Ô 10

1. **Điều kiện kích hoạt**: Nhận áp suất đồng hồ Trạm Phước Thuận (`P_PhuocThuan`) từ **Vùng 4**. Khi `P_PhuocThuan > 3.5 bar` (ngưỡng chỉnh trong Cài đặt) duy trì liên tục qua thời gian chống nhiễu `confirm_duration` (mặc định `20–30 giây`) và camera không bị đứng hình.
2. **Xác định khung giờ real-time**: Lấy giờ thực tế hiện tại (ưu tiên đồng bộ theo đồng hồ góc trên phải SCADA hoặc giờ hệ thống `GMT+7`), tra bảng 9 khung giờ ở trên để xác định chính xác 1 ô `Timer` đang có hiệu lực (ví dụ lúc `20:50` → ô `Timer: 20h30-22h`).
3. **Chiếm khóa GUI & Mở Vùng 8**: Yêu cầu khóa `GUI Mutex`, kiểm tra đăng nhập qua **Vùng 7** nếu cần, mở **Vùng 8** và xác nhận chế độ `Timer` (nút phía dưới Ô 10) đang kích hoạt (chữ đỏ).
4. **Lưu giá trị gốc & Nhập áp suất mục tiêu `3.0 bar`**:
   - Đọc và lưu lại giá trị gốc của ô khung giờ hiện tại (ví dụ `3.6`) vào bộ nhớ tạm / SQLite để phục vụ báo cáo hoặc khôi phục sau.
   - Nhấp vào ô `Setpoint Value` của đúng khung giờ real-time trong **Ô 10**, xóa giá trị cũ, nhập **`3.0`** (giá trị mục tiêu chỉnh trong Cài đặt) và nhấn `Enter` để xác nhận.
5. **Xác minh & Báo cáo**:
   - Đọc lại dòng `Setpoit Value` (chữ vàng) ở cuối Ô 10 xác nhận đã chuyển về `3.0`.
   - Chờ `cooldown` và theo dõi `Present Value` (Ô 10) / `PS7016` (Vùng 6) cùng đồng hồ Phước Thuận (Vùng 4).
   - Gửi thông báo lên `#scada-dieu-khien` kèm ảnh chụp Ô 10 trước/sau; nếu sau `cooldown` áp Phước Thuận vẫn `> 3.5 bar` → phát cảnh báo `CRITICAL` + gọi thoại Discord.
6. **Xử lý khi chuyển sang khung giờ kế tiếp (Slot Rollover)**:
   - Khi đồng hồ bước sang khung giờ mới (ví dụ từ `20h30-22h` sang `22h-23h`), Agent có tùy chọn trong Cài đặt: **tự động khôi phục lại giá trị gốc** cho ô khung giờ cũ đã bị chỉnh xuống `3.0` (để ngày hôm sau không bị giữ cứng mức `3.0` bất thường), đồng thời tiếp tục giám sát áp Phước Thuận ở khung giờ mới.

### 5.2. Agent Ô 11 — Bật/Tắt Tự Động Bơm Cấp 1 Theo Khung Giờ & Kiểm Tra Lưu Lượng

Agent Ô 11 vận hành độc lập việc luân phiên 3 bơm cấp 1 (`P0101`, `P0102`, `P0103`) theo lịch 3 ca/ngày (luôn chạy song song 2 bơm, khớp với `No. Pump = 2` trên SCADA) và tự động xử lý sự cố bơm lên không đủ lưu lượng.

#### Lịch vận hành & Ma trận chuyển đổi bơm (Single-Swap Rotation)

| Khung giờ | Cặp bơm mục tiêu | Thời điểm giao ca | Cặp đang chạy trước đó | Bơm giữ nguyên | Thao tác thực hiện tại Ô 11 |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **`03:00 – 10:00`** | **Bơm 3 & Bơm 1** (`P0103`, `P0101`) | `03:00` | `2, 3` (`P0102`, `P0103`) | Bơm 3 (`P0103`) | **Tắt Bơm 2 (`P0102`)** → **Bật Bơm 1 (`P0101`)** |
| **`10:00 – 17:00`** | **Bơm 1 & Bơm 2** (`P0101`, `P0102`) | `10:00` | `3, 1` (`P0103`, `P0101`) | Bơm 1 (`P0101`) | **Tắt Bơm 3 (`P0103`)** → **Bật Bơm 2 (`P0102`)** |
| **`17:00 – 03:00`** | **Bơm 2 & Bơm 3** (`P0102`, `P0103`) | `17:00` | `1, 2` (`P0101`, `P0102`) | Bơm 2 (`P0102`) | **Tắt Bơm 1 (`P0101`)** → **Bật Bơm 3 (`P0103`)** |

#### Quy trình chuyển ca & Kiểm tra lưu lượng (`> 250 m³/h`, delay `20s`, tự bật/tắt lại)

```mermaid
flowchart TD
    A["Đến mốc giao ca (03:00 / 10:00 / 17:00)"] --> B["Đọc cặp bơm đang chạy tại Vùng 1"]
    B --> C["Chiếm GUI Mutex + Login Vùng 7 + Mở Ô 11 (Vùng 8)"]
    C --> D["Tắt bơm hết ca & Bật bơm vào ca theo ma trận (3,1 -> 1,2 -> 2,3)"]
    D --> E["Chuyển về màn hình chính đọc lưu lượng FM21 (Vùng 2)"]
    E --> F{"FM21 > 250 m3/h?"}
    F -->|"Có"| G["Hoàn tất chuyển ca & Gửi báo cáo Discord"]
    F -->|"Chưa"| H["Chờ delay 20 giây"]
    H --> I["Đọc lại FM21 (Vùng 2)"]
    I --> J{"FM21 > 250 m3/h?"}
    J -->|"Có"| G
    J -->|"Chưa"| K{"Đã đạt số lần thử lại tối đa?"}
    K -->|"Chưa"| L["Mở Ô 11: Tắt rồi Bật lại đúng bơm vừa khởi động"]
    L --> H
    K -->|"Đã đạt"| M["Dừng retry + Báo CRITICAL & Gọi thoại Discord"]
```

- **Chi tiết thao tác kiểm tra & thử lại (Retry Logic)**:
  1. Tại mốc giao ca (hoặc khi khởi động app phát hiện cặp bơm hiện tại lệch lịch và chế độ Auto đang bật), Agent đọc trạng thái thực tế của `P0101`, `P0102`, `P0103` tại **Vùng 1** để xác định chính xác bơm cần tắt và bơm cần bật theo đúng quy tắc:
     - Đang chạy `3, 1` → **Tắt 3, Bật 2** (thành `1, 2`).
     - Đang chạy `1, 2` → **Tắt 1, Bật 3** (thành `2, 3`).
     - Đang chạy `2, 3` → **Tắt 2, Bật 1** (thành `3, 1`).
  2. Chiếm khóa `GUI Mutex`, mở **Vùng 8** → thao tác trên các nút `P0101` / `P0102` / `P0103` tại **Ô 11** để tắt bơm cũ và bật bơm mới.
  3. Quay ra màn hình chính (nút Home góc dưới trái) đọc lưu lượng tức thời `FM21` tại **Vùng 2**:
     - Nếu `FM21 > 250 m³/h` → Xác nhận thành công ngay.
     - Nếu `FM21 <= 250 m³/h` → **Chờ delay đúng `20 giây`**, sau đó đọc lại `FM21`.
     - Nếu sau `20 giây` lưu lượng vẫn `<= 250 m³/h` → Mở lại **Ô 11**, thực hiện **Tắt rồi Bật lại chính bơm vừa bật đó** (có khoảng nghỉ `3–5 giây` giữa lệnh Tắt và Bật để bảo vệ khởi động từ/động cơ), rồi quay lại bước chờ `20 giây` kiểm tra `FM21`.
  4. **Giới hạn chống lặp vô hạn (Safety Cap)**: Số lần tự tắt/bật lại tối đa được cấu hình trong Cài đặt (mặc định `2` hoặc `3` lần). Nếu hết số lần thử mà `FM21` vẫn không lên trên `250 m³/h` → Dừng retry, gửi cảnh báo `CRITICAL` kèm ảnh chụp Vùng 1–2 và **gọi thoại Discord** cho vận hành viên kiểm tra hiện trường (tùy chọn trong Cài đặt: tự động bật dự phòng lại bơm vừa tắt trước đó để giữ lưu lượng nhà máy).

## 6. Cơ chế Khóa An toàn & Chống Xung đột (Safety Interlocks)

1. **Khóa hàng đợi điều khiển (GUI Mutex & Priority)**: Tại một thời điểm chỉ có duy nhất **Agent Ô 10** hoặc **Agent Ô 11** được phép điều khiển chuột/bàn phím trên cửa sổ `SCADA_SONGHOA`. Nếu hai yêu cầu xảy ra cùng lúc (ví dụ vừa đúng `17:00` đổi bơm vừa có áp Phước Thuận `> 3.5 bar`), lệnh hạ áp an toàn đường ống (**Agent Ô 10**) được ưu tiên thực thi trước, sau đó mới tới **Agent Ô 11**.
2. **Giới hạn cứng (Hard Limits)**: Mọi giá trị ghi vào Ô 10 phải nằm trong `[SV_hard_min, SV_hard_max]` (ví dụ `2.5 – 4.5 bar`); không bao giờ bật quá 2 bơm cấp 1 đồng thời trừ khi vận hành viên cho phép thủ công.
3. **Nhường quyền thao tác tay (Human Mouse Override)**: Khi phát hiện người trực ca di chuyển chuột thủ công, cả Agent Ô 10 và Ô 11 lập tức tạm dừng thao tác GUI trong khoảng thời gian cài đặt (mặc định `60 giây`).
4. **Chế độ vận hành & Dừng khẩn cấp (Kill Switch)**: Hỗ trợ 3 chế độ (`Chỉ giám sát` / `Xác nhận HITL qua Discord` / `Tự động có khóa`) và phím tắt cứng `Ctrl + Alt + Pause` + lệnh `/agent pause` để ngắt ngay quyền điều khiển.

## 7. Màn hình Cài đặt Thông số Cảnh báo & Điều khiển (Settings UI)

Toàn bộ ngưỡng cảnh báo và quy tắc điều khiển của cả 8 vùng cùng **Agent Ô 10 & Ô 11** được cấu hình trực tiếp trên giao diện **Cài đặt (Settings)**, tự động kiểm tra hợp lệ (`min < max`, giới hạn cứng), lưu lịch sử sửa đổi và áp dụng tức thì (**Hot-Reload**).

| Tab Cài đặt | Nhóm thông số cho phép tùy chỉnh | Hành động & Kiểm tra |
| :--- | :--- | :--- |
| **1. Bơm cấp 1 & Agent Ô 11 (Vùng 1, 2, Ô 11)** | Bật/tắt lịch tự động đổi bơm; chỉnh 3 khung giờ & cặp bơm (`03:00–10:00: 3,1`; `10:00–17:00: 1,2`; `17:00–03:00: 2,3`); ngưỡng lưu lượng đạt chuẩn `FM21` (mặc định `250 m³/h`); thời gian delay kiểm tra (mặc định `20s`); khoảng nghỉ tắt–bật lại (`3–5s`); số lần retry tối đa (mặc định `2`); tùy chọn bật lại bơm cũ nếu retry thất bại; cảnh báo đứng tổng `m³`. | Công tắc bật/tắt **Báo Discord** / **Gọi thoại** khi retry thất bại hoặc bơm tự tắt. |
| **2. Chất lượng nước: pH & Clo (Vùng 3 & 5)** | **pH (`pH51`)**: Dải `WARN` & `CRITICAL`, độ lệch đột biến $\Delta\text{pH}$, độ lệch đo tay. **Clo (`Clo710`)**: Ngưỡng `WARN` & `CRITICAL` (thấp/cao `mg/L`), tốc độ rơi nhanh, `debounce`. | Công tắc riêng cho **Nhắn cảnh báo** và **Gọi thoại Discord** từng mức. |
| **3. Áp suất & Agent Ô 10 (Vùng 4, 6, Ô 10)** | Bật/tắt tự động chỉnh áp Ô 10; ngưỡng áp Phước Thuận kích hoạt (mặc định `3.5 bar`); áp suất mục tiêu nhập vào Ô 10 (mặc định `3.0 bar`); thời gian xác nhận vượt áp (`confirm_duration`); timeout đứng hình camera Tiandy; bật/tắt tự khôi phục giá trị gốc khi sang khung giờ mới; ngưỡng lệch `\|PS7016 - SV\|`. | Bảng xem trước 9 khung giờ `Timer` SCADA + nút **Test ánh xạ khung giờ hiện tại**. |
| **4. An toàn & Đăng nhập (Vùng 7–8)** | Chế độ vận hành (`monitor` / `hitl` / `auto`); bật/tắt tự động đăng nhập Vùng 7; giới hạn cứng `SV_min – SV_max`; thời gian `cooldown`; thời gian nhường chuột thao tác tay; phím tắt Kill Switch. | Yêu cầu xác nhận 2 lần khi nới rộng giới hạn an toàn cứng. |
| **5. Discord & Báo cáo định kỳ** | Bot Token (lưu mã hóa Keyring), ID kênh (`#bao-cao`, `#canh-bao`, `#dieu-khien`, `Voice Channel`), Role ID trực ca, chu kỳ báo cáo, chu kỳ lặp giọng đọc TTS tiếng Việt. | Nút **Test gửi tin nhắn** và **Test gọi thoại Discord**. |
| **6. Hiệu chỉnh Vùng ROI** | Chu kỳ chụp ảnh; tọa độ ROI cho Vùng 1–8, 9 ô `Timer` của **Ô 10** và 6 nút bơm (`AUT`/`OFF`) của **Ô 11**. | Kéo thả khung trực tiếp trên ảnh chụp màn hình SCADA & NoxPlayer + xem trước OCR. |

## 8. Tích hợp Báo cáo & Gọi Cảnh báo qua Discord

- **Kênh đề xuất**: `#scada-bao-cao` (báo cáo định kỳ + ảnh camera Phước Thuận), `#scada-canh-bao` (sự cố `WARN`/`CRITICAL`), `#scada-dieu-khien` (nhật ký Agent Ô 10, Agent Ô 11 và nút duyệt HITL), `Voice Channel — Trực Ca Sông Hỏa` (Bot tự vào kênh phát còi + giọng đọc TTS tiếng Việt khi có sự cố bật gọi thoại).
- **Phương án gọi cảnh báo**: Ưu tiên **Native Discord Voice Alert** (máy trực ca treo sẵn trong kênh thoại) kết hợp tùy chọn cầu nối cảnh báo khẩn (Pushover / Telegram Call) nếu không có `/ack` sau thời gian cài đặt.
- **Lệnh tương tác**: `/status` (xem nhanh 6 vùng + ảnh Phước Thuận), `/pump <1|2|3> <on|off>` (gọi Agent Ô 11 thủ công), `/set_timer_sv <bar>` (gọi Agent Ô 10 chỉnh ô khung giờ hiện tại), `/mode <monitor|hitl|auto>`, `/ack` (tắt lặp còi/giọng nói).

## 9. Đề xuất Tech Stack & Cấu trúc Lưu trữ (`settings.yaml`)

- **Desktop App & Settings UI**: `Python (PySide6 / CustomTkinter)` hoặc `Tauri (Rust + React)`.
- **Vision & OCR**: `mss`, `OpenCV`, `PaddleOCR` / `EasyOCR` + Vision model nhẹ cho đồng hồ camera Phước Thuận.
- **GUI Automation**: `pywinauto` / `pyautogui` + `pyperclip`.
- **Discord & TTS**: `discord.py[voice]` + `PyNaCl` + `FFmpeg` + `edge-tts`.
- **Lưu trữ**: `SQLite` (lịch sử thông số, nhật ký Agent Ô 10 & Ô 11, audit log Cài đặt) + `settings.yaml` (đồng bộ tự động với giao diện Cài đặt).

```yaml
system:
  name: "SCADA_SONGHOA_AGENT"
  mode: "hitl"                      # monitor | hitl | auto
  poll_interval_sec: 5
  scada_window_title: "SCADA_SONGHOA"
  nox_window_title: "NoxPlayer1"
  kill_switch_hotkey: "ctrl+alt+pause"

agent_10_pressure_timer:            # Chỉnh trực tiếp trong Tab Cài đặt 3
  enabled: true
  trigger_phuoc_thuan_bar: 3.5
  target_setpoint_bar: 3.0
  confirm_duration_sec: 25
  cooldown_sec: 240
  restore_original_on_slot_change: true
  sv_hard_min_bar: 2.5
  sv_hard_max_bar: 4.5
  timer_slots:
    - { label: "5h30-12h",  start: "05:30", end: "12:00", default_bar: 4.0 }
    - { label: "12h-15h30", start: "12:00", end: "15:30", default_bar: 4.0 }
    - { label: "15h30-20h30", start: "15:30", end: "20:30", default_bar: 4.0 }
    - { label: "20h30-22h", start: "20:30", end: "22:00", default_bar: 3.6 }
    - { label: "22h-23h",   start: "22:00", end: "23:00", default_bar: 3.4 }
    - { label: "23h-3h",    start: "23:00", end: "03:00", default_bar: 3.2 }
    - { label: "3h-4h",     start: "03:00", end: "04:00", default_bar: 3.2 }
    - { label: "4h-5h",     start: "04:00", end: "05:00", default_bar: 3.2 }
    - { label: "5h-5h30",   start: "05:00", end: "05:30", default_bar: 3.4 }

agent_11_raw_pump_scheduler:        # Chỉnh trực tiếp trong Tab Cài đặt 1
  enabled: true
  min_flow_verify_m3h: 250.0
  verify_delay_sec: 20
  restart_off_pause_sec: 4
  max_retry_count: 2
  fallback_restore_prev_pump: false
  schedule:
    - { start: "03:00", end: "10:00", pumps: [3, 1], transition_off: 2, transition_on: 1 }
    - { start: "10:00", end: "17:00", pumps: [1, 2], transition_off: 3, transition_on: 2 }
    - { start: "17:00", end: "03:00", pumps: [2, 3], transition_off: 1, transition_on: 3 }

alerts:                             # Toàn bộ chỉnh trực tiếp trên Settings UI
  zone1_pumps:
    alert_on_unexpected_stop: true
    voice_call_discord: true
  zone2_flow_fm21:
    min_flow_m3h: 250.0
    stagnant_totalizer_min: 10
    debounce_sec: 20
    notify_discord: true
    voice_call_discord: true
  zone3_ph51:
    warn_min: 6.7
    warn_max: 8.2
    critical_min: 6.5
    critical_max: 8.5
    max_delta_step: 0.5
    delta_window_min: 10
    max_lab_drift: 0.3
    debounce_sec: 20
    notify_discord: true
    voice_call_discord: false
  zone4_phuoc_thuan:
    warn_pressure_bar: 3.3
    cam_freeze_timeout_sec: 60
    notify_discord: true
    voice_call_discord: true
  zone5_clo710:
    warn_min_mg_l: 0.35
    warn_max_mg_l: 0.75
    critical_min_mg_l: 0.30
    critical_max_mg_l: 0.80
    rapid_drop_mg_l_per_5min: 0.15
    debounce_sec: 20
    notify_discord: true
    voice_call_discord: true
  zone6_station_pressure:
    max_pv_sv_diff_bar: 0.5
    diff_duration_min: 3
    notify_discord: true
    voice_call_discord: true

control_safety:
  auto_login_zone7: true
  human_mouse_override_pause_sec: 60

discord:
  bot_token_ref: "KEYRING:DISCORD_BOT_TOKEN"
  report_channel_id: ""
  alert_channel_id: ""
  control_channel_id: ""
  voice_channel_id: ""
  oncall_role_id: ""
  report_interval_min: 30
  voice_repeat_interval_sec: 45
```

## 10. Thông tin Cần Bổ sung Khi Bắt đầu Lập trình

Với ảnh chụp bên trong Tab Vùng 8 (`Ô 10` và `Ô 11`) đã rõ ràng, để chuyển sang viết mã nguồn hoàn chỉnh chỉ còn cần xác nhận thêm 2 điểm nhỏ:

1. **Ảnh chụp hộp thoại đăng nhập Vùng 7**: Để xác định vị trí chính xác ô User, ô Password và nút xác nhận đăng nhập.
2. **Cách hiển thị áp suất trên camera Vùng 4 (`Tiandy`)**: Xác nhận áp suất Trạm Phước Thuận hiển thị luân phiên trên cùng màn hình LCD xanh hay ở đồng hồ riêng trong khung hình camera.
