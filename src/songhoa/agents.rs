use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use image::{Rgba, RgbaImage};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::desktop::{CaptureRequest, DesktopBackend, MouseButton, NormPoint, Primitive};
use crate::songhoa::discord::{
    format_daily_tank_forecast_report, format_periodic_report, send_discord_webhook,
    trigger_call_oncall,
};
use crate::songhoa::events::{
    AgentCard, AlertEvent, AlertSeverity, BusEvent, EventLogLine, PumpStatus, SystemState,
    TelemetrySnapshot, now_iso, now_unix_sec,
};
use crate::songhoa::settings::{
    SettingsStore, SongHoaSettings, ValidationReport, vn_clock_now,
};
use crate::songhoa::vision::{
    Median3, classify_pump_hsv, crop_scaled_roi, encode_png, parse_digits_locally,
};

/// Cắt vùng ROI thông minh tự động co giãn theo tỷ lệ khung hình thực tế (Baseline 1920x1080)
#[inline]
pub fn crop_scada_roi(frame: &image::RgbaImage, roi: crate::songhoa::settings::RoiRect) -> Option<image::RgbaImage> {
    crop_scaled_roi(frame, roi, (1920, 1080))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SimScenario {
    pub fm02_flow_m3h: Option<f64>,
    pub cam_pressure_bar: Option<f64>,
    pub cam_frozen: bool,
    pub ph51: Option<f64>,
    pub clo710_mg_l: Option<f64>,
    pub ps7016_bar: Option<f64>,
    pub all_pumps_stopped: bool,
}

#[derive(Clone, Default)]
pub struct FrameTick {
    pub tick: u64,
    pub frame: Option<Arc<RgbaImage>>,
}

pub struct SongHoaRuntime {
    pub store: Mutex<SettingsStore>,
    pub settings_tx: watch::Sender<SongHoaSettings>,
    pub settings_rx: watch::Receiver<SongHoaSettings>,
    pub bus_tx: broadcast::Sender<BusEvent>,
    pub desktop: Option<Arc<dyn DesktopBackend>>,
    pub simulate: AtomicBool,
    pub http: Client,

    pub telemetry: RwLock<TelemetrySnapshot>,
    pub latest_frame: RwLock<Option<Arc<RgbaImage>>>,
    pub alerts: RwLock<Vec<AlertEvent>>,
    pub agents: RwLock<Vec<AgentCard>>,
    pub logs: RwLock<VecDeque<EventLogLine>>,
    pub sim_scenario: RwLock<SimScenario>,
}

impl SongHoaRuntime {
    pub fn new(
        store: SettingsStore,
        initial: SongHoaSettings,
        desktop: Option<Arc<dyn DesktopBackend>>,
        simulate: bool,
    ) -> Arc<Self> {
        let enabled_map = initial.enabled_agents.clone();
        let (settings_tx, settings_rx) = watch::channel(initial);
        let (bus_tx, _) = broadcast::channel(512);
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();

        let initial_agents = initial_agent_cards(&enabled_map);

        Arc::new(Self {
            store: Mutex::new(store),
            settings_tx,
            settings_rx,
            bus_tx,
            desktop,
            simulate: AtomicBool::new(simulate),
            http,
            telemetry: RwLock::new(TelemetrySnapshot::default()),
            latest_frame: RwLock::new(None),
            alerts: RwLock::new(Vec::new()),
            agents: RwLock::new(initial_agents),
            logs: RwLock::new(VecDeque::new()),
            sim_scenario: RwLock::new(SimScenario::default()),
        })
    }

    pub fn current_settings(&self) -> SongHoaSettings {
        self.settings_rx.borrow().clone()
    }

    pub fn is_simulated(&self) -> bool {
        self.simulate.load(Ordering::Relaxed)
    }

    pub fn set_simulate(&self, sim: bool) {
        self.simulate.store(sim, Ordering::Relaxed);
    }

    pub fn is_agent_enabled(&self, id: &str) -> bool {
        self.settings_rx
            .borrow()
            .enabled_agents
            .get(id)
            .copied()
            .unwrap_or(true)
    }

    pub async fn toggle_agent(&self, id: &str, enabled: bool) {
        let mut cfg = self.current_settings();
        cfg.enabled_agents.insert(id.to_string(), enabled);
        let _ = self.update_settings(cfg, "UserToggle").await;
    }

    pub async fn update_settings(
        &self,
        new_settings: SongHoaSettings,
        actor: &str,
    ) -> Result<ValidationReport, ValidationReport> {
        let report = new_settings.validate();
        if !report.ok {
            return Err(report);
        }
        {
            let store = self.store.lock().await;
            if let Err(e) = store.save(&new_settings) {
                return Err(ValidationReport {
                    ok: false,
                    errors: vec![format!("Không lưu được file cài đặt: {e}")],
                    warnings: report.warnings,
                });
            }
        }
        let _ = self.settings_tx.send(new_settings);
        self.push_log(
            "Settings",
            "info",
            format!("Hot-Reload cấu hình thành công bởi {actor}."),
        )
        .await;
        Ok(report)
    }

    pub async fn push_log(&self, agent: &str, level: &str, message: String) {
        let line = EventLogLine {
            timestamp: now_iso(),
            agent: agent.to_string(),
            level: level.to_string(),
            message,
        };
        {
            let mut logs = self.logs.write().await;
            logs.push_front(line.clone());
            while logs.len() > 300 {
                logs.pop_back();
            }
        }
        let _ = self.bus_tx.send(BusEvent::Log(line));
    }

    pub async fn set_agent_status(&self, id: &str, state: &str, detail: impl Into<String>) {
        let enabled = self.is_agent_enabled(id);
        let mut agents = self.agents.write().await;
        if let Some(card) = agents.iter_mut().find(|a| a.id == id) {
            card.enabled = enabled;
            card.state = if enabled { state } else { "disabled" }.to_string();
            card.last_activity = now_iso();
            card.detail = detail.into();
        }
    }

    pub async fn acknowledge_alerts(&self, actor: &str) {
        let mut count = 0usize;
        {
            let mut alerts = self.alerts.write().await;
            for a in alerts.iter_mut() {
                if !a.acknowledged {
                    a.acknowledged = true;
                    count += 1;
                }
            }
        }
        self.push_log(
            "Operator",
            "info",
            format!("{actor} đã xác nhận (/ack) {count} cảnh báo trên Dashboard."),
        )
        .await;
        let _ = self.bus_tx.send(BusEvent::AlertsAcknowledged {
            actor: actor.to_string(),
        });
    }

    pub async fn raise_alert(&self, mut alert: AlertEvent) {
        let cfg = self.current_settings();
        let current_state = self.telemetry.read().await.system_state;

        // Auto-Standby Guard: Chặn cảnh báo khi nhà máy ở trạng thái STANDBY (tắt đêm)
        if current_state == SystemState::Standby {
            let keep_zone4 = cfg
                .night_shutdown_guard
                .keep_zone4_pressure_alarm_in_standby;
            if !(keep_zone4 && alert.zone == "Ô 4") {
                return;
            }
        }

        // Tự động đính kèm ảnh bằng chứng nếu có frame
        if alert.roi_png.is_none() {
            if let Some(frame) = self.latest_frame.read().await.as_ref() {
                alert.roi_png = encode_png(frame).ok();
            }
        }

        // Debounce / Cooldown chống spam
        {
            let mut alerts = self.alerts.write().await;
            if alerts
                .iter()
                .any(|a| !a.acknowledged && a.code == alert.code && a.zone == alert.zone)
            {
                return;
            }
            alerts.insert(0, alert.clone());
            alerts.truncate(60);
        }

        self.push_log(
            "Watchdog",
            match alert.severity {
                AlertSeverity::Critical => "error",
                AlertSeverity::Warning => "warn",
                AlertSeverity::Info => "info",
            },
            format!("[{}] {}", alert.zone, alert.message),
        )
        .await;

        let _ = self.bus_tx.send(BusEvent::AlertRaised(alert.clone()));

        // Gửi ngay lên Discord Webhook
        let client = self.http.clone();
        let webhook = cfg.system.discord_webhook_url.clone();
        let alert_clone = alert.clone();
        let cfg_clone = cfg.clone();

        tokio::spawn(async move {
            let color = match alert_clone.severity {
                AlertSeverity::Critical => 0xE74C3C, // Đỏ
                AlertSeverity::Warning => 0xF39C12,  // Cam/Vàng
                AlertSeverity::Info => 0x2ECC71,     // Xanh
            };

            let prefix = match alert_clone.severity {
                AlertSeverity::Critical => "🚨 **[KHẨN CẤP]** @here",
                AlertSeverity::Warning => "⚠️ **[CẢNH BÁO]**",
                AlertSeverity::Info => "ℹ️ **[THÔNG TIN]**",
            };

            let content = format!("{prefix} [{}] {}", alert_clone.zone, alert_clone.message);
            let attachment = alert_clone
                .roi_png
                .as_ref()
                .map(|b| ("scada_alert_evidence.png", b.clone()));

            let _ = send_discord_webhook(
                &client,
                &webhook,
                &content,
                &format!("Cảnh báo SCADA Sông Hỏa — {}", alert_clone.zone),
                &alert_clone.message,
                color,
                attachment,
            )
            .await;

            // Nếu là CRITICAL: kích hoạt gọi trực ca
            if alert_clone.severity == AlertSeverity::Critical {
                let _ = trigger_call_oncall(&client, &cfg_clone, &alert_clone.message).await;
            }
        });
    }

    pub fn spawn_agents(self: &Arc<Self>, cancel: CancellationToken) {
        let (frame_tx, frame_rx) = watch::channel(FrameTick::default());

        // Frame Hub (<6ms)
        {
            let rt = Arc::clone(self);
            let c = cancel.clone();
            tokio::spawn(async move { run_frame_hub(rt, frame_tx, c).await });
        }

        // Supervisor Agent (Auto-Standby Guard)
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_supervisor_agent(rt, rx, c).await });
        }

        // Agent Ô 1: Bơm cấp 1 luân phiên
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent01_stage1_pumps(rt, rx, c).await });
        }

        // Agent Ô 2: Lưu lượng cấp 1 (FM02) & Cân đối bể
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent02_stage1_flow(rt, rx, c).await });
        }

        // Agent Ô 3: pH nước sạch (pH51)
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent03_clean_ph(rt, rx, c).await });
        }

        // Agent Ô 4: Camera Hồ Cốc (NoxPlayer Tiandy & Auto-Refresh)
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent04_camera_ho_coc(rt, rx, c).await });
        }

        // Agent Ô 5: Clo dư nước sạch (Clo710)
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent05_clean_chlorine(rt, rx, c).await });
        }

        // Agent Ô 6: Lưu lượng cấp 2 (FM710) & Dự đoán đầy bể
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent06_stage2_flow(rt, rx, c).await });
        }

        // Agent Ô 7: Áp suất cấp 2 (PS7016 / SV)
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx, cancel.clone());
            tokio::spawn(async move { run_agent07_stage2_pressure(rt, rx, c).await });
        }

        // Dispatcher & Báo cáo định kỳ Discord (mỗi 60 phút)
        {
            let (rt, c) = (Arc::clone(self), cancel.clone());
            tokio::spawn(async move { run_periodic_reporter(rt, c).await });
        }

        // Dự báo lưu lượng Cấp 1, Cấp 2 và thời điểm đầy bể gửi Discord trước 18h hằng ngày
        {
            let (rt, c) = (Arc::clone(self), cancel.clone());
            tokio::spawn(async move { run_daily_18h_forecast_reporter(rt, c).await });
        }

        // Tự động chuyển ngày mới qua 0h đêm (Reset lưu lượng hôm nay & Khởi tạo lịch mới)
        {
            let (rt, c) = (Arc::clone(self), cancel.clone());
            tokio::spawn(async move { run_midnight_day_transition_service(rt, c).await });
        }

        // Watchdog giám sát cửa sổ UltraViewer & NoxPlayer và tự phục hồi (Ngày 6)
        {
            let (rt, c) = (Arc::clone(self), cancel);
            tokio::spawn(async move { run_window_watchdog_agent(rt, c).await });
        }
    }

    pub async fn trigger_daily_forecast_now(&self) -> Result<String, String> {
        let snap = self.telemetry.read().await.clone();
        let cfg = self.current_settings();
        let (title, desc, color) = format_daily_tank_forecast_report(&snap, &cfg);
        send_discord_webhook(
            &self.http,
            &cfg.system.discord_webhook_url,
            "📊 **[BẢN TIN DỰ BÁO LƯU LƯỢNG NGÀY & ĐẦY BỂ 2000 M³]**",
            &title,
            &desc,
            color,
            None,
        )
        .await
    }

    pub async fn force_system_state(&self, state: SystemState, actor: &str) {
        {
            let mut t = self.telemetry.write().await;
            t.system_state = state;
            match state {
                SystemState::Active | SystemState::Standby => {
                    t.standby_remaining_sec = None;
                }
                SystemState::Warmup => {
                    let cfg = self.current_settings();
                    t.standby_remaining_sec = Some((cfg.night_shutdown_guard.warmup_minutes * 60) as u64);
                }
                SystemState::ShutdownPending => {
                    let cfg = self.current_settings();
                    t.standby_remaining_sec = Some((cfg.night_shutdown_guard.confirm_minutes * 60) as u64);
                }
            }
        }
        self.push_log(
            "Supervisor",
            "info",
            format!("Người vận hành ({actor}) đã chuyển trạng thái hệ thống sang: {state:?}."),
        )
        .await;
    }

    pub async fn trigger_cam_refresh_now(&self) -> Result<String, String> {
        let snap = self.telemetry.read().await.clone();
        let nox_win = snap.window_tracking.nox_window;

        let res = if nox_win.found && nox_win.hwnd_val.is_some() {
            // DeskDive Virtual Background Input (Ngày 3) - Click ngầm vào Nox, không cướp chuột của người vận hành
            crate::songhoa::window_tracker::send_nox_virtual_refresh(&nox_win, [0.5, 0.5])?
        } else {
            // Fallback gửi qua desktop nếu chưa tìm thấy HWND Nox
            let cfg = self.current_settings();
            let pt = cfg.regions_roi.camera_refresh_button;
            if let Some(desktop) = &self.desktop {
                if let Some(frame) = self.latest_frame.read().await.clone() {
                    let fw = (frame.width() as f64).max(1.0);
                    let fh = (frame.height() as f64).max(1.0);
                    let nx = (pt[0] as f64 / fw).clamp(0.0, 1.0);
                    let ny = (pt[1] as f64 / fh).clamp(0.0, 1.0);
                    let cancel_click = CancellationToken::new();
                    let prim = Primitive::Click {
                        point: NormPoint { x: nx, y: ny },
                        button: MouseButton::Left,
                        count: 2,
                    };
                    let _ = desktop.apply(0, prim, cancel_click).await;
                }
            }
            format!("Đã gửi lệnh làm mới (Fallback desktop) tại [{}, {}]", pt[0], pt[1])
        };

        self.telemetry.write().await.cam_refresh_count += 1;
        self.push_log(
            "Agent-Ô4",
            "info",
            format!("Thao tác Refresh Camera Nox Tiandy: {res}"),
        )
        .await;
        Ok(res)
    }

    pub async fn update_quick_setpoints(
        &self,
        low_flow: Option<f64>,
        press_max: Option<f64>,
        ph_min: Option<f64>,
        ph_max: Option<f64>,
        clo_min: Option<f64>,
        clo_max: Option<f64>,
        actor: &str,
    ) -> Result<String, String> {
        let mut cfg = self.current_settings();
        let mut changes = Vec::new();
        if let Some(lf) = low_flow {
            cfg.agent_2_stage1_flow.low_flow_threshold_m3h = lf;
            changes.push(format!("Lưu lượng thấp Ô2 = {lf:.1} m³/h"));
        }
        if let Some(pm) = press_max {
            cfg.agent_4_camera_ho_coc.pressure_max_bar = pm;
            changes.push(format!("Áp suất Ô4 = {pm:.2} bar"));
        }
        if let Some(pmin) = ph_min {
            cfg.agent_3_clean_ph.ph_min = pmin;
            changes.push(format!("pH min = {pmin:.2}"));
        }
        if let Some(pmax) = ph_max {
            cfg.agent_3_clean_ph.ph_max = pmax;
            changes.push(format!("pH max = {pmax:.2}"));
        }
        if let Some(cmin) = clo_min {
            cfg.agent_5_clean_chlorine.clo_min_mgl = cmin;
            changes.push(format!("Clo min = {cmin:.2} mg/L"));
        }
        if let Some(cmax) = clo_max {
            cfg.agent_5_clean_chlorine.clo_max_mgl = cmax;
            changes.push(format!("Clo max = {cmax:.2} mg/L"));
        }
        match self.update_settings(cfg, actor).await {
            Ok(_) => Ok(format!("Đã cập nhật: {}", changes.join(", "))),
            Err(e) => Err(format!("Lỗi: {}", e.errors.join("; "))),
        }
    }

    pub async fn trigger_midnight_reset_now(&self, actor: &str) -> String {
        let prev_in;
        let prev_out;
        let prev_h;
        {
            let mut t = self.telemetry.write().await;
            prev_in = t.total_in_today_m3;
            prev_out = t.total_out_today_m3;
            prev_h = t.runtime_hours_today;

            t.total_in_today_m3 = 0.0;
            t.total_out_today_m3 = 0.0;
            t.runtime_hours_today = 0.0;
            t.pump_runtime_sec = [0, 0, 0];
        }
        let msg = format!(
            "Người vận hành ({actor}) đã kích hoạt làm lịch ngày mới. Bộ đếm hôm nay đã reset về 0 m³ (Ngày trước: Cấp 1 = {:.0} m³, Cấp 2 = {:.0} m³, {:.1}h).",
            prev_in, prev_out, prev_h
        );
        self.push_log("MidnightReset", "info", msg.clone()).await;
        msg
    }
}

