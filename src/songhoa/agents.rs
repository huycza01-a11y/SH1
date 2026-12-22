use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use image::RgbaImage;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::desktop::{
    CaptureRequest, DesktopBackend, InputKind, MouseButton, NormPoint, Primitive,
};
use crate::songhoa::discord::{
    DiscordTarget, format_alert_message, format_periodic_report, send_discord_message,
    trigger_voice_alert,
};
use crate::songhoa::events::{
    AgentStatusCard, AlertEvent, AlertSeverity, BusEvent, ControlCommand, ControlProposal,
    EventLogLine, ProposalStatus, PumpStatus, TelemetrySnapshot, now_iso, now_unix_sec,
};
use crate::songhoa::settings::{
    AuditRecord, OperatingMode, RoiPoint, SettingsStore, SongHoaSettings, ValidationReport,
};
use crate::songhoa::vision::{
    Median3, classify_pump_hsv, crop_roi, encode_png, ocr_roi_with_vision,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SimScenario {
    pub pump_p0101: Option<PumpStatus>,
    pub pump_p0102: Option<PumpStatus>,
    pub pump_p0103: Option<PumpStatus>,
    pub fm21_flow_m3h: Option<f64>,
    pub fm21_stagnant: bool,
    pub ph51: Option<f64>,
    pub pt_pressure_bar: Option<f64>,
    pub pt_cam_frozen: bool,
    pub clo710_mg_l: Option<f64>,
    pub ps7016_bar: Option<f64>,
    pub sv_bar: Option<f64>,
}

pub struct SongHoaRuntime {
    pub store: Mutex<SettingsStore>,
    pub settings_tx: watch::Sender<SongHoaSettings>,
    pub settings_rx: watch::Receiver<SongHoaSettings>,
    pub bus_tx: broadcast::Sender<BusEvent>,
    pub desktop: Option<Arc<dyn DesktopBackend>>,
    pub simulate: bool,
    pub http: Client,

    pub telemetry: RwLock<TelemetrySnapshot>,
    pub latest_frame: RwLock<Option<Arc<RgbaImage>>>,
    pub alerts: RwLock<Vec<AlertEvent>>,
    pub proposals: RwLock<Vec<ControlProposal>>,
    pub agents: RwLock<Vec<AgentStatusCard>>,
    pub logs: RwLock<VecDeque<EventLogLine>>,
    pub sim_scenario: RwLock<SimScenario>,

    // Safety interlock state
    pub input_mutex: Mutex<()>,
    pub human_override_until: RwLock<u64>,
    pub last_control_sec: RwLock<u64>,
    pub scada_logged_in_until: RwLock<u64>,
    pub expected_pumps: RwLock<[PumpStatus; 3]>,
}

impl SongHoaRuntime {
    pub fn new(
        store: SettingsStore,
        initial: SongHoaSettings,
        desktop: Option<Arc<dyn DesktopBackend>>,
        simulate: bool,
    ) -> Arc<Self> {
        let (settings_tx, settings_rx) = watch::channel(initial);
        let (bus_tx, _) = broadcast::channel(256);
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("http client");

        let now = now_iso();
        let agents = vec![
            AgentStatusCard {
                id: "agent_1_vision".into(),
                name: "1. Vision & OCR Monitor".into(),
                role: "Đọc 8 vùng ROI (HSV bơm + OCR thông số + Liveness camera)".into(),
                state: "running".into(),
                last_activity: now.clone(),
                detail: if simulate {
                    "Chế độ mô phỏng SCADA (có thể chuyển Live khi chạy trên Windows)".into()
                } else {
                    "Đang chụp màn hình SCADA & NoxPlayer thời gian thực".into()
                },
            },
            AgentStatusCard {
                id: "agent_2_watchdog".into(),
                name: "2. Rule Engine & Safety Watchdog".into(),
                role: "Đánh giá ngưỡng Cài đặt, chống nhiễu debounce & liên động áp suất".into(),
                state: "running".into(),
                last_activity: now.clone(),
                detail: "Hot-Reload đang bật — sẵn sàng kiểm tra 6 vùng giám sát".into(),
            },
            AgentStatusCard {
                id: "agent_3_discord".into(),
                name: "3. Discord Bot & Voice Alert".into(),
                role: "Báo cáo định kỳ, cảnh báo ảnh ROI & gọi thoại Voice Channel".into(),
                state: "running".into(),
                last_activity: now.clone(),
                detail: "Chờ sự kiện cảnh báo hoặc lịch báo cáo định kỳ".into(),
            },
            AgentStatusCard {
                id: "agent_4_auth".into(),
                name: "4. SCADA Auth Agent (Vùng 7)".into(),
                role: "Tự động mở Login Vùng 7, copy User -> Password (không log mật khẩu)".into(),
                state: "idle".into(),
                last_activity: now.clone(),
                detail: "Sẵn sàng xác thực phiên SCADA khi cần".into(),
            },
            AgentStatusCard {
                id: "agent_5_control".into(),
                name: "5. Dedicated Control Agent (Vùng 8)".into(),
                role: "Tắt/mở bơm cấp 1 (1-2-3) & chỉnh áp suất SV bơm cấp 2 có khóa an toàn".into(),
                state: "idle".into(),
                last_activity: now,
                detail: "Input Mutex + Hard Limits + Human Override đang bảo vệ".into(),
            },
        ];

        Arc::new(Self {
            store: Mutex::new(store),
            settings_tx,
            settings_rx,
            bus_tx,
            desktop,
            simulate,
            http,
            telemetry: RwLock::new(TelemetrySnapshot::default()),
            latest_frame: RwLock::new(None),
            alerts: RwLock::new(Vec::new()),
            proposals: RwLock::new(Vec::new()),
            agents: RwLock::new(agents),
            logs: RwLock::new(VecDeque::with_capacity(200)),
            sim_scenario: RwLock::new(SimScenario::default()),
            input_mutex: Mutex::new(()),
            human_override_until: RwLock::new(0),
            last_control_sec: RwLock::new(0),
            scada_logged_in_until: RwLock::new(0),
            expected_pumps: RwLock::new([
                PumpStatus::Running,
                PumpStatus::Stopped,
                PumpStatus::Stopped,
            ]),
        })
    }

    pub fn current_settings(&self) -> SongHoaSettings {
        self.settings_rx.borrow().clone()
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
        let old = self.current_settings();
        {
            let store = self.store.lock().await;
            if let Err(e) = store.save(&new_settings) {
                return Err(ValidationReport {
                    ok: false,
                    errors: vec![format!("Không lưu được file cài đặt: {e}")],
                    warnings: report.warnings,
                });
            }
            let _ = store.append_audit(&AuditRecord {
                timestamp: now_iso(),
                category: "settings_update".into(),
                actor: actor.to_string(),
                summary: format!(
                    "Cập nhật cài đặt (mode={:?}, PT_trigger={} bar, SV=[{}, {}])",
                    new_settings.system.mode,
                    new_settings.alerts.zone4_phuoc_thuan.trigger_adjust_pressure_bar,
                    new_settings.control_safety.sv_hard_min_bar,
                    new_settings.control_safety.sv_hard_max_bar
                ),
                details: serde_json::json!({
                    "old_mode": old.system.mode,
                    "new_mode": new_settings.system.mode,
                    "old_pt_trigger": old.alerts.zone4_phuoc_thuan.trigger_adjust_pressure_bar,
                    "new_pt_trigger": new_settings.alerts.zone4_phuoc_thuan.trigger_adjust_pressure_bar,
                }),
            });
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
            while logs.len() > 200 {
                logs.pop_back();
            }
        }
        let _ = self.bus_tx.send(BusEvent::Log(line));
    }

    pub async fn set_agent_status(&self, id: &str, state: &str, detail: impl Into<String>) {
        let mut agents = self.agents.write().await;
        if let Some(card) = agents.iter_mut().find(|a| a.id == id) {
            card.state = state.to_string();
            card.last_activity = now_iso();
            card.detail = detail.into();
        }
    }

    pub async fn activate_kill_switch(&self, actor: &str) {
        let mut cfg = self.current_settings();
        cfg.system.mode = OperatingMode::Monitor;
        let _ = self.update_settings(cfg, actor).await;

        {
            let mut props = self.proposals.write().await;
            for p in props.iter_mut() {
                if p.status == ProposalStatus::Pending {
                    p.status = ProposalStatus::Cancelled;
                    p.result_message = Some("Bị hủy bởi Kill Switch khẩn cấp.".into());
                }
            }
        }
        if let Some(desktop) = &self.desktop {
            let _ = desktop.release_all_inputs().await;
        }
        self.set_agent_status(
            "agent_5_control",
            "paused",
            "KILL SWITCH ĐANG BẬT — đã chuyển sang chế độ Chỉ giám sát (monitor)",
        )
        .await;
        self.push_log(
            "KillSwitch",
            "error",
            format!("KÍCH HOẠT DỪNG KHẨN CẤP bởi {actor} — ngắt quyền điều khiển Vùng 8."),
        )
        .await;
        let _ = self.bus_tx.send(BusEvent::KillSwitchActivated {
            actor: actor.to_string(),
        });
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
            format!("{actor} đã xác nhận (/ack) {count} cảnh báo — dừng lặp còi thoại."),
        )
        .await;
        let _ = self.bus_tx.send(BusEvent::AlertsAcknowledged {
            actor: actor.to_string(),
        });
    }

    pub async fn raise_alert(&self, alert: AlertEvent) {
        {
            let mut alerts = self.alerts.write().await;
            // Avoid spamming identical unacknowledged code within active list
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
                AlertSeverity::Warn => "warn",
                AlertSeverity::Info => "info",
            },
            format!("[{}] {}", alert.zone, alert.message),
        )
        .await;
        let _ = self.bus_tx.send(BusEvent::AlertRaised(alert));
    }

    /// Creates a control proposal; in `Auto` mode executes immediately via Agent 5,
    /// in `Hitl` mode queues for operator approval, in `Monitor` mode rejects safely.
    pub async fn submit_control_request(
        self: &Arc<Self>,
        source: &str,
        reason: String,
        command: ControlCommand,
    ) -> ControlProposal {
        let cfg = self.current_settings();
        let mut proposal = ControlProposal {
            id: Uuid::new_v4().to_string(),
            created_at: now_iso(),
            source: source.to_string(),
            reason,
            command,
            status: ProposalStatus::Pending,
            result_message: None,
        };

        // Enforce SV Hard Limits right at proposal creation
        if let ControlCommand::SetSv { ref mut target_bar } = proposal.command {
            let clamped = target_bar
                .clamp(cfg.control_safety.sv_hard_min_bar, cfg.control_safety.sv_hard_max_bar);
            let rounded = (clamped * 100.0).round() / 100.0;
            *target_bar = rounded;
        }

        match cfg.system.mode {
            OperatingMode::Monitor => {
                proposal.status = ProposalStatus::Rejected;
                proposal.result_message = Some(
                    "Đang ở chế độ Chỉ giám sát (monitor) — chặn mọi thao tác ghi xuống Vùng 8."
                        .into(),
                );
                self.record_proposal(proposal.clone()).await;
                proposal
            }
            OperatingMode::Hitl => {
                self.record_proposal(proposal.clone()).await;
                self.push_log(
                    "Watchdog",
                    "warn",
                    format!(
                        "Tạo yêu cầu HITL chờ duyệt: {} ({})",
                        proposal.reason, proposal.id
                    ),
                )
                .await;
                let _ = self.bus_tx.send(BusEvent::ControlProposed(proposal.clone()));
                proposal
            }
            OperatingMode::Auto => {
                proposal.status = ProposalStatus::Approved;
                self.record_proposal(proposal.clone()).await;
                let rt = Arc::clone(self);
                let id = proposal.id.clone();
                tokio::spawn(async move {
                    let _ = rt.execute_proposal_by_id(&id, "Auto-Guarded").await;
                });
                proposal
            }
        }
    }

    async fn record_proposal(&self, proposal: ControlProposal) {
        let mut list = self.proposals.write().await;
        list.insert(0, proposal);
        list.truncate(50);
    }

    pub async fn approve_proposal(
        self: &Arc<Self>,
        proposal_id: &str,
        actor: &str,
    ) -> Result<ControlProposal, String> {
        self.execute_proposal_by_id(proposal_id, actor).await
    }

    pub async fn reject_proposal(
        &self,
        proposal_id: &str,
        actor: &str,
    ) -> Result<ControlProposal, String> {
        let mut list = self.proposals.write().await;
        let prop = list
            .iter_mut()
            .find(|p| p.id == proposal_id)
            .ok_or_else(|| "Không tìm thấy yêu cầu điều khiển.".to_string())?;
        prop.status = ProposalStatus::Rejected;
        prop.result_message = Some(format!("Đã từ chối bởi {actor}."));
        let out = prop.clone();
        drop(list);
        self.push_log(
            "Operator",
            "info",
            format!("{actor} từ chối lệnh điều khiển: {}", out.reason),
        )
        .await;
        Ok(out)
    }

    /// Agent 4 (Zone 7 Auth) + Agent 5 (Zone 8 Dedicated Control) atomic execution.
    pub async fn execute_proposal_by_id(
        self: &Arc<Self>,
        proposal_id: &str,
        actor: &str,
    ) -> Result<ControlProposal, String> {
        let _guard = self.input_mutex.lock().await;
        let cfg = self.current_settings();

        if cfg.system.mode == OperatingMode::Monitor {
            return Err("Hệ thống đang ở chế độ Chỉ giám sát (monitor).".into());
        }

        let now = now_unix_sec();
        let override_until = *self.human_override_until.read().await;
        if now < override_until {
            let remain = override_until - now;
            return Err(format!(
                "Đang tạm dừng nhường chuột cho vận hành viên (còn {remain}s)."
            ));
        }

        let mut proposal = {
            let list = self.proposals.read().await;
            list.iter()
                .find(|p| p.id == proposal_id)
                .cloned()
                .ok_or_else(|| "Không tìm thấy yêu cầu điều khiển.".to_string())?
        };

        // Step 1: Agent 4 — Zone 7 Auto Login if enabled & session expired
        if cfg.control_safety.auto_login_zone7 && now >= *self.scada_logged_in_until.read().await {
            if let Err(e) = self.run_zone7_auth_agent(&cfg).await {
                proposal.status = ProposalStatus::Failed;
                proposal.result_message = Some(format!("Lỗi đăng nhập Vùng 7: {e}"));
                self.update_proposal_state(proposal.clone()).await;
                return Err(e);
            }
            *self.scada_logged_in_until.write().await = now + 900;
        }

        // Step 2: Agent 5 — Zone 8 Dedicated Control execution
        self.set_agent_status(
            "agent_5_control",
            "running",
            format!("Đang thực thi lệnh: {}", proposal.reason),
        )
        .await;

        let exec_res = match &proposal.command {
            ControlCommand::LoginScada => self.run_zone7_auth_agent(&cfg).await,
            ControlCommand::SetPump {
                pump_index,
                turn_on,
            } => {
                self.run_zone8_pump_control(&cfg, *pump_index, *turn_on)
                    .await
            }
            ControlCommand::SetSv { target_bar } => {
                self.run_zone8_sv_control(&cfg, *target_bar).await
            }
        };

        match exec_res {
            Ok(msg) => {
                *self.last_control_sec.write().await = now_unix_sec();
                proposal.status = ProposalStatus::Executed;
                proposal.result_message = Some(msg.clone());
                self.set_agent_status("agent_5_control", "idle", msg.clone())
                    .await;
                self.push_log("ControlAgent", "info", format!("[{actor}] {msg}"))
                    .await;
                {
                    let store = self.store.lock().await;
                    let _ = store.append_audit(&AuditRecord {
                        timestamp: now_iso(),
                        category: "control_executed".into(),
                        actor: actor.to_string(),
                        summary: msg,
                        details: serde_json::to_value(&proposal).unwrap_or_default(),
                    });
                }
                self.update_proposal_state(proposal.clone()).await;
                let _ = self.bus_tx.send(BusEvent::ControlExecuted(proposal.clone()));
                Ok(proposal)
            }
            Err(err) => {
                proposal.status = ProposalStatus::Failed;
                proposal.result_message = Some(err.clone());
                self.set_agent_status("agent_5_control", "error", err.clone())
                    .await;
                self.push_log("ControlAgent", "error", format!("Thất bại: {err}"))
                    .await;
                self.update_proposal_state(proposal.clone()).await;
                Err(err)
            }
        }
    }

    async fn update_proposal_state(&self, updated: ControlProposal) {
        let mut list = self.proposals.write().await;
        if let Some(item) = list.iter_mut().find(|p| p.id == updated.id) {
            *item = updated;
        }
    }

    /// Agent 4: Zone 7 Auto Login SOP (copy User field -> paste to Password field, never log password).
    async fn run_zone7_auth_agent(&self, cfg: &SongHoaSettings) -> Result<String, String> {
        self.set_agent_status(
            "agent_4_auth",
            "running",
            "Đang mở hộp thoại Login Vùng 7 và sao chép User -> Password...",
        )
        .await;

        if self.simulate || self.desktop.is_none() {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let msg = "[Mô phỏng] Đã xác thực phiên SCADA tại Vùng 7 (User -> Password).".to_string();
            self.set_agent_status("agent_4_auth", "idle", msg.clone())
                .await;
            return Ok(msg);
        }

        let desktop = self.desktop.as_ref().unwrap();
        focus_matching_window(desktop, &cfg.system.scada_window_title).await;
        let cancel = CancellationToken::new();

        // 1. Click Zone 7 login icon
        click_point(desktop, cfg.regions_roi.zone7_login_icon, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(450)).await;

        // 2. Click User field -> Ctrl+A -> Ctrl+C
        click_point(desktop, cfg.regions_roi.zone7_user_box, &cancel).await?;
        send_key_chord(desktop, &["Ctrl", "a"], &cancel).await?;
        send_key_chord(desktop, &["Ctrl", "c"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(120)).await;

        // 3. Click Password field -> Ctrl+V -> Enter (never log clipboard!)
        click_point(desktop, cfg.regions_roi.zone7_pass_box, &cancel).await?;
        send_key_chord(desktop, &["Ctrl", "v"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(120)).await;
        click_point(desktop, cfg.regions_roi.zone7_ok_btn, &cancel).await?;
        send_key_chord(desktop, &["Return"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(350)).await;

        let msg = "Đã hoàn tất đăng nhập phiên SCADA tại Vùng 7.".to_string();
        self.set_agent_status("agent_4_auth", "idle", msg.clone())
            .await;
        Ok(msg)
    }

    /// Agent 5 Branch 8A: Start/Stop Raw Water Pump 1/2/3 at Zone 8.
    async fn run_zone8_pump_control(
        &self,
        cfg: &SongHoaSettings,
        pump_index: u8,
        turn_on: bool,
    ) -> Result<String, String> {
        if !(1..=3).contains(&pump_index) {
            return Err("Số thứ tự bơm cấp 1 chỉ hợp lệ từ 1 đến 3.".into());
        }
        let target_status = if turn_on {
            PumpStatus::Running
        } else {
            PumpStatus::Stopped
        };
        {
            let mut exp = self.expected_pumps.write().await;
            exp[(pump_index - 1) as usize] = target_status;
        }

        if self.simulate || self.desktop.is_none() {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let mut sim = self.sim_scenario.write().await;
            match pump_index {
                1 => sim.pump_p0101 = Some(target_status),
                2 => sim.pump_p0102 = Some(target_status),
                _ => sim.pump_p0103 = Some(target_status),
            }
            return Ok(format!(
                "[Mô phỏng] Vùng 8A: Đã {} Bơm cấp 1 số {} (P010{}) và xác nhận Vùng 1.",
                if turn_on { "BẬT" } else { "TẮT" },
                pump_index,
                pump_index
            ));
        }

        let desktop = self.desktop.as_ref().unwrap();
        focus_matching_window(desktop, &cfg.system.scada_window_title).await;
        let cancel = CancellationToken::new();

        click_point(desktop, cfg.regions_roi.zone8_control_icon, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(400)).await;

        let pump_btn = match pump_index {
            1 => cfg.regions_roi.zone8_pump1_btn,
            2 => cfg.regions_roi.zone8_pump2_btn,
            _ => cfg.regions_roi.zone8_pump3_btn,
        };
        click_point(desktop, pump_btn, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;

        Ok(format!(
            "Vùng 8A: Đã gửi lệnh {} Bơm P010{} trên SCADA.",
            if turn_on { "BẬT" } else { "TẮT" },
            pump_index
        ))
    }

    /// Agent 5 Branch 8B: Set Pump Stage 2 Pressure SV at Zone 8 (hard-limit clamped).
    async fn run_zone8_sv_control(
        &self,
        cfg: &SongHoaSettings,
        target_bar: f64,
    ) -> Result<String, String> {
        if target_bar < cfg.control_safety.sv_hard_min_bar
            || target_bar > cfg.control_safety.sv_hard_max_bar
        {
            return Err(format!(
                "Giá trị SV {target_bar:.2} bar vượt ngoài giới hạn cứng [{:.2}, {:.2}] bar.",
                cfg.control_safety.sv_hard_min_bar, cfg.control_safety.sv_hard_max_bar
            ));
        }

        if self.simulate || self.desktop.is_none() {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let mut sim = self.sim_scenario.write().await;
            sim.sv_bar = Some(target_bar);
            sim.ps7016_bar = Some(target_bar);
            if let Some(pt) = sim.pt_pressure_bar {
                sim.pt_pressure_bar = Some((pt - cfg.control_safety.step_adjust_bar).max(2.6));
            }
            return Ok(format!(
                "[Mô phỏng] Vùng 8B: Đã ghi SV = {target_bar:.2} bar và xác nhận lại Vùng 6."
            ));
        }

        let desktop = self.desktop.as_ref().unwrap();
        focus_matching_window(desktop, &cfg.system.scada_window_title).await;
        let cancel = CancellationToken::new();

        click_point(desktop, cfg.regions_roi.zone8_control_icon, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(400)).await;

        click_point(desktop, cfg.regions_roi.zone8_sv_input, &cancel).await?;
        send_key_chord(desktop, &["Ctrl", "a"], &cancel).await?;
        let obs = desktop
            .observe_passive(CaptureRequest::default())
            .await
            .map_err(|e| e.to_string())?;
        desktop
            .apply(
                obs.observation_id,
                Primitive::Text(format!("{target_bar:.2}")),
                cancel.clone(),
            )
            .await
            .map_err(|e| e.to_string())?;
        click_point(desktop, cfg.regions_roi.zone8_sv_confirm_btn, &cancel).await?;
        send_key_chord(desktop, &["Return"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(400)).await;

        Ok(format!(
            "Vùng 8B: Đã ghi áp suất đặt SV = {target_bar:.2} bar trên SCADA."
        ))
    }

    /// Spawns all background agent tasks (Monitor, Watchdog, Discord/Voice, Human Override watcher).
    pub fn spawn_agents(self: &Arc<Self>, cancel: CancellationToken) {
        // Human Mouse Override watcher (if live desktop is attached)
        if let Some(desktop) = self.desktop.clone() {
            let rt = Arc::clone(self);
            let c = cancel.clone();
            tokio::spawn(async move {
                let mut stream = desktop.events();
                loop {
                    tokio::select! {
                        _ = c.cancelled() => break,
                        ev = stream.next() => {
                            let Some(Ok(input_ev)) = ev else { break };
                            if input_ev.source.may_interrupt(false) {
                                if matches!(input_ev.kind, InputKind::Motion { .. } | InputKind::Button { .. }) {
                                    let pause_sec = rt.current_settings().control_safety.human_mouse_override_pause_sec;
                                    *rt.human_override_until.write().await = now_unix_sec() + pause_sec;
                                }
                            }
                        }
                    }
                }
            });
        }

        // Agent 1: Vision & OCR Monitor
        {
            let rt = Arc::clone(self);
            let c = cancel.clone();
            tokio::spawn(async move {
                run_agent1_vision_monitor(rt, c).await;
            });
        }

        // Agent 2: Rule Engine & Safety Watchdog
        {
            let rt = Arc::clone(self);
            let c = cancel.clone();
            tokio::spawn(async move {
                run_agent2_watchdog(rt, c).await;
            });
        }

        // Agent 3: Discord Bot & Voice Alert Agent
        {
            let rt = Arc::clone(self);
            let c = cancel.clone();
            tokio::spawn(async move {
                run_agent3_discord_voice(rt, c).await;
            });
        }
    }
}

async fn run_agent1_vision_monitor(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    let mut med_fm21 = Median3::default();
    let mut med_ph51 = Median3::default();
    let mut med_clo = Median3::default();
    let mut med_pt_press = Median3::default();
    let mut last_cam_ts = String::new();
    let mut last_cam_change_sec = now_unix_sec();
    let mut tick_count: u64 = 0;

    loop {
        let cfg = rt.current_settings();
        let interval = cfg.system.poll_interval_sec.max(1);
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
        }
        tick_count += 1;
        let now = now_unix_sec();

        let mut snap = rt.telemetry.read().await.clone();
        snap.timestamp = now_iso();
        snap.unix_sec = now;
        snap.simulated = rt.simulate || rt.desktop.is_none();

        if snap.simulated {
            let sim = rt.sim_scenario.read().await.clone();
            snap.pump_p0101 = sim.pump_p0101.unwrap_or(PumpStatus::Running);
            snap.pump_p0102 = sim.pump_p0102.unwrap_or(PumpStatus::Stopped);
            snap.pump_p0103 = sim.pump_p0103.unwrap_or(PumpStatus::Stopped);

            let jitter = ((tick_count % 5) as f64 - 2.0) * 0.2;
            let raw_flow = sim.fm21_flow_m3h.unwrap_or(291.7 + jitter);
            snap.fm21_flow_m3h = Some(med_fm21.push(raw_flow));
            if !sim.fm21_stagnant {
                snap.fm21_total_m3 = Some(
                    snap.fm21_total_m3.unwrap_or(1_677_722.0)
                        + (raw_flow / 3600.0) * interval as f64,
                );
            }

            snap.ph51 = Some(med_ph51.push(sim.ph51.unwrap_or(7.4 + jitter * 0.05)));
            snap.clo710_mg_l = Some(med_clo.push(sim.clo710_mg_l.unwrap_or(0.60 + jitter * 0.01)));
            snap.pt_flow_m3h = Some(237.3 + jitter);
            snap.pt_total_m3 = Some(
                snap.pt_total_m3.unwrap_or(8_744_473.1) + (237.3 / 3600.0) * interval as f64,
            );
            let pt_p = sim.pt_pressure_bar.unwrap_or(3.15 + jitter * 0.03);
            snap.pt_pressure_bar = Some(med_pt_press.push(pt_p));
            snap.pt_cam_alive = !sim.pt_cam_frozen;
            if snap.pt_cam_alive {
                snap.pt_cam_timestamp = Some(now_iso());
            }
            snap.sv_bar = Some(sim.sv_bar.unwrap_or(snap.sv_bar.unwrap_or(4.0)));
            snap.ps7016_bar = Some(sim.ps7016_bar.unwrap_or(snap.sv_bar.unwrap_or(4.0)));
        } else if let Some(desktop) = &rt.desktop {
            match desktop.observe_passive(CaptureRequest::default()).await {
                Ok(obs) => {
                    let frame = obs.frame.clone();
                    *rt.latest_frame.write().await = Some(frame.clone());

                    // Zone 1 HSV classification (<1ms)
                    if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone1_pumps.p0101) {
                        snap.pump_p0101 = classify_pump_hsv(&c).0;
                    }
                    if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone1_pumps.p0102) {
                        snap.pump_p0102 = classify_pump_hsv(&c).0;
                    }
                    if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone1_pumps.p0103) {
                        snap.pump_p0103 = classify_pump_hsv(&c).0;
                    }

                    // Zone 2..6 Vision OCR (if model configured)
                    if !cfg.system.vision_model.trim().is_empty() {
                        if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone2_flow_raw_fm21)
                            && let Ok(v) = ocr_roi_with_vision(
                                &rt.http,
                                &cfg.system,
                                &c,
                                "Read the two green numbers on black background (top: flow m3/h, bottom: total m3). Return JSON: {\"flow\": number|null, \"total\": number|null}",
                            )
                            .await
                        {
                            if let Some(f) = v.get("flow").and_then(|x| x.as_f64()) {
                                snap.fm21_flow_m3h = Some(med_fm21.push(f));
                            }
                            if let Some(t) = v.get("total").and_then(|x| x.as_f64()) {
                                snap.fm21_total_m3 = Some(t);
                            }
                        }
                        if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone3_ph51)
                            && let Ok(v) = ocr_roi_with_vision(
                                &rt.http,
                                &cfg.system,
                                &c,
                                "Read pH51 numeric value. Return JSON: {\"ph51\": number|null}",
                            )
                            .await
                            && let Some(ph) = v.get("ph51").and_then(|x| x.as_f64())
                        {
                            snap.ph51 = Some(med_ph51.push(ph));
                        }
                        if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone4_phuoc_thuan_cam)
                            && let Ok(v) = ocr_roi_with_vision(
                                &rt.http,
                                &cfg.system,
                                &c,
                                "Read the Tiandy camera top-left timestamp, green LCD flow m3/h, totalizer m3, and pressure bar (if shown). Return JSON: {\"timestamp\": string|null, \"flow\": number|null, \"total\": number|null, \"pressure\": number|null}",
                            )
                            .await
                        {
                            if let Some(ts) = v.get("timestamp").and_then(|x| x.as_str()) {
                                if ts != last_cam_ts {
                                    last_cam_ts = ts.to_string();
                                    last_cam_change_sec = now;
                                }
                                snap.pt_cam_timestamp = Some(ts.to_string());
                            }
                            snap.pt_cam_alive = now.saturating_sub(last_cam_change_sec)
                                < cfg.alerts.zone4_phuoc_thuan.cam_freeze_timeout_sec;
                            if let Some(f) = v.get("flow").and_then(|x| x.as_f64()) {
                                snap.pt_flow_m3h = Some(f);
                            }
                            if let Some(t) = v.get("total").and_then(|x| x.as_f64()) {
                                snap.pt_total_m3 = Some(t);
                            }
                            if let Some(p) = v.get("pressure").and_then(|x| x.as_f64()) {
                                snap.pt_pressure_bar = Some(med_pt_press.push(p));
                            }
                        }
                        if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone5_clo710)
                            && let Ok(v) = ocr_roi_with_vision(
                                &rt.http,
                                &cfg.system,
                                &c,
                                "Read Clo710 residual chlorine value in mg/L. Return JSON: {\"clo710\": number|null}",
                            )
                            .await
                            && let Some(clo) = v.get("clo710").and_then(|x| x.as_f64())
                        {
                            snap.clo710_mg_l = Some(med_clo.push(clo));
                        }
                        if let Some(c) = crop_roi(&frame, cfg.regions_roi.zone6_pressure_ps7016_sv)
                            && let Ok(v) = ocr_roi_with_vision(
                                &rt.http,
                                &cfg.system,
                                &c,
                                "Read PS7016 actual pressure and SV setpoint in bar. Return JSON: {\"ps7016\": number|null, \"sv\": number|null}",
                            )
                            .await
                        {
                            if let Some(pv) = v.get("ps7016").and_then(|x| x.as_f64()) {
                                snap.ps7016_bar = Some(pv);
                            }
                            if let Some(sv) = v.get("sv").and_then(|x| x.as_f64()) {
                                snap.sv_bar = Some(sv);
                            }
                        }
                    }
                }
                Err(e) => {
                    rt.set_agent_status("agent_1_vision", "error", format!("Lỗi chụp màn hình: {e}"))
                        .await;
                    continue;
                }
            }
        }

        // Accumulate pump runtimes
        if snap.pump_p0101 == PumpStatus::Running {
            snap.pump_runtime_sec[0] += interval;
        }
        if snap.pump_p0102 == PumpStatus::Running {
            snap.pump_runtime_sec[1] += interval;
        }
        if snap.pump_p0103 == PumpStatus::Running {
            snap.pump_runtime_sec[2] += interval;
        }

        *rt.telemetry.write().await = snap.clone();
        rt.set_agent_status(
            "agent_1_vision",
            "running",
            format!(
                "Chu kỳ #{tick_count} | Bơm chạy={} | FM21={:.1} | pH={:.2} | Clo={:.2} | PT={:.2} bar",
                snap.running_pump_count(),
                snap.fm21_flow_m3h.unwrap_or(0.0),
                snap.ph51.unwrap_or(0.0),
                snap.clo710_mg_l.unwrap_or(0.0),
                snap.pt_pressure_bar.unwrap_or(0.0),
            ),
        )
        .await;
        let _ = rt.bus_tx.send(BusEvent::TelemetryUpdated(snap));
    }
}