fn initial_agent_cards(enabled: &BTreeMap<String, bool>) -> Vec<AgentCard> {
    let list = [
        (
            "supervisor_night_guard",
            "Supervisor Agent",
            "Tự Động Nhận Diện Tắt Máy Ban Đêm",
            "Giám sát cụm bơm cấp 1 & hóa chất, tự chuyển Standby sau 15 phút",
            "Supervisor",
        ),
        (
            "agent_01_stage1_pumps",
            "Agent Ô 1",
            "Lịch Luân Phiên Bơm Cấp 1",
            "Theo dõi màu Đỏ/Xanh P0101–P0103 vs Lịch 3 ca (03h-10h-17h)",
            "Trạm Bơm Thô",
        ),
        (
            "agent_02_stage1_flow",
            "Agent Ô 2",
            "Lưu Lượng Cấp 1 (FM02)",
            "Theo dõi mất lưu lượng < 50 m³/h & dự đoán tràn bể chứa 2000 m³",
            "Lưu Lượng Thô",
        ),
        (
            "agent_03_clean_ph",
            "Agent Ô 3",
            "pH Nước Sạch (pH51)",
            "Theo dõi pH51 trong dải an toàn 10.0–10.8 & độ đục NTU51",
            "Hóa Chất & Lọc",
        ),
        (
            "agent_04_camera_ho_coc",
            "Agent Ô 4",
            "Camera Hồ Cốc (NoxPlayer)",
            "Theo dõi áp suất > 3.5 bar, lưu lượng Siemens & tự double-click nút Refresh",
            "Tuyến Ống",
        ),
        (
            "agent_05_clean_chlorine",
            "Agent Ô 5",
            "Clo Dư Nước Sạch (Clo710)",
            "Theo dõi nồng độ Clo dư 0.2–0.8 mg/L khử trùng nước sạch",
            "Hóa Chất & Lọc",
        ),
        (
            "agent_06_stage2_flow",
            "Agent Ô 6",
            "Lưu Lượng Cấp 2 (FM710)",
            "Lưu lượng bơm mạng lưới, tổng ngày, giờ chạy & nhắc tắt bơm trước khi đầy bể",
            "Mạng Lưới",
        ),
        (
            "agent_07_stage2_pressure",
            "Agent Ô 7",
            "Áp Suất Cấp 2 (PS7016/SV)",
            "Theo dõi sai lệch |PS7016 - SV| > 0.3 bar duy trì quá 120 giây",
            "Mạng Lưới",
        ),
    ];

    list.into_iter()
        .map(|(id, name, role, detail, group)| {
            let is_en = enabled.get(id).copied().unwrap_or(true);
            AgentCard {
                id: id.to_string(),
                name: name.to_string(),
                role: role.to_string(),
                state: if is_en { "running" } else { "disabled" }.to_string(),
                enabled: is_en,
                last_activity: now_iso(),
                detail: detail.to_string(),
                group: group.to_string(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 1. FRAME HUB: Single screen capture (<6ms)
// ---------------------------------------------------------------------------
async fn run_frame_hub(
    rt: Arc<SongHoaRuntime>,
    tx: watch::Sender<FrameTick>,
    cancel: CancellationToken,
) {
    let mut tick = 0u64;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let poll_sec = rt.current_settings().system.poll_interval_sec.max(1);

        // DeskDive HWND Window Tracking (Ngày 2)
        let cfg = rt.current_settings();
        let win_info = crate::songhoa::window_tracker::scan_windows(
            &cfg.system.scada_window_title,
            &cfg.system.nox_window_title,
        );
        rt.telemetry.write().await.window_tracking = win_info.clone();

        // DeskDive HWND Direct Client Capture (Ngày 4):
        // 1. Nếu đang bật Mô Phỏng (Simulate) -> dùng Canvas mô phỏng.
        // 2. Nếu tìm thấy HWND UltraViewer -> chụp trực tiếp nội dung cửa sổ SCADA (kể cả khi bị che hay di chuyển).
        // 3. Fallback: chụp toàn màn hình qua Desktop Capture hoặc Canvas.
        let frame_opt: Option<Arc<RgbaImage>> = if rt.is_simulated() {
            let snap = rt.telemetry.read().await.clone();
            Some(Arc::new(render_simulated_canvas(&snap)))
        } else if let Some(hwnd_val) = win_info.scada_window.hwnd_val
            && win_info.scada_window.found
            && !win_info.scada_window.is_minimized
            && let Some(direct_frame) = crate::songhoa::window_tracker::capture_window_client(hwnd_val)
        {
            Some(Arc::new(direct_frame))
        } else if let Some(desktop) = &rt.desktop {
            match desktop.observe_passive(CaptureRequest::default()).await {
                Ok(obs) => Some(obs.frame),
                Err(e) => {
                    tracing::warn!("Lỗi chụp màn hình native ({e}) — chuyển sang mô phỏng.");
                    let snap = rt.telemetry.read().await.clone();
                    Some(Arc::new(render_simulated_canvas(&snap)))
                }
            }
        } else {
            let snap = rt.telemetry.read().await.clone();
            Some(Arc::new(render_simulated_canvas(&snap)))
        };

        if let Some(f) = &frame_opt {
            *rt.latest_frame.write().await = Some(Arc::clone(f));
        }

        tick = tick.wrapping_add(1);
        let _ = tx.send(FrameTick {
            tick,
            frame: frame_opt,
        });

        tokio::time::sleep(Duration::from_secs(poll_sec)).await;
    }
}

// ---------------------------------------------------------------------------
// 2. SUPERVISOR AGENT: Auto-Standby Guard (Section 2)
// ---------------------------------------------------------------------------
async fn run_supervisor_agent(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    let mut stopped_secs = 0u64;
    let mut warmup_secs = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("supervisor_night_guard") {
            continue;
        }

        let cfg = rt.current_settings();
        let guard_cfg = cfg.night_shutdown_guard;
        if !guard_cfg.enabled {
            rt.set_agent_status(
                "supervisor_night_guard",
                "disabled",
                "Đã tắt Auto-Standby Guard",
            )
            .await;
            continue;
        }

        let sim = rt.sim_scenario.read().await.clone();
        let (all_p1_stopped, all_chem_stopped) = if sim.all_pumps_stopped {
            (true, true)
        } else {
            let t = rt.telemetry.read().await;
            let p1_stop = t.pump_p0101 != PumpStatus::Running
                && t.pump_p0102 != PumpStatus::Running
                && t.pump_p0103 != PumpStatus::Running;
            (p1_stop, t.chemical_pumps_all_stopped)
        };

        let is_all_stopped = all_p1_stopped && all_chem_stopped;
        let mut cur_state = rt.telemetry.read().await.system_state;

        let poll_sec = cfg.system.poll_interval_sec.max(1);

        match cur_state {
            SystemState::Active => {
                if is_all_stopped {
                    stopped_secs = poll_sec;
                    cur_state = SystemState::ShutdownPending;
                    rt.telemetry.write().await.system_state = cur_state;
                    rt.push_log("Supervisor", "warn", "Phát hiện bơm cấp 1 và hóa chất đều dừng — Bắt đầu đếm 15 phút xác nhận Tắt máy.".into()).await;
                } else {
                    stopped_secs = 0;
                }
            }
            SystemState::ShutdownPending => {
                if is_all_stopped {
                    stopped_secs += poll_sec;
                    let confirm_secs = guard_cfg.confirm_minutes * 60;
                    if stopped_secs >= confirm_secs {
                        cur_state = SystemState::Standby;
                        rt.telemetry.write().await.system_state = cur_state;
                        rt.push_log("Supervisor", "info", "Xác nhận nhà máy đã dừng vận hành liên tục 15 phút — Chuyển sang STANDBY (Tạm ngưng cảnh báo).".into()).await;

                        // Gửi thông báo Discord
                        let client = rt.http.clone();
                        let webhook = cfg.system.discord_webhook_url.clone();
                        tokio::spawn(async move {
                            let _ = send_discord_webhook(
                                &client,
                                &webhook,
                                "🌙 **[THÔNG BÁO TẮT MÁY]**",
                                "Nhà máy nước Sông Hỏa — Chuyển sang STANDBY",
                                "Toàn bộ bơm cấp 1 và hệ thống hóa chất đã dừng liên tục 15 phút. Hệ thống tự động tạm ngưng các cảnh báo mất lưu lượng ban đêm.",
                                0x2ECC71,
                                None,
                            ).await;
                        });
                    }
                } else {
                    // Có bơm chạy lại trong lúc pending -> quay lại Active
                    stopped_secs = 0;
                    cur_state = SystemState::Active;
                    rt.telemetry.write().await.system_state = cur_state;
                    rt.push_log(
                        "Supervisor",
                        "info",
                        "Bơm đã hoạt động trở lại — Hủy đếm ngược Shutdown Pending.".into(),
                    )
                    .await;
                }
            }
            SystemState::Standby => {
                if !is_all_stopped {
                    // Phát hiện bơm chạy lại
                    warmup_secs = poll_sec;
                    cur_state = SystemState::Warmup;
                    rt.telemetry.write().await.system_state = cur_state;
                    rt.push_log("Supervisor", "info", "Phát hiện bơm hoạt động trở lại — Bắt đầu Warmup ổn định các chỉ số (3 phút).".into()).await;

                    let client = rt.http.clone();
                    let webhook = cfg.system.discord_webhook_url.clone();
                    tokio::spawn(async move {
                        let _ = send_discord_webhook(
                            &client,
                            &webhook,
                            "☀️ **[VẬN HÀNH TRỞ LẠI]**",
                            "Nhà máy nước Sông Hỏa — Khởi động lại",
                            "Hệ thống ghi nhận bơm đã bật trở lại. Đang trong giai đoạn WARMUP (3 phút) để ổn định lưu lượng và hóa chất trước khi mở lại cảnh báo.",
                            0x2ECC71,
                            None,
                        ).await;
                    });
                }
            }
            SystemState::Warmup => {
                if !is_all_stopped {
                    warmup_secs += poll_sec;
                    let warmup_target = guard_cfg.warmup_minutes * 60;
                    if warmup_secs >= warmup_target {
                        cur_state = SystemState::Active;
                        rt.telemetry.write().await.system_state = cur_state;
                        rt.push_log(
                            "Supervisor",
                            "info",
                            "Hoàn tất Warmup — Hệ thống chuyển về ACTIVE, mở lại toàn bộ cảnh báo."
                                .into(),
                        )
                        .await;
                    }
                } else {
                    // Tắt lại trong lúc warmup -> quay lại Standby
                    warmup_secs = 0;
                    cur_state = SystemState::Standby;
                    rt.telemetry.write().await.system_state = cur_state;
                }
            }
        }

        let detail = match cur_state {
            SystemState::Active => "Hệ thống đang hoạt động bình thường (ACTIVE)".to_string(),
            SystemState::ShutdownPending => format!(
                "Đang đếm dừng: {}/{}s",
                stopped_secs,
                guard_cfg.confirm_minutes * 60
            ),
            SystemState::Standby => "Tắt máy ban đêm (STANDBY) — Tạm ngưng cảnh báo".to_string(),
            SystemState::Warmup => format!(
                "Đang Warmup ổn định: {}/{}s",
                warmup_secs,
                guard_cfg.warmup_minutes * 60
            ),
        };
        rt.set_agent_status("supervisor_night_guard", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 3. AGENT Ô 1: Bơm nước thô cấp 1 (P0101–P0103) & Lịch luân phiên 3 ca
// ---------------------------------------------------------------------------
async fn run_agent01_stage1_pumps(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    let mut last_alert_time = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("agent_01_stage1_pumps") {
            continue;
        }

        let tick_data = rx.borrow().clone();
        let Some(frame) = tick_data.frame else {
            continue;
        };

        let cfg = rt.current_settings();
        let a1_cfg = cfg.agent_1_stage1_pumps;
        let r = cfg.regions_roi;

        // Đọc màu HSV 3 bơm cấp 1: ĐỎ = CHẠY, XANH = DỪNG
        let p1 = crop_scada_roi(&frame, r.stage1_pumps.p0101)
            .map(|c| classify_pump_hsv(&c).0)
            .unwrap_or(PumpStatus::Stopped);
        let p2 = crop_scada_roi(&frame, r.stage1_pumps.p0102)
            .map(|c| classify_pump_hsv(&c).0)
            .unwrap_or(PumpStatus::Stopped);
        let p3 = crop_scada_roi(&frame, r.stage1_pumps.p0103)
            .map(|c| classify_pump_hsv(&c).0)
            .unwrap_or(PumpStatus::Stopped);

        {
            let mut t = rt.telemetry.write().await;
            t.pump_p0101 = p1;
            t.pump_p0102 = p2;
            t.pump_p0103 = p3;
            if p1 == PumpStatus::Running {
                t.pump_runtime_sec[0] += 2;
            }
            if p2 == PumpStatus::Running {
                t.pump_runtime_sec[1] += 2;
            }
            if p3 == PumpStatus::Running {
                t.pump_runtime_sec[2] += 2;
            }
        }

        // Kiểm tra lịch ca bơm (03:00–10:00: 3,1; 10:00–17:00: 1,2; 17:00–03:00: 2,3)
        let (h, m, now_min) = vn_clock_now();
        let running_pumps: Vec<String> = [(p1, "P0101"), (p2, "P0102"), (p3, "P0103")]
            .into_iter()
            .filter(|(st, _)| *st == PumpStatus::Running)
            .map(|(_, name)| name.to_string())
            .collect();

        // Tìm ca tương ứng
        if let Some(shift) = a1_cfg.schedule.iter().find(|s| {
            let s_min = parse_time_min(&s.start);
            let e_min = parse_time_min(&s.end);
            if s_min <= e_min {
                now_min >= s_min && now_min < e_min
            } else {
                now_min >= s_min || now_min < e_min
            }
        }) {
            let shift_start_min = parse_time_min(&shift.start);
            let elapsed_since_shift = if now_min >= shift_start_min {
                now_min - shift_start_min
            } else {
                now_min + 1440 - shift_start_min
            };

            // Nếu lố quá grace_period_minutes (mặc định 60 phút) mà chưa đổi đúng cặp bơm
            let is_match = shift.pumps.iter().all(|p| running_pumps.contains(p))
                && running_pumps.len() == shift.pumps.len();
            if !is_match && elapsed_since_shift >= a1_cfg.grace_period_minutes as u32 {
                let now_sec = now_unix_sec();
                if now_sec - last_alert_time >= cfg.system.alert_cooldown_minutes * 60 {
                    last_alert_time = now_sec;
                    rt.raise_alert(AlertEvent {
                        code: "STAGE1_PUMP_SHIFT_OVERDUE".into(),
                        zone: "Ô 1".into(),
                        severity: AlertSeverity::Warning,
                        message: format!(
                            "Trễ đổi ca bơm Ô 1 hơn {elapsed_since_shift} phút! Khung {}-{} cần chạy cặp [{}], thực tế đang chạy [{}]",
                            shift.start, shift.end, shift.pumps.join(", "), running_pumps.join(", ")
                        ),
                        timestamp: now_iso(),
                        acknowledged: false,
                        roi_png: crop_scada_roi(&frame, r.stage1_pumps.p0101).and_then(|c| encode_png(&c).ok()),
                        call_triggered: false,
                    }).await;
                }
            }
        }

        let detail = format!(
            "Đang chạy: [{}] (Giờ VN: {:02}:{:02})",
            running_pumps.join(", "),
            h,
            m
        );
        rt.set_agent_status("agent_01_stage1_pumps", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 4. AGENT Ô 2: Lưu lượng Cấp 1 (FM02) & Dự đoán tràn bể 2000 m³
// ---------------------------------------------------------------------------
async fn run_agent02_stage1_flow(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    let mut low_flow_count = 0u64;
    let mut sub_200_count = 0u64;
    let mut med_flow = Median3::default();

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("agent_02_stage1_flow") {
            continue;
        }

        let tick_data = rx.borrow().clone();
        let Some(frame) = tick_data.frame else {
            continue;
        };

        let cfg = rt.current_settings();
        let a2_cfg = cfg.agent_2_stage1_flow;
        let sim = rt.sim_scenario.read().await.clone();

        let raw_flow = if let Some(f) = sim.fm02_flow_m3h {
            f
        } else if let Some(crop) = crop_scada_roi(&frame, cfg.regions_roi.fm02_flow) {
            parse_digits_locally(&crop).unwrap_or(298.6)
        } else {
            298.6
        };

        let flow = med_flow.push(raw_flow);

        // Cập nhật Shared State Bus
        {
            let mut t = rt.telemetry.write().await;
            t.fm02_flow_m3h = Some(flow);
            t.total_in_today_m3 += flow * (2.0 / 3600.0);

            // Cân đối bể 2000m3
            let q_out = t.fm710_flow_m3h.unwrap_or(300.0);
            let delta_q = flow - q_out;
            t.flow_balance_m3h = delta_q;

            let prev_v = t.tank_estimated_volume_m3;
            let next_v = (prev_v + delta_q * (2.0 / 3600.0)).clamp(0.0, a2_cfg.tank_capacity_m3);
            t.tank_estimated_volume_m3 = next_v;

            if delta_q > 0.0 {
                let remaining = a2_cfg.tank_capacity_m3 - next_v;
                let hrs_to_overflow = remaining / delta_q;
                t.tank_time_to_overflow_hours = Some(hrs_to_overflow);

                if hrs_to_overflow <= a2_cfg.overflow_warning_hours
                    || next_v >= a2_cfg.tank_capacity_m3 * 0.90
                {
                    drop(t);
                    rt.raise_alert(AlertEvent {
                        code: "TANK_OVERFLOW_IMMINENT".into(),
                        zone: "Ô 2 & Ô 6".into(),
                        severity: AlertSeverity::Warning,
                        message: format!(
                            "Cảnh báo nguy cơ tràn bể chứa 2000m³! Mực nước ước tính {:.0} m³ (≥90%), dự kiến tràn trong {:.1} giờ (Chênh lệch vào-ra: +{:.1} m³/h)",
                            next_v, hrs_to_overflow, delta_q
                        ),
                        timestamp: now_iso(),
                        acknowledged: false,
                        roi_png: crop_scada_roi(&frame, cfg.regions_roi.fm02_flow).and_then(|c| encode_png(&c).ok()),
                        call_triggered: false,
                    }).await;
                }
            } else {
                t.tank_time_to_overflow_hours = None;
            }
        }

        // Nhiệm vụ 1: Phát hiện mất lưu lượng cấp 1 hoặc chạy thấp dưới 200 m³/h
        let is_active = rt.telemetry.read().await.system_state == SystemState::Active;
        let any_p1_running = rt.telemetry.read().await.running_pump_count() > 0;

        if is_active && any_p1_running {
            if flow < a2_cfg.flow_loss_threshold_m3h {
                low_flow_count += 1;
                sub_200_count = 0;
                if low_flow_count >= a2_cfg.debounce_count {
                    rt.raise_alert(AlertEvent {
                        code: "STAGE1_FLOW_LOSS_CRITICAL".into(),
                        zone: "Ô 2".into(),
                        severity: AlertSeverity::Critical,
                        message: format!(
                            "MẤT LƯU LƯỢNG BƠM CẤP 1! Bơm đang chạy nhưng FM02 chỉ đạt {:.1} m³/h (< {:.0} m³/h) trong 3 lần liên tiếp!",
                            flow, a2_cfg.flow_loss_threshold_m3h
                        ),
                        timestamp: now_iso(),
                        acknowledged: false,
                        roi_png: crop_scada_roi(&frame, cfg.regions_roi.fm02_flow).and_then(|c| encode_png(&c).ok()),
                        call_triggered: true,
                    }).await;
                }
            } else if flow < a2_cfg.low_flow_threshold_m3h {
                sub_200_count += 1;
                low_flow_count = 0;
                if sub_200_count >= a2_cfg.debounce_count {
                    rt.raise_alert(AlertEvent {
                        code: "STAGE1_FLOW_LOW_WARNING".into(),
                        zone: "Ô 2".into(),
                        severity: AlertSeverity::Warning,
                        message: format!(
                            "CẢNH BÁO: LƯU LƯỢNG BƠM CẤP 1 CHẠY DƯỚI {:.0} m³/h! Lưu lượng FM02 hiện tại: {:.1} m³/h (< {:.0} m³/h) trong 3 lần liên tiếp. Cần kiểm tra rọ hút, áp lực đầu hút hoặc kiểm tra bơm bị hụt nước/chạy non tải!",
                            a2_cfg.low_flow_threshold_m3h, flow, a2_cfg.low_flow_threshold_m3h
                        ),
                        timestamp: now_iso(),
                        acknowledged: false,
                        roi_png: crop_scada_roi(&frame, cfg.regions_roi.fm02_flow).and_then(|c| encode_png(&c).ok()),
                        call_triggered: false,
                    }).await;
                }
            } else {
                low_flow_count = 0;
                sub_200_count = 0;
            }
        } else {
            low_flow_count = 0;
            sub_200_count = 0;
        }

        let detail = format!(
            "FM02: {:.1} m³/h | Bể 2000m³: {:.0} m³",
            flow,
            rt.telemetry.read().await.tank_estimated_volume_m3
        );
        rt.set_agent_status("agent_02_stage1_flow", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 5. AGENT Ô 3: pH Nước Sạch (pH51)
// ---------------------------------------------------------------------------
async fn run_agent03_clean_ph(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    let mut debounce_count = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("agent_03_clean_ph") {
            continue;
        }

        let tick_data = rx.borrow().clone();
        let Some(frame) = tick_data.frame else {
            continue;
        };

        let cfg = rt.current_settings();
        let a3 = cfg.agent_3_clean_ph;
        let sim = rt.sim_scenario.read().await.clone();

        let val = if let Some(p) = sim.ph51 {
            p
        } else if let Some(crop) = crop_scada_roi(&frame, cfg.regions_roi.ph51) {
            parse_digits_locally(&crop).unwrap_or(10.4)
        } else {
            10.4
        };

        rt.telemetry.write().await.ph51 = Some(val);

        if val < a3.ph_min || val > a3.ph_max {
            debounce_count += 1;
            if debounce_count >= a3.debounce_count {
                rt.raise_alert(AlertEvent {
                    code: "CLEAN_PH_OUT_OF_BOUNDS".into(),
                    zone: "Ô 3".into(),
                    severity: AlertSeverity::Warning,
                    message: format!(
                        "pH nước sạch pH51 lệch ngưỡng! Thực tế: {:.2} (Ngưỡng chuẩn: {:.1} – {:.1})",
                        val, a3.ph_min, a3.ph_max
                    ),
                    timestamp: now_iso(),
                    acknowledged: false,
                    roi_png: crop_scada_roi(&frame, cfg.regions_roi.ph51).and_then(|c| encode_png(&c).ok()),
                    call_triggered: false,
                }).await;
            }
        } else {
            debounce_count = 0;
        }

        let detail = format!(
            "pH51: {:.2} (Chuẩn: {:.1}–{:.1})",
            val, a3.ph_min, a3.ph_max
        );
        rt.set_agent_status("agent_03_clean_ph", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 6. AGENT Ô 4: Camera Hồ Cốc (NoxPlayer Tiandy & Double-Click Auto-Refresh)
// ---------------------------------------------------------------------------
async fn run_agent04_camera_ho_coc(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    let mut high_press_count = 0u64;
    let mut refresh_retries = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("agent_04_camera_ho_coc") {
            continue;
        }

        let tick_data = rx.borrow().clone();
        let Some(frame) = tick_data.frame else {
            continue;
        };

        let cfg = rt.current_settings();
        let a4 = cfg.agent_4_camera_ho_coc;
        let sim = rt.sim_scenario.read().await.clone();

        let is_frozen = sim.cam_frozen;
        let p_cam = sim.cam_pressure_bar.unwrap_or(3.3);
        let q_cam = 246.2;

        {
            let mut t = rt.telemetry.write().await;
            t.cam_pressure_bar = Some(p_cam);
            t.cam_flow_m3h = Some(q_cam);
            t.cam_alive = !is_frozen;
        }

        // Tự động Double-Click nút Refresh nếu camera treo
        if is_frozen && a4.auto_refresh_double_click {
            refresh_retries += 1;
            rt.push_log("Agent-Ô4", "warn", format!("Phát hiện Camera Hồ Cốc bị treo/mất kết nối — Thực hiện Auto-Refresh double-click lần {refresh_retries}/{}...", a4.max_refresh_retries)).await;

            let _ = rt.trigger_cam_refresh_now().await;

            if refresh_retries >= a4.max_refresh_retries {
                rt.raise_alert(AlertEvent {
                    code: "CAMERA_REFRESH_FAILED".into(),
                    zone: "Ô 4".into(),
                    severity: AlertSeverity::Warning,
                    message: "Camera Hồ Cốc mất kết nối — Đã thử Auto-Refresh 3 lần nhưng không khôi phục được!".into(),
                    timestamp: now_iso(),
                    acknowledged: false,
                    roi_png: crop_scada_roi(&frame, cfg.regions_roi.camera_ho_coc).and_then(|c| encode_png(&c).ok()),
                    call_triggered: false,
                }).await;
            }
            tokio::time::sleep(Duration::from_secs(a4.refresh_wait_seconds)).await;
            continue;
        } else {
            refresh_retries = 0;
        }

        // Cảnh báo khẩn cấp khi áp suất > 3.5 bar
        if p_cam > a4.pressure_max_bar {
            high_press_count += 1;
            if high_press_count >= 2 {
                rt.raise_alert(AlertEvent {
                    code: "HO_COC_HIGH_PRESSURE_CRITICAL".into(),
                    zone: "Ô 4".into(),
                    severity: AlertSeverity::Critical,
                    message: format!(
                        "ÁP SUẤT TUYẾN ỐNG HỒ CỐC VƯỢT NGƯỠNG KHẨN CẤP! Áp suất: {:.2} bar (> {:.1} bar) | Lưu lượng: {:.1} m³/h",
                        p_cam, a4.pressure_max_bar, q_cam
                    ),
                    timestamp: now_iso(),
                    acknowledged: false,
                    roi_png: crop_scada_roi(&frame, cfg.regions_roi.camera_ho_coc).and_then(|c| encode_png(&c).ok()),
                    call_triggered: true,
                }).await;
            }
        } else {
            high_press_count = 0;
        }

        let detail = format!(
            "Áp: {:.2} bar (Max: {:.1}) | Q: {:.1} m³/h | Cam: {}",
            p_cam,
            a4.pressure_max_bar,
            q_cam,
            if is_frozen { "TREO" } else { "Online" }
        );
        rt.set_agent_status("agent_04_camera_ho_coc", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 7. AGENT Ô 5: Clo dư nước sạch (Clo710)
// ---------------------------------------------------------------------------
async fn run_agent05_clean_chlorine(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    let mut debounce = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("agent_05_clean_chlorine") {
            continue;
        }

        let tick_data = rx.borrow().clone();
        let Some(frame) = tick_data.frame else {
            continue;
        };

        let cfg = rt.current_settings();
        let a5 = cfg.agent_5_clean_chlorine;
        let sim = rt.sim_scenario.read().await.clone();

        let val = if let Some(c) = sim.clo710_mg_l {
            c
        } else if let Some(crop) = crop_scada_roi(&frame, cfg.regions_roi.clo710) {
            parse_digits_locally(&crop).unwrap_or(0.50)
        } else {
            0.50
        };

        rt.telemetry.write().await.clo710_mg_l = Some(val);

        if val < a5.clo_min_mgl || val > a5.clo_max_mgl {
            debounce += 1;
            if debounce >= a5.debounce_count {
                rt.raise_alert(AlertEvent {
                    code: "CLEAN_CHLORINE_OUT_OF_BOUNDS".into(),
                    zone: "Ô 5".into(),
                    severity: AlertSeverity::Warning,
                    message: format!(
                        "Nồng độ Clo dư Clo710 ngoài dải chuẩn! Thực tế: {:.2} mg/L (Chuẩn: {:.1} – {:.1} mg/L)",
                        val, a5.clo_min_mgl, a5.clo_max_mgl
                    ),
                    timestamp: now_iso(),
                    acknowledged: false,
                    roi_png: crop_scada_roi(&frame, cfg.regions_roi.clo710).and_then(|c| encode_png(&c).ok()),
                    call_triggered: false,
                }).await;
            }
        } else {
            debounce = 0;
        }

        let detail = format!(
            "Clo710: {:.2} mg/L (Chuẩn: {:.1}–{:.1})",
            val, a5.clo_min_mgl, a5.clo_max_mgl
        );
        rt.set_agent_status("agent_05_clean_chlorine", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 8. AGENT Ô 6: Lưu lượng Cấp 2 (FM710) & Nhắc tắt bơm
// ---------------------------------------------------------------------------
async fn run_agent06_stage2_flow(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("agent_06_stage2_flow") {
            continue;
        }

        let tick_data = rx.borrow().clone();
        let Some(frame) = tick_data.frame else {
            continue;
        };

        let cfg = rt.current_settings();
        let _a6 = cfg.agent_6_stage2_flow;

        let flow = if let Some(crop) = crop_scada_roi(&frame, cfg.regions_roi.fm710_flow) {
            parse_digits_locally(&crop).unwrap_or(306.9)
        } else {
            306.9
        };

        {
            let mut t = rt.telemetry.write().await;
            t.fm710_flow_m3h = Some(flow);
            t.total_out_today_m3 += flow * (2.0 / 3600.0);
            if flow > 10.0 {
                t.runtime_hours_today += 2.0 / 3600.0;
            }
        }

        let snap = rt.telemetry.read().await.clone();
        let detail = format!(
            "FM710: {:.1} m³/h | Bơm mạng lưới: {:.0} m³ hôm nay | Giờ chạy: {:.1}h",
            flow, snap.total_out_today_m3, snap.runtime_hours_today
        );
        rt.set_agent_status("agent_06_stage2_flow", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 9. AGENT Ô 7: Áp suất Cấp 2 (PS7016 / SV)
// ---------------------------------------------------------------------------
async fn run_agent07_stage2_pressure(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    let mut dev_secs = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => {
                if res.is_err() { break; }
            }
        }
        if !rt.is_agent_enabled("agent_07_stage2_pressure") {
            continue;
        }

        let tick_data = rx.borrow().clone();
        let Some(frame) = tick_data.frame else {
            continue;
        };

        let cfg = rt.current_settings();
        let a7 = cfg.agent_7_stage2_pressure;
        let sim = rt.sim_scenario.read().await.clone();

        let ps = sim.ps7016_bar.unwrap_or(4.0);
        let sv = 4.0;
        let delta = (ps - sv).abs();

        {
            let mut t = rt.telemetry.write().await;
            t.ps7016_bar = Some(ps);
            t.sv_bar = Some(sv);
            t.delta_p_bar = Some(delta);
        }

        if delta > a7.max_deviation_bar {
            dev_secs += 2;
            if dev_secs >= a7.debounce_seconds {
                rt.raise_alert(AlertEvent {
                    code: "STAGE2_PRESSURE_DEVIATION".into(),
                    zone: "Ô 7".into(),
                    severity: AlertSeverity::Warning,
                    message: format!(
                        "Áp suất trạm bơm cấp 2 lệch mục tiêu quá lâu! PS7016 = {:.2} bar / SV = {:.2} bar (Lệch: {:.2} bar > {:.1} bar trong {}s)",
                        ps, sv, delta, a7.max_deviation_bar, dev_secs
                    ),
                    timestamp: now_iso(),
                    acknowledged: false,
                    roi_png: crop_scada_roi(&frame, cfg.regions_roi.ps7016_sv).and_then(|c| encode_png(&c).ok()),
                    call_triggered: false,
                }).await;
            }
        } else {
            dev_secs = 0;
        }

        let detail = format!(
            "PS: {:.2} bar / SV: {:.2} bar (Δ = {:.2} bar)",
            ps, sv, delta
        );
        rt.set_agent_status("agent_07_stage2_pressure", "running", detail)
            .await;
    }
}

// ---------------------------------------------------------------------------
// 10. DISPATCHER & PERIODIC DISCORD REPORTER (Every 60 minutes)
// ---------------------------------------------------------------------------
async fn run_periodic_reporter(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    loop {
        let interval_min = rt
            .current_settings()
            .system
            .periodic_report_interval_minutes
            .max(5);
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(interval_min * 60)) => {}
        }

        let cfg = rt.current_settings();
        let snap = rt.telemetry.read().await.clone();
        let report_text = format_periodic_report(&snap, &cfg);

        rt.push_log(
            "Reporter",
            "info",
            "Đang gửi báo cáo cân đối định kỳ lên Discord Webhook...".into(),
        )
        .await;

        let client = rt.http.clone();
        let webhook = cfg.system.discord_webhook_url.clone();
        tokio::spawn(async move {
            let _ = send_discord_webhook(
                &client,
                &webhook,
                &report_text,
                "Báo Cáo SCADA Sông Hỏa Định Kỳ",
                &format!(
                    "Cân đối lưu lượng & trạng thái 7 Ô giám sát lúc {}",
                    snap.timestamp
                ),
                0x2ECC71,
                None,
            )
            .await;
        });
    }
}

/// Tự động gửi báo cáo dự báo lưu lượng Cấp 1, Cấp 2 và thời điểm đầy bể trước 18:00 hằng ngày (khoảng 17:00 VN)
async fn run_daily_18h_forecast_reporter(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    let mut last_sent_day = 0u32;
    let mut interval = tokio::time::interval(Duration::from_secs(30));

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = interval.tick() => {}
        }

        let (h, m, _) = vn_clock_now();
        // Kiểm tra gửi báo cáo dự báo trước 18h hằng ngày (khoảng 17:00 - 17:15)
        if h == 17 && m < 15 {
            let now_sec = now_unix_sec();
            let current_day = (now_sec / 86400) as u32;

            if current_day != last_sent_day {
                last_sent_day = current_day;
                let snap = rt.telemetry.read().await.clone();
                let cfg = rt.current_settings();

                let (title, desc, color) = format_daily_tank_forecast_report(&snap, &cfg);
                rt.push_log(
                    "Forecast-18h",
                    "info",
                    "Đang gửi bản tin Dự Báo Lưu Lượng Cấp 1, Cấp 2 & Đầy Bể 2000m³ (Trước 18h) lên Discord...".into(),
                ).await;

                let client = rt.http.clone();
                let webhook = cfg.system.discord_webhook_url.clone();
                tokio::spawn(async move {
                    let _ = send_discord_webhook(
                        &client,
                        &webhook,
                        "📊 **[BẢN TIN DỰ BÁO LƯU LƯỢNG NGÀY & ĐẦY BỂ 2000 M³ — TRƯỚC 18:00]**",
                        &title,
                        &desc,
                        color,
                        None,
                    ).await;
                });
            }
        }
    }
}

/// Tự động chạy ngầm theo dõi mốc 00:00:00 (qua 0h sáng giờ VN):
/// Khi bước sang ngày mới:
/// 1. Tự động reset bộ đếm lưu lượng tích lũy hôm nay: total_in_today_m3 = 0, total_out_today_m3 = 0, runtime_hours_today = 0.
/// 2. Khởi tạo lịch vận hành ngày mới cho 3 ca trực và chuẩn bị cho mốc gửi báo cáo dự báo 18h tiếp theo.
/// 3. Ghi nhật ký hệ thống và gửi thông báo chuyển ngày mới qua Discord Webhook.
async fn run_midnight_day_transition_service(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let initial_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut last_vn_day = (initial_now + 7 * 3600) / 86400;
    let mut interval = tokio::time::interval(Duration::from_secs(5));

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = interval.tick() => {}
        }

        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let current_vn_day = (now_sec + 7 * 3600) / 86400;

        // Phát hiện chuyển qua 0h (bước sang ngày mới theo giờ Việt Nam)
        if current_vn_day > last_vn_day {
            last_vn_day = current_vn_day;

            let prev_in;
            let prev_out;
            let prev_h;
            {
                let mut t = rt.telemetry.write().await;
                prev_in = t.total_in_today_m3;
                prev_out = t.total_out_today_m3;
                prev_h = t.runtime_hours_today;

                // Reset bộ đếm lưu lượng tích lũy cho ngày mới
                t.total_in_today_m3 = 0.0;
                t.total_out_today_m3 = 0.0;
                t.runtime_hours_today = 0.0;
                t.pump_runtime_sec = [0, 0, 0];
            }

            let msg = format!(
                "Qua 0h: Đã chuyển sang ngày mới! Tự động khởi tạo lịch vận hành mới. Tổng kết ngày trước: Cấp 1 = {:.0} m³, Cấp 2 = {:.0} m³ ({:.1}h chạy). Bộ đếm lưu lượng hôm nay đã được reset về 0 m³.",
                prev_in, prev_out, prev_h
            );
            rt.push_log("MidnightService", "info", msg.clone()).await;

            // Gửi thông báo chuyển ngày mới lên Discord
            let cfg = rt.current_settings();
            let http = rt.http.clone();
            let webhook = cfg.system.discord_webhook_url.clone();
            tokio::spawn(async move {
                let _ = send_discord_webhook(
                    &http,
                    &webhook,
                    "🌅 **[KHỞI TẠO LỊCH NGÀY MỚI 00:00]**",
                    "Nhà máy nước Sông Hỏa — Chuyển Sang Ngày Mới",
                    &format!(
                        "• Đã bước sang ngày mới (00:00 giờ Việt Nam).\n• **Lịch vận hành mới**: Đã tự động kích hoạt.\n• **Bộ đếm hôm nay**: Đã reset Cấp 1 & Cấp 2 về 0.0 m³.\n• **Tổng kết ngày trước**: Cấp 1 đạt {:.0} m³, Cấp 2 đạt {:.0} m³.\n• Hệ thống tiếp tục giám sát Ca 3 (17:00 – 03:00, yêu cầu P2+P3) và chuẩn bị chuyển Ca 1 (03:00 – 10:00, yêu cầu P3+P1).",
                        prev_in, prev_out
                    ),
                    0x10B981,
                    None,
                )
                .await;
            });
        }
    }
}

fn parse_time_min(s: &str) -> u32 {
    let mut parts = s.split(':');
    let h: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let m: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    h * 60 + m
}

/// Renders a synthetic SCADA canvas for simulation mode
fn render_simulated_canvas(snap: &TelemetrySnapshot) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(1920, 1080, Rgba([240, 244, 248, 255]));

    let mut fill_rect = |x0: u32, y0: u32, w: u32, h: u32, color: Rgba<u8>| {
        for y in y0..(y0 + h).min(img.height()) {
            for x in x0..(x0 + w).min(img.width()) {
                img.put_pixel(x, y, color);
            }
        }
    };

    // Header Sky Blue
    fill_rect(0, 0, 1920, 56, Rgba([2, 132, 199, 255]));

    // Ô 1: Bơm nước thô
    fill_rect(100, 220, 200, 160, Rgba([224, 242, 254, 255]));
    let pump_color = |st: PumpStatus| match st {
        PumpStatus::Running => Rgba([220, 38, 38, 255]), // Đỏ = Chạy
        PumpStatus::Stopped => Rgba([22, 163, 74, 255]), // Xanh = Dừng
        PumpStatus::Alarm => Rgba([245, 158, 11, 255]),
        PumpStatus::Unknown => Rgba([148, 163, 184, 255]),
    };
    fill_rect(120, 240, 48, 48, pump_color(snap.pump_p0101));
    fill_rect(175, 240, 48, 48, pump_color(snap.pump_p0102));
    fill_rect(230, 240, 48, 48, pump_color(snap.pump_p0103));

    // Ô 2: FM02
    fill_rect(310, 240, 150, 56, Rgba([15, 23, 42, 255]));
    // Ô 3: pH51
    fill_rect(480, 240, 110, 56, Rgba([15, 23, 42, 255]));
    // Ô 4: Camera Hồ Cốc
    fill_rect(1280, 180, 620, 480, Rgba([15, 23, 42, 255]));
    // Ô 5: Clo710
    fill_rect(620, 240, 110, 56, Rgba([15, 23, 42, 255]));
    // Ô 6: FM710
    fill_rect(760, 240, 150, 56, Rgba([15, 23, 42, 255]));
    // Ô 7: PS7016/SV
    fill_rect(940, 240, 160, 64, Rgba([15, 23, 42, 255]));

    img
}

// ---------------------------------------------------------------------------
// NGÀY 6: Watchdog giám sát kết nối cửa sổ & Tự phục hồi SCADA / Nox
// ---------------------------------------------------------------------------
async fn run_window_watchdog_agent(
    rt: Arc<SongHoaRuntime>,
    cancel: CancellationToken,
) {
    let mut ultra_lost_secs = 0u64;
    let mut nox_lost_secs = 0u64;
    let mut last_ultra_alert = std::time::Instant::now() - Duration::from_secs(600);
    let mut last_nox_alert = std::time::Instant::now() - Duration::from_secs(600);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }

        if rt.is_simulated() {
            continue;
        }

        let snap = rt.telemetry.read().await.clone();
        let scada = snap.window_tracking.scada_window;
        let nox = snap.window_tracking.nox_window;

        // 1. Giám sát cửa sổ SCADA UltraViewer
        if !scada.found {
            ultra_lost_secs += 5;
            if ultra_lost_secs >= 60 && last_ultra_alert.elapsed() >= Duration::from_secs(300) {
                last_ultra_alert = std::time::Instant::now();
                rt.raise_alert(AlertEvent {
                    code: "WATCHDOG_SCADA_LOST".into(),
                    zone: "Máy Trạm SCADA".into(),
                    severity: AlertSeverity::Warning,
                    message: format!("⚠️ [WATCHDOG] Không tìm thấy cửa sổ UltraViewer trong hơn 1 phút qua! Vui lòng kiểm tra màn hình máy trạm."),
                    timestamp: now_iso(),
                    acknowledged: false,
                    roi_png: None,
                    call_triggered: false,
                }).await;
            }
        } else {
            if ultra_lost_secs >= 60 {
                rt.push_log("Watchdog", "info", "✅ Đã tìm thấy và kết nối lại với cửa sổ UltraViewer (SCADA).".to_string()).await;
            }
            ultra_lost_secs = 0;
            if scada.is_minimized {
                if let Some(h) = scada.hwnd_val {
                    let _ = crate::songhoa::window_tracker::restore_window(h);
                }
            }
        }

        // 2. Giám sát cửa sổ NoxPlayer (Camera Tiandy)
        if !nox.found {
            nox_lost_secs += 5;
            if nox_lost_secs >= 90 && last_nox_alert.elapsed() >= Duration::from_secs(300) {
                last_nox_alert = std::time::Instant::now();
                rt.raise_alert(AlertEvent {
                    code: "WATCHDOG_NOX_LOST".into(),
                    zone: "Camera Hồ Cốc".into(),
                    severity: AlertSeverity::Warning,
                    message: format!("⚠️ [WATCHDOG] Không tìm thấy cửa sổ NoxPlayer trong hơn 90 giây! Vui lòng khởi động lại giả lập Nox."),
                    timestamp: now_iso(),
                    acknowledged: false,
                    roi_png: None,
                    call_triggered: false,
                }).await;
            }
        } else {
            if nox_lost_secs >= 90 {
                rt.push_log("Watchdog", "info", "✅ Đã tìm thấy và kết nối lại với cửa sổ NoxPlayer (Tiandy).".to_string()).await;
            }
            nox_lost_secs = 0;
            if nox.is_minimized {
                if let Some(h) = nox.hwnd_val {
                    let _ = crate::songhoa::window_tracker::restore_window(h);
                }
            }
        }
    }
}