async fn run_agent2_watchdog(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    let mut rx = rt.bus_tx.subscribe();
    let mut timers: HashMap<String, u64> = HashMap::new();
    let mut last_total_val: Option<(f64, u64)> = None;
    let mut ph_history: VecDeque<(u64, f64)> = VecDeque::new();
    let mut clo_history: VecDeque<(u64, f64)> = VecDeque::new();

    loop {
        let ev = tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.recv() => match res {
                Ok(e) => e,
                Err(_) => continue,
            }
        };
        let BusEvent::TelemetryUpdated(snap) = ev else {
            continue;
        };

        let cfg = rt.current_settings();
        let now = snap.unix_sec;

        // Zone 1: Unexpected pump stop
        if cfg.alerts.zone1_pumps.alert_on_unexpected_stop {
            let expected = *rt.expected_pumps.read().await;
            let current = [snap.pump_p0101, snap.pump_p0102, snap.pump_p0103];
            for idx in 0..3 {
                if expected[idx] == PumpStatus::Running && current[idx] != PumpStatus::Running {
                    rt.raise_alert(AlertEvent {
                        id: Uuid::new_v4().to_string(),
                        timestamp: now_iso(),
                        zone: "Vùng 1 (Bơm cấp 1)".into(),
                        code: format!("z1_unexpected_stop_p{}", idx + 1),
                        severity: AlertSeverity::Critical,
                        message: format!(
                            "Bơm P010{} dừng đột ngột ({:?}) không có lệnh từ Vùng 8!",
                            idx + 1,
                            current[idx]
                        ),
                        notify_discord: true,
                        voice_call: cfg.alerts.zone1_pumps.voice_call_on_unexpected_stop,
                        acknowledged: false,
                    })
                    .await;
                }
            }
        }

        // Zone 2: FM21 Flow vs running pump count + stagnant totalizer
        let n_run = snap.running_pump_count();
        let z2 = &cfg.alerts.zone2_flow_fm21;
        if n_run > 0 {
            let min_req = match n_run {
                1 => z2.min_flow_1_pump,
                2 => z2.min_flow_2_pumps,
                _ => z2.min_flow_3_pumps,
            };
            if let Some(q) = snap.fm21_flow_m3h {
                if sustained(&mut timers, "z2_low_flow", q < min_req, now, z2.debounce_sec) {
                    rt.raise_alert(AlertEvent {
                        id: Uuid::new_v4().to_string(),
                        timestamp: now_iso(),
                        zone: "Vùng 2 (FM21)".into(),
                        code: "z2_low_flow".into(),
                        severity: AlertSeverity::Critical,
                        message: format!(
                            "Sự cố tụt/mất lưu lượng nước thô: đang chạy {n_run} bơm nhưng FM21={q:.1} m³/h < ngưỡng {min_req:.1} m³/h!"
                        ),
                        notify_discord: z2.notify_discord,
                        voice_call: z2.voice_call_discord,
                        acknowledged: false,
                    })
                    .await;
                }
            }
            if let Some(tot) = snap.fm21_total_m3 {
                match last_total_val {
                    Some((prev, since)) if (tot - prev).abs() < 0.01 => {
                        if now.saturating_sub(since) >= z2.stagnant_totalizer_min * 60 {
                            rt.raise_alert(AlertEvent {
                                id: Uuid::new_v4().to_string(),
                                timestamp: now_iso(),
                                zone: "Vùng 2 (FM21)".into(),
                                code: "z2_stagnant_total".into(),
                                severity: AlertSeverity::Warn,
                                message: format!(
                                    "Đồng hồ tổng FM21 đứng yên ({tot:.1} m³) quá {} phút dù đang chạy {n_run} bơm.",
                                    z2.stagnant_totalizer_min
                                ),
                                notify_discord: z2.notify_discord,
                                voice_call: z2.voice_call_discord,
                                acknowledged: false,
                            })
                            .await;
                        }
                    }
                    _ => last_total_val = Some((tot, now)),
                }
            }
        }

        // Zone 3: pH51 thresholds, delta step, and lab calibration drift
        let z3 = &cfg.alerts.zone3_ph51;
        if let Some(ph) = snap.ph51 {
            ph_history.push_back((now, ph));
            let win_sec = z3.delta_window_min * 60;
            while ph_history.front().is_some_and(|(t, _)| now.saturating_sub(*t) > win_sec) {
                ph_history.pop_front();
            }
            let is_crit = ph < z3.critical_min || ph > z3.critical_max;
            let is_warn = !is_crit && (ph < z3.warn_min || ph > z3.warn_max);

            if sustained(&mut timers, "z3_ph_crit", is_crit, now, z3.debounce_sec) {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 3 (pH51)".into(),
                    code: "z3_ph_critical".into(),
                    severity: AlertSeverity::Critical,
                    message: format!(
                        "pH51={ph:.2} vượt ngưỡng CRITICAL [{:.2}–{:.2}]! Kiểm tra ngay BỂ PAC / BỂ XÚT hoặc đầu dò pH51.",
                        z3.critical_min, z3.critical_max
                    ),
                    notify_discord: z3.notify_discord,
                    voice_call: z3.voice_call_discord,
                    acknowledged: false,
                })
                .await;
            } else if sustained(&mut timers, "z3_ph_warn", is_warn, now, z3.debounce_sec) {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 3 (pH51)".into(),
                    code: "z3_ph_warn".into(),
                    severity: AlertSeverity::Warn,
                    message: format!(
                        "pH51={ph:.2} ngoài dải WARN [{:.2}–{:.2}].",
                        z3.warn_min, z3.warn_max
                    ),
                    notify_discord: z3.notify_discord,
                    voice_call: false,
                    acknowledged: false,
                })
                .await;
            }

            if let Some((_, old_ph)) = ph_history.front()
                && (ph - old_ph).abs() >= z3.max_delta_step
            {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 3 (pH51)".into(),
                    code: "z3_ph_delta".into(),
                    severity: AlertSeverity::Warn,
                    message: format!(
                        "pH51 biến thiên đột biến {:.2} -> {:.2} (Δ={:+.2}) trong {} phút.",
                        old_ph,
                        ph,
                        ph - old_ph,
                        z3.delta_window_min
                    ),
                    notify_discord: z3.notify_discord,
                    voice_call: false,
                    acknowledged: false,
                })
                .await;
            }

            if let Some(lab_ph) = z3.last_lab_ph
                && (ph - lab_ph).abs() > z3.max_lab_drift
            {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 3 (pH51)".into(),
                    code: "z3_ph_lab_drift".into(),
                    severity: AlertSeverity::Warn,
                    message: format!(
                        "Đầu dò pH51 ({ph:.2}) lệch quá {:.2} so với mẫu đo tay ({lab_ph:.2}) — cần hiệu chuẩn.",
                        z3.max_lab_drift
                    ),
                    notify_discord: z3.notify_discord,
                    voice_call: false,
                    acknowledged: false,
                })
                .await;
            }
        }

        // Zone 4: Phuoc Thuan Camera Liveness + Pressure Interlock (default 3.5 bar -> Zone 8)
        let z4 = &cfg.alerts.zone4_phuoc_thuan;
        if !snap.pt_cam_alive {
            rt.raise_alert(AlertEvent {
                id: Uuid::new_v4().to_string(),
                timestamp: now_iso(),
                zone: "Vùng 4 (Camera Phước Thuận)".into(),
                code: "z4_cam_frozen".into(),
                severity: AlertSeverity::Critical,
                message: "Mất tín hiệu / đứng hình camera Tiandy Trạm Phước Thuận — ĐÃ KHÓA TẠM THỜI tự động hạ áp Vùng 8!".into(),
                notify_discord: z4.notify_discord,
                voice_call: z4.voice_call_discord,
                acknowledged: false,
            })
            .await;
        } else if let Some(pt_bar) = snap.pt_pressure_bar {
            if pt_bar >= z4.warn_pressure_bar && pt_bar < z4.trigger_adjust_pressure_bar {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 4 (Trạm Phước Thuận)".into(),
                    code: "z4_pt_warn".into(),
                    severity: AlertSeverity::Warn,
                    message: format!(
                        "Áp suất Trạm Phước Thuận đang cao ({pt_bar:.2} bar >= cảnh báo sớm {:.2} bar).",
                        z4.warn_pressure_bar
                    ),
                    notify_discord: z4.notify_discord,
                    voice_call: false,
                    acknowledged: false,
                })
                .await;
            }

            if sustained(
                &mut timers,
                "z4_over_pressure",
                pt_bar >= z4.trigger_adjust_pressure_bar,
                now,
                z4.confirm_duration_sec,
            ) {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 4 (Trạm Phước Thuận)".into(),
                    code: "z4_over_pressure".into(),
                    severity: AlertSeverity::Critical,
                    message: format!(
                        "Áp suất Trạm Phước Thuận = {pt_bar:.2} bar vượt ngưỡng {:.2} bar liên tục {}s!",
                        z4.trigger_adjust_pressure_bar, z4.confirm_duration_sec
                    ),
                    notify_discord: z4.notify_discord,
                    voice_call: z4.voice_call_discord,
                    acknowledged: false,
                })
                .await;

                if z4.auto_adjust_via_zone8 {
                    let last_ctrl = *rt.last_control_sec.read().await;
                    if now.saturating_sub(last_ctrl) >= cfg.control_safety.cooldown_sec {
                        let cur_sv = snap.sv_bar.unwrap_or(4.0);
                        let target_sv = (cur_sv - cfg.control_safety.step_adjust_bar)
                            .max(cfg.control_safety.sv_hard_min_bar);
                        if (cur_sv - target_sv).abs() >= 0.01 {
                            rt.submit_control_request(
                                "Watchdog (Liên động Vùng 4 -> Vùng 8)",
                                format!(
                                    "Áp Phước Thuận {pt_bar:.2} bar > {:.2} bar → Hạ SV từ {cur_sv:.2} xuống {target_sv:.2} bar (bước -{:.2})",
                                    z4.trigger_adjust_pressure_bar,
                                    cfg.control_safety.step_adjust_bar
                                ),
                                ControlCommand::SetSv {
                                    target_bar: target_sv,
                                },
                            )
                            .await;
                            // Reset sustain timer to avoid duplicate proposals before cooldown updates
                            timers.remove("z4_over_pressure");
                        }
                    }
                }
            }
        }

        // Zone 5: Clo710
        let z5 = &cfg.alerts.zone5_clo710;
        if let Some(clo) = snap.clo710_mg_l {
            clo_history.push_back((now, clo));
            while clo_history.front().is_some_and(|(t, _)| now.saturating_sub(*t) > 300) {
                clo_history.pop_front();
            }
            let is_crit = clo < z5.critical_min_mg_l || clo > z5.critical_max_mg_l;
            let is_warn = !is_crit && (clo < z5.warn_min_mg_l || clo > z5.warn_max_mg_l);

            if sustained(&mut timers, "z5_clo_crit", is_crit, now, z5.debounce_sec) {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 5 (Clo710)".into(),
                    code: "z5_clo_critical".into(),
                    severity: AlertSeverity::Critical,
                    message: format!(
                        "Clo dư Clo710={clo:.2} mg/L vượt ngưỡng CRITICAL [{:.2}–{:.2}] mg/L! Kiểm tra ngay BỒN CLORATOR.",
                        z5.critical_min_mg_l, z5.critical_max_mg_l
                    ),
                    notify_discord: z5.notify_discord,
                    voice_call: z5.voice_call_discord,
                    acknowledged: false,
                })
                .await;
            } else if sustained(&mut timers, "z5_clo_warn", is_warn, now, z5.debounce_sec) {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 5 (Clo710)".into(),
                    code: "z5_clo_warn".into(),
                    severity: AlertSeverity::Warn,
                    message: format!(
                        "Clo dư Clo710={clo:.2} mg/L ngoài dải WARN [{:.2}–{:.2}] mg/L.",
                        z5.warn_min_mg_l, z5.warn_max_mg_l
                    ),
                    notify_discord: z5.notify_discord,
                    voice_call: false,
                    acknowledged: false,
                })
                .await;
            }

            if let Some((_, old_clo)) = clo_history.front()
                && (old_clo - clo) >= z5.rapid_drop_mg_l_per_5min
            {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 5 (Clo710)".into(),
                    code: "z5_clo_rapid_drop".into(),
                    severity: AlertSeverity::Warn,
                    message: format!(
                        "Clo710 giảm nhanh {:.2} -> {:.2} mg/L trong 5 phút — kiểm tra bình Clo/bơm định lượng!",
                        old_clo, clo
                    ),
                    notify_discord: z5.notify_discord,
                    voice_call: z5.voice_call_discord,
                    acknowledged: false,
                })
                .await;
            }
        }

        // Zone 6: |PS7016 - SV| tracking error
        let z6 = &cfg.alerts.zone6_station_pressure;
        if let (Some(pv), Some(sv)) = (snap.ps7016_bar, snap.sv_bar) {
            let diff = (pv - sv).abs();
            if sustained(
                &mut timers,
                "z6_pv_sv_diff",
                diff > z6.max_pv_sv_diff_bar,
                now,
                z6.diff_duration_min * 60,
            ) {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 6 (Trạm bơm)".into(),
                    code: "z6_pv_sv_diff".into(),
                    severity: AlertSeverity::Warn,
                    message: format!(
                        "Áp suất thực tế PS7016={pv:.2} bar lệch SV={sv:.2} bar (|Δ|={diff:.2} > {:.2} bar) quá {} phút.",
                        z6.max_pv_sv_diff_bar, z6.diff_duration_min
                    ),
                    notify_discord: z6.notify_discord,
                    voice_call: z6.voice_call_discord,
                    acknowledged: false,
                })
                .await;
            }
        }

        rt.set_agent_status(
            "agent_2_watchdog",
            "running",
            format!("Chế độ {:?} | Đã kiểm tra 6 vùng lúc {}", cfg.system.mode, snap.timestamp),
        )
        .await;
    }
}

async fn run_agent3_discord_voice(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    let mut rx = rt.bus_tx.subscribe();
    let mut last_report_sec = now_unix_sec();
    let mut last_voice_sec = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            ev = rx.recv() => {
                if let Ok(event) = ev {
                    let cfg = rt.current_settings();
                    match event {
                        BusEvent::AlertRaised(alert) => {
                            if alert.notify_discord {
                                let msg = format_alert_message(&alert, &cfg.discord.oncall_role_id);
                                let png = capture_alert_png(&rt).await;
                                match send_discord_message(
                                    &rt.http,
                                    &cfg.discord,
                                    DiscordTarget::Alert,
                                    &msg,
                                    png.map(|b| ("scada_alert.png", b)),
                                ).await {
                                    Ok(_) => {
                                        rt.set_agent_status("agent_3_discord", "running", format!("Đã gửi cảnh báo {} lên Discord.", alert.zone)).await;
                                    }
                                    Err(e) => {
                                        rt.push_log("DiscordAgent", "warn", format!("Không gửi được Discord: {e}")).await;
                                    }
                                }
                            }
                            if alert.voice_call {
                                let spoken = format!("Cảnh báo trạm cấp nước Sông Hỏa tại {}. {}", alert.zone, alert.message);
                                let _ = trigger_voice_alert(&rt.http, &cfg.discord, &spoken).await;
                                last_voice_sec = now_unix_sec();
                            }
                        }
                        BusEvent::ControlProposed(prop) => {
                            let msg = format!(
                                "🛡️ **YÊU CẦU DUYỆT LỆNH (HITL)** (`{}`)\n• Nguồn: {}\n• Lý do: {}\n_Mở Dashboard để bấm [Đồng ý] hoặc [Hủy]._ ",
                                prop.id, prop.source, prop.reason
                            );
                            let _ = send_discord_message(&rt.http, &cfg.discord, DiscordTarget::Control, &msg, None).await;
                        }
                        BusEvent::ControlExecuted(prop) => {
                            let msg = format!(
                                "✅ **NHẬT KÝ ĐIỀU KHIỂN VÙNG 8**\n• Lý do: {}\n• Kết quả: {}",
                                prop.reason,
                                prop.result_message.as_deref().unwrap_or("Hoàn tất")
                            );
                            let _ = send_discord_message(&rt.http, &cfg.discord, DiscordTarget::Control, &msg, None).await;
                        }
                        _ => {}
                    }
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(5)) => {
                let cfg = rt.current_settings();
                let now = now_unix_sec();

                // Periodic report timer
                let interval_sec = cfg.discord.report_interval_min.max(1) * 60;
                if now.saturating_sub(last_report_sec) >= interval_sec {
                    last_report_sec = now;
                    let snap = rt.telemetry.read().await.clone();
                    let body = format_periodic_report(&snap);
                    let png = capture_alert_png(&rt).await;
                    let _ = send_discord_message(
                        &rt.http,
                        &cfg.discord,
                        DiscordTarget::Report,
                        &body,
                        png.map(|b| ("phuoc_thuan_report.png", b)),
                    ).await;
                }

                // Voice repeat for unacknowledged critical voice alerts
                let repeat_sec = cfg.discord.voice_repeat_interval_sec.max(15);
                if now.saturating_sub(last_voice_sec) >= repeat_sec {
                    let pending_voice = {
                        let alerts = rt.alerts.read().await;
                        alerts.iter().find(|a| !a.acknowledged && a.voice_call).cloned()
                    };
                    if let Some(alert) = pending_voice {
                        let spoken = format!("Nhắc lại cảnh báo Sông Hỏa chưa xác nhận tại {}. {}", alert.zone, alert.message);
                        let _ = trigger_voice_alert(&rt.http, &cfg.discord, &spoken).await;
                        last_voice_sec = now;
                    }
                }
            }
        }
    }
}

async fn capture_alert_png(rt: &SongHoaRuntime) -> Option<Vec<u8>> {
    let frame = rt.latest_frame.read().await.clone()?;
    encode_png(&frame).ok()
}

fn sustained(
    timers: &mut HashMap<String, u64>,
    key: &str,
    active: bool,
    now: u64,
    duration_sec: u64,
) -> bool {
    if !active {
        timers.remove(key);
        return false;
    }
    let since = *timers.entry(key.to_string()).or_insert(now);
    now.saturating_sub(since) >= duration_sec
}

async fn focus_matching_window(desktop: &Arc<dyn DesktopBackend>, title_needle: &str) {
    if title_needle.trim().is_empty() {
        return;
    }
    if let Ok(Some(windows)) = desktop.list_windows().await {
        let needle = title_needle.to_lowercase();
        if let Some(win) = windows
            .iter()
            .find(|w| w.title.to_lowercase().contains(&needle))
        {
            let _ = desktop.focus_window_by_id(&win.id).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

async fn click_point(
    desktop: &Arc<dyn DesktopBackend>,
    pt: RoiPoint,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let obs = desktop
        .observe_passive(CaptureRequest::default())
        .await
        .map_err(|e| format!("Capture failed: {e}"))?;
    let w = obs.frame.width().max(1) as f64;
    let h = obs.frame.height().max(1) as f64;
    let norm = NormPoint {
        x: (f64::from(pt[0]) / w).clamp(0.0, 1.0),
        y: (f64::from(pt[1]) / h).clamp(0.0, 1.0),
    };
    desktop
        .apply(
            obs.observation_id,
            Primitive::Click {
                point: norm,
                button: MouseButton::Left,
                count: 1,
            },
            cancel.clone(),
        )
        .await
        .map_err(|e| format!("Click failed at ({}, {}): {e}", pt[0], pt[1]))?;
    Ok(())
}

async fn send_key_chord(
    desktop: &Arc<dyn DesktopBackend>,
    keys: &[&str],
    cancel: &CancellationToken,
) -> Result<(), String> {
    let obs = desktop
        .observe_passive(CaptureRequest::default())
        .await
        .map_err(|e| format!("Capture failed: {e}"))?;
    desktop
        .apply(
            obs.observation_id,
            Primitive::Key {
                chord: keys.iter().map(|s| (*s).to_string()).collect(),
            },
            cancel.clone(),
        )
        .await
        .map_err(|e| format!("Key chord {:?} failed: {e}", keys))?;
    Ok(())
}
