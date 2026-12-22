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

#[derive(Clone, Default)]
struct FrameTick {
    tick: u64,
    frame: Option<Arc<RgbaImage>>,
}

pub struct SongHoaRuntime {
    pub store: Mutex<SettingsStore>,
    pub settings_tx: watch::Sender<SongHoaSettings>,
    pub settings_rx: watch::Receiver<SongHoaSettings>,
    pub bus_tx: broadcast::Sender<BusEvent>,
    pub desktop: Option<Arc<dyn DesktopBackend>>,
    pub simulate: std::sync::atomic::AtomicBool,
    pub http: Client,

    pub telemetry: RwLock<TelemetrySnapshot>,
    pub latest_frame: RwLock<Option<Arc<RgbaImage>>>,
    pub alerts: RwLock<Vec<AlertEvent>>,
    pub proposals: RwLock<Vec<ControlProposal>>,
    pub agents: RwLock<Vec<AgentStatusCard>>,
    pub logs: RwLock<VecDeque<EventLogLine>>,
    pub sim_scenario: RwLock<SimScenario>,

    // Safety interlock state shared across GUI Control Agents (8, 9, 10)
    pub input_mutex: Mutex<()>,
    pub human_override_until: RwLock<u64>,
    pub last_control_sec: RwLock<u64>,
    pub scada_logged_in_until: RwLock<u64>,
    pub expected_pumps: RwLock<[PumpStatus; 3]>,
    pub sessions: Mutex<crate::songhoa::auth::SessionManager>,
    pub overridden_timer_slots: RwLock<HashMap<usize, f64>>,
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
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("http client");

        let is_on = |id: &str| *enabled_map.get(id).unwrap_or(&true);
        let now = now_iso();
        let make = |id: &str, group: &str, name: &str, role: &str, state: &str, detail: &str| {
            let enabled = is_on(id);
            AgentStatusCard {
                id: id.into(),
                group: group.into(),
                name: name.into(),
                role: role.into(),
                enabled,
                state: if enabled { state.into() } else { "disabled".into() },
                last_activity: now.clone(),
                detail: if enabled {
                    detail.into()
                } else {
                    "Đã tắt bởi người vận hành".into()
                },
            }
        };

        let agents = vec![
            // Nhóm 1: 6 Agent đọc độc lập (Vùng 1 -> 6)
            make(
                "agent_01_pump1_monitor",
                "Nhóm 1 • Giám sát 6 vùng (Chỉ đọc)",
                "1. Pump1 Monitor (Vùng 1)",
                "Chỉ đọc màu HSV 3 bơm P0101–P0103 & giờ chạy",
                "running",
                "Sẵn sàng phân loại màu HSV 3 bơm cấp 1",
            ),
            make(
                "agent_02_flow_fm21",
                "Nhóm 1 • Giám sát 6 vùng (Chỉ đọc)",
                "2. Flow FM21 Monitor (Vùng 2)",
                "Chỉ đọc OCR lưu lượng m³/h & tổng m³ FM21 (Median-3)",
                "running",
                "Sẵn sàng đọc đồng hồ lưu lượng nước thô",
            ),
            make(
                "agent_03_ph51",
                "Nhóm 1 • Giám sát 6 vùng (Chỉ đọc)",
                "3. pH51 Monitor (Vùng 3)",
                "Chỉ đọc OCR pH51 nước sạch sau xử lý (Median-3)",
                "running",
                "Sẵn sàng theo dõi chỉ số pH51",
            ),
            make(
                "agent_04_pt_camera",
                "Nhóm 1 • Giám sát 6 vùng (Chỉ đọc)",
                "4. Phước Thuận Camera (Vùng 4)",
                "Chỉ đọc NoxPlayer/Tiandy: Liveness timestamp, lưu lượng & áp suất",
                "running",
                "Sẵn sàng kiểm tra luồng sống & đồng hồ Phước Thuận",
            ),
            make(
                "agent_05_clo710",
                "Nhóm 1 • Giám sát 6 vùng (Chỉ đọc)",
                "5. Clo710 Monitor (Vùng 5)",
                "Chỉ đọc OCR Clo dư nước sạch bơm đi (Median-3)",
                "running",
                "Sẵn sàng giám sát nồng độ Clo710",
            ),
            make(
                "agent_06_station_pressure",
                "Nhóm 1 • Giám sát 6 vùng (Chỉ đọc)",
                "6. Station Pressure (Vùng 6)",
                "Chỉ đọc OCR áp suất thực tế PS7016 & SV tại trạm bơm",
                "running",
                "Sẵn sàng theo dõi độ bám áp PS7016 / SV",
            ),
            // Nhóm 2: Quyết định & An toàn (1 Agent)
            make(
                "agent_07_watchdog",
                "Nhóm 2 • Quyết định & An toàn",
                "7. Safety Watchdog & Interlock",
                "Gom dữ liệu 6 vùng, debounce, liên động áp >3.5 bar, HITL & Kill Switch",
                "running",
                "Hot-Reload đang bật — bảo vệ liên động 6 vùng",
            ),
            // Nhóm 3: Thao tác GUI SCADA (3 Agent dùng chung Input Mutex)
            make(
                "agent_08_auth_zone7",
                "Nhóm 3 • Thao tác GUI SCADA (Input Mutex)",
                "8. SCADA Auth Agent (Vùng 7)",
                "Chỉ mở Login Vùng 7, copy User -> Password (không log mật khẩu)",
                "idle",
                "Chờ yêu cầu xác thực phiên SCADA",
            ),
            make(
                "agent_09_pump1_control",
                "Nhóm 3 • Thao tác GUI SCADA (Input Mutex)",
                "9. Agent Ô 11 — Bật/Tắt Bơm Cấp 1",
                "Luân phiên 2 bơm (3,1 -> 1,2 -> 2,3), check FM21 > 250 m³/h + delay 20s + retry",
                "idle",
                "Sẵn sàng chuyển ca bơm cấp 1 tại Ô 11 (Vùng 8)",
            ),
            make(
                "agent_10_sv_control",
                "Nhóm 3 • Thao tác GUI SCADA (Input Mutex)",
                "10. Agent Ô 10 — Chỉnh Áp Timer",
                "Áp Phước Thuận > 3.5 bar -> ghi 3.0 bar vào đúng khung giờ Timer & tự khôi phục",
                "idle",
                "Sẵn sàng chỉnh áp suất 9 khung giờ tại Ô 10 (Vùng 8)",
            ),
            // Nhóm 4: Giao tiếp Discord (2 Agent)
            make(
                "agent_11_discord_text",
                "Nhóm 4 • Giao tiếp Discord",
                "11. Discord Report & Alert",
                "Chỉ gửi báo cáo định kỳ, cảnh báo kèm ảnh PNG & nhật ký lệnh",
                "running",
                "Chờ sự kiện cảnh báo hoặc lịch báo cáo",
            ),
            make(
                "agent_12_discord_voice",
                "Nhóm 4 • Giao tiếp Discord",
                "12. Discord Voice Alert",
                "Chỉ join Voice Channel phát còi + TTS tiếng Việt lặp tới khi /ack",
                "idle",
                "Sẵn sàng kích hoạt gọi thoại sự cố CRITICAL",
            ),
        ];

        Arc::new(Self {
            store: Mutex::new(store),
            settings_tx,
            settings_rx,
            bus_tx,
            desktop,
            simulate: std::sync::atomic::AtomicBool::new(simulate),
            http,
            telemetry: RwLock::new(TelemetrySnapshot::default()),
            latest_frame: RwLock::new(None),
            alerts: RwLock::new(Vec::new()),
            proposals: RwLock::new(Vec::new()),
            agents: RwLock::new(agents),
            logs: RwLock::new(VecDeque::with_capacity(250)),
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
            sessions: Mutex::new(crate::songhoa::auth::SessionManager::default()),
            overridden_timer_slots: RwLock::new(HashMap::new()),
        })
    }

    pub fn current_settings(&self) -> SongHoaSettings {
        self.settings_rx.borrow().clone()
    }

    pub fn is_simulated(&self) -> bool {
        self.simulate.load(std::sync::atomic::Ordering::Relaxed) || self.desktop.is_none()
    }

    pub fn set_simulated(&self, enabled: bool) -> bool {
        if !enabled && self.desktop.is_none() {
            return true;
        }
        self.simulate
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
        self.is_simulated()
    }

    pub fn is_agent_enabled(&self, id: &str) -> bool {
        *self
            .settings_rx
            .borrow()
            .enabled_agents
            .get(id)
            .unwrap_or(&true)
    }

    pub async fn toggle_agent(&self, id: &str, enabled: bool, actor: &str) -> Result<(), String> {
        let mut cfg = self.current_settings();
        cfg.enabled_agents.insert(id.to_string(), enabled);
        self.update_settings(cfg, actor)
            .await
            .map_err(|r| r.errors.join("; "))?;

        let mut agents = self.agents.write().await;
        if let Some(card) = agents.iter_mut().find(|a| a.id == id) {
            card.enabled = enabled;
            card.state = if enabled { "running" } else { "disabled" }.into();
            card.last_activity = now_iso();
            card.detail = if enabled {
                format!("Đã bật lại bởi {actor}")
            } else {
                format!("Đã tạm tắt bởi {actor}")
            };
        }
        Ok(())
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
            while logs.len() > 250 {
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
        for id in ["agent_09_pump1_control", "agent_10_sv_control"] {
            self.set_agent_status(
                id,
                "paused",
                "KILL SWITCH ĐANG BẬT — đã chuyển sang chế độ Chỉ giám sát (monitor)",
            )
            .await;
        }
        self.push_log(
            "KillSwitch",
            "error",
            format!("KÍCH HOẠT DỪNG KHẨN CẤP bởi {actor} — ngắt quyền điều khiển Agent 9 & Agent 10."),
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
        self.set_agent_status(
            "agent_12_discord_voice",
            "idle",
            format!("Đã dừng lặp còi thoại theo lệnh /ack từ {actor}"),
        )
        .await;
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
            "Agent7-Watchdog",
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

        match &mut proposal.command {
            ControlCommand::SetSv { target_bar }
            | ControlCommand::SetTimerSlotSv { target_bar, .. } => {
                let clamped = target_bar.clamp(
                    cfg.control_safety.sv_hard_min_bar,
                    cfg.control_safety.sv_hard_max_bar,
                );
                *target_bar = (clamped * 100.0).round() / 100.0;
            }
            _ => {}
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
                    "Agent7-Watchdog",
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

    /// Dispatches GUI execution exclusively to Agent 8 (Auth), Agent 9 (Pump1), or Agent 10 (SV)
    /// under shared `input_mutex` + Human Override guard.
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

        let target_agent_id = match &proposal.command {
            ControlCommand::LoginScada => "agent_08_auth_zone7",
            ControlCommand::SetPump { .. } | ControlCommand::RotatePumpShift { .. } => {
                "agent_09_pump1_control"
            }
            ControlCommand::SetSv { .. } | ControlCommand::SetTimerSlotSv { .. } => {
                "agent_10_sv_control"
            }
        };
        if !self.is_agent_enabled(target_agent_id) {
            let err = format!("Agent `{target_agent_id}` đang bị tắt trên Dashboard.");
            proposal.status = ProposalStatus::Failed;
            proposal.result_message = Some(err.clone());
            self.update_proposal_state(proposal).await;
            return Err(err);
        }

        // Agent 8: Auto-login Zone 7 before Zone 8A/8B if enabled & expired
        if !matches!(proposal.command, ControlCommand::LoginScada)
            && cfg.control_safety.auto_login_zone7
            && self.is_agent_enabled("agent_08_auth_zone7")
            && now >= *self.scada_logged_in_until.read().await
        {
            if let Err(e) = self.run_agent08_auth_zone7(&cfg).await {
                proposal.status = ProposalStatus::Failed;
                proposal.result_message = Some(format!("Agent 8 lỗi đăng nhập Vùng 7: {e}"));
                self.update_proposal_state(proposal).await;
                return Err(e);
            }
            *self.scada_logged_in_until.write().await = now + 900;
        }

        let exec_res = match &proposal.command {
            ControlCommand::LoginScada => self.run_agent08_auth_zone7(&cfg).await,
            ControlCommand::SetPump {
                pump_index,
                turn_on,
            } => {
                self.run_agent09_pump1_control(&cfg, *pump_index, *turn_on)
                    .await
            }
            ControlCommand::RotatePumpShift {
                shift_label,
                turn_off_pump,
                turn_on_pump,
            } => {
                self.run_agent11_pump_rotation(&cfg, shift_label, *turn_off_pump, *turn_on_pump)
                    .await
            }
            ControlCommand::SetSv { target_bar } => {
                self.run_agent10_sv_control(&cfg, *target_bar).await
            }
            ControlCommand::SetTimerSlotSv {
                slot_index,
                slot_label,
                target_bar,
                is_restore,
            } => {
                self.run_agent10_timer_slot_control(
                    &cfg,
                    *slot_index,
                    slot_label,
                    *target_bar,
                    *is_restore,
                )
                .await
            }
        };

        match exec_res {
            Ok(msg) => {
                *self.last_control_sec.write().await = now_unix_sec();
                proposal.status = ProposalStatus::Executed;
                proposal.result_message = Some(msg.clone());
                self.set_agent_status(target_agent_id, "idle", msg.clone())
                    .await;
                self.push_log(target_agent_id, "info", format!("[{actor}] {msg}"))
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
                self.set_agent_status(target_agent_id, "error", err.clone())
                    .await;
                self.push_log(target_agent_id, "error", format!("Thất bại: {err}"))
                    .await;
                self.update_proposal_state(proposal).await;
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

    /// Agent 8 — Dedicated SCADA Auth Agent (Zone 7).
    async fn run_agent08_auth_zone7(&self, cfg: &SongHoaSettings) -> Result<String, String> {
        self.set_agent_status(
            "agent_08_auth_zone7",
            "running",
            "Đang mở Login Vùng 7 & copy User -> Password...",
        )
        .await;

        if self.is_simulated() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let msg = "[Mô phỏng] Agent 8 đã đăng nhập SCADA tại Vùng 7 (User -> Password).".to_string();
            self.set_agent_status("agent_08_auth_zone7", "idle", msg.clone())
                .await;
            return Ok(msg);
        }

        let desktop = self.desktop.as_ref().unwrap();
        focus_matching_window(desktop, &cfg.system.scada_window_title).await;
        let cancel = CancellationToken::new();

        click_point(desktop, cfg.regions_roi.zone7_login_icon, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(450)).await;
        click_point(desktop, cfg.regions_roi.zone7_user_box, &cancel).await?;
        send_key_chord(desktop, &["Ctrl", "a"], &cancel).await?;
        send_key_chord(desktop, &["Ctrl", "c"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(120)).await;
        click_point(desktop, cfg.regions_roi.zone7_pass_box, &cancel).await?;
        send_key_chord(desktop, &["Ctrl", "v"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(120)).await;
        click_point(desktop, cfg.regions_roi.zone7_ok_btn, &cancel).await?;
        send_key_chord(desktop, &["Return"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(350)).await;

        let msg = "Agent 8 đã hoàn tất đăng nhập phiên SCADA tại Vùng 7.".to_string();
        self.set_agent_status("agent_08_auth_zone7", "idle", msg.clone())
            .await;
        Ok(msg)
    }

    /// Agent 9 — Dedicated Pump 1/2/3 Control Agent (Zone 8A).
    async fn run_agent09_pump1_control(
        &self,
        cfg: &SongHoaSettings,
        pump_index: u8,
        turn_on: bool,
    ) -> Result<String, String> {
        if !(1..=3).contains(&pump_index) {
            return Err("Số thứ tự bơm cấp 1 chỉ hợp lệ từ 1 đến 3.".into());
        }
        self.set_agent_status(
            "agent_09_pump1_control",
            "running",
            format!(
                "Đang {} Bơm P010{} tại Vùng 8A...",
                if turn_on { "BẬT" } else { "TẮT" },
                pump_index
            ),
        )
        .await;

        let target_status = if turn_on {
            PumpStatus::Running
        } else {
            PumpStatus::Stopped
        };
        {
            let mut exp = self.expected_pumps.write().await;
            exp[(pump_index - 1) as usize] = target_status;
        }

        if self.is_simulated() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let mut sim = self.sim_scenario.write().await;
            match pump_index {
                1 => sim.pump_p0101 = Some(target_status),
                2 => sim.pump_p0102 = Some(target_status),
                _ => sim.pump_p0103 = Some(target_status),
            }
            return Ok(format!(
                "[Mô phỏng] Agent 9 (Vùng 8A): Đã {} Bơm P010{} và xác nhận Vùng 1.",
                if turn_on { "BẬT" } else { "TẮT" },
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
            "Agent 9 (Vùng 8A): Đã gửi lệnh {} Bơm P010{} trên SCADA.",
            if turn_on { "BẬT" } else { "TẮT" },
            pump_index
        ))
    }

    /// Agent 10 — Dedicated Pressure SV Control Agent (Zone 8B).
    async fn run_agent10_sv_control(
        &self,
        cfg: &SongHoaSettings,
        target_bar: f64,
    ) -> Result<String, String> {
        if target_bar < cfg.control_safety.sv_hard_min_bar
            || target_bar > cfg.control_safety.sv_hard_max_bar
        {
            return Err(format!(
                "SV {target_bar:.2} bar vượt giới hạn cứng [{:.2}, {:.2}] bar.",
                cfg.control_safety.sv_hard_min_bar, cfg.control_safety.sv_hard_max_bar
            ));
        }
        self.set_agent_status(
            "agent_10_sv_control",
            "running",
            format!("Đang ghi áp suất đặt SV = {target_bar:.2} bar tại Vùng 8B..."),
        )
        .await;

        if self.is_simulated() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let mut sim = self.sim_scenario.write().await;
            sim.sv_bar = Some(target_bar);
            sim.ps7016_bar = Some(target_bar);
            if let Some(pt) = sim.pt_pressure_bar {
                sim.pt_pressure_bar = Some((pt - cfg.control_safety.step_adjust_bar).max(2.6));
            }
            return Ok(format!(
                "[Mô phỏng] Agent 10 (Vùng 8B): Đã ghi SV = {target_bar:.2} bar và xác nhận Vùng 6."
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
            "Agent Ô 10: Đã ghi SV = {target_bar:.2} bar trên SCADA."
        ))
    }

    /// Agent Ô 10 — Ghi áp suất mục tiêu (3.0 bar) vào đúng ô khung giờ real-time trong bảng Timer (9 khung giờ).
    async fn run_agent10_timer_slot_control(
        &self,
        cfg: &SongHoaSettings,
        slot_index: usize,
        slot_label: &str,
        target_bar: f64,
        is_restore: bool,
    ) -> Result<String, String> {
        if target_bar < cfg.control_safety.sv_hard_min_bar
            || target_bar > cfg.control_safety.sv_hard_max_bar
        {
            return Err(format!(
                "Giá trị {target_bar:.2} bar vượt giới hạn cứng [{:.2}, {:.2}] bar.",
                cfg.control_safety.sv_hard_min_bar, cfg.control_safety.sv_hard_max_bar
            ));
        }
        let slot = cfg
            .agent_10_pressure_timer
            .timer_slots
            .get(slot_index)
            .ok_or_else(|| format!("Không tìm thấy khung giờ Timer #{slot_index}"))?;

        self.set_agent_status(
            "agent_10_sv_control",
            "running",
            format!(
                "Ô 10: Đang {} khung giờ `{slot_label}` -> {target_bar:.2} bar...",
                if is_restore { "khôi phục" } else { "hạ áp" }
            ),
        )
        .await;

        if !is_restore {
            let mut map = self.overridden_timer_slots.write().await;
            map.entry(slot_index).or_insert(slot.default_bar);
        } else {
            self.overridden_timer_slots.write().await.remove(&slot_index);
        }

        if self.is_simulated() {
            tokio::time::sleep(Duration::from_millis(220)).await;
            let mut sim = self.sim_scenario.write().await;
            sim.sv_bar = Some(target_bar);
            sim.ps7016_bar = Some(target_bar);
            if !is_restore && let Some(pt) = sim.pt_pressure_bar {
                sim.pt_pressure_bar = Some((pt - 0.5).max(2.8));
            }
            return Ok(format!(
                "[Mô phỏng] Agent Ô 10: Đã {} khung giờ `Timer: {slot_label}` = {target_bar:.2} bar (gốc {:.1} bar).",
                if is_restore { "khôi phục" } else { "ghi" },
                slot.default_bar
            ));
        }

        let desktop = self.desktop.as_ref().unwrap();
        focus_matching_window(desktop, &cfg.system.scada_window_title).await;
        let cancel = CancellationToken::new();

        // Mở Tab Vùng 8 -> click đúng ô khung giờ trong Ô 10 -> nhập target_bar -> Enter -> về Home
        click_point(desktop, cfg.regions_roi.zone8_control_icon, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(450)).await;
        click_point(desktop, slot.click_point, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(120)).await;
        send_key_chord(desktop, &["Ctrl", "a"], &cancel).await?;
        let obs = desktop
            .observe_passive(CaptureRequest::default())
            .await
            .map_err(|e| e.to_string())?;
        desktop
            .apply(
                obs.observation_id,
                Primitive::Text(format!("{target_bar:.1}")),
                cancel.clone(),
            )
            .await
            .map_err(|e| e.to_string())?;
        send_key_chord(desktop, &["Return"], &cancel).await?;
        tokio::time::sleep(Duration::from_millis(350)).await;
        click_point(desktop, cfg.regions_roi.home_icon, &cancel).await?;

        Ok(format!(
            "Agent Ô 10: Đã {} khung giờ `Timer: {slot_label}` = {target_bar:.2} bar trên SCADA.",
            if is_restore { "khôi phục" } else { "ghi" }
        ))
    }

    /// Agent Ô 11 — Chuyển ca 2 bơm cấp 1 (3,1 -> 1,2 -> 2,3), quay ra đọc FM21 > 250 m³/h,
    /// chờ delay 20s và tự tắt/bật lại tối đa `max_retry_count` lần nếu chưa đạt lưu lượng.
    async fn run_agent11_pump_rotation(
        &self,
        cfg: &SongHoaSettings,
        shift_label: &str,
        turn_off_pump: u8,
        turn_on_pump: u8,
    ) -> Result<String, String> {
        let sched = &cfg.agent_11_raw_pump_scheduler;
        let min_flow = sched.min_flow_verify_m3h;
        let delay_sec = if self.is_simulated() {
            sched.verify_delay_sec.min(3)
        } else {
            sched.verify_delay_sec
        };
        let off_pause_sec = if self.is_simulated() {
            sched.restart_off_pause_sec.min(1)
        } else {
            sched.restart_off_pause_sec
        };

        self.set_agent_status(
            "agent_09_pump1_control",
            "running",
            format!("Ô 11 ({shift_label}): Tắt P010{turn_off_pump} -> Bật P010{turn_on_pump}..."),
        )
        .await;

        // 1. Thực hiện thao tác Tắt bơm cũ -> Bật bơm mới tại Ô 11
        self.act_o11_pump(cfg, turn_off_pump, false).await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
        self.act_o11_pump(cfg, turn_on_pump, true).await?;

        // 2. Quay về Home đọc FM21 và kiểm tra > min_flow (250 m³/h) kèm retry
        for attempt in 0..=sched.max_retry_count {
            let flow_now = self.telemetry.read().await.fm21_flow_m3h.unwrap_or(0.0);
            if flow_now > min_flow {
                return Ok(format!(
                    "Agent Ô 11 ({shift_label}): Chuyển ca thành công (Tắt P010{turn_off_pump}, Bật P010{turn_on_pump}) — FM21={flow_now:.1} m³/h > {min_flow:.0} m³/h."
                ));
            }

            self.set_agent_status(
                "agent_09_pump1_control",
                "running",
                format!(
                    "Ô 11: FM21={flow_now:.1} <= {min_flow:.0} m³/h — chờ delay {delay_sec}s (lần kiểm tra {}/{})",
                    attempt + 1,
                    sched.max_retry_count + 1
                ),
            )
            .await;
            tokio::time::sleep(Duration::from_secs(delay_sec)).await;

            let flow_after = self.telemetry.read().await.fm21_flow_m3h.unwrap_or(0.0);
            if flow_after > min_flow {
                return Ok(format!(
                    "Agent Ô 11 ({shift_label}): Đạt lưu lượng sau chờ {delay_sec}s — FM21={flow_after:.1} m³/h > {min_flow:.0} m³/h."
                ));
            }

            if attempt < sched.max_retry_count {
                self.push_log(
                    "Agent11-Pump",
                    "warn",
                    format!(
                        "FM21={flow_after:.1} <= {min_flow:.0} m³/h — Tắt rồi Bật lại P010{turn_on_pump} (lần thử {}/{})",
                        attempt + 1,
                        sched.max_retry_count
                    ),
                )
                .await;
                self.act_o11_pump(cfg, turn_on_pump, false).await?;
                tokio::time::sleep(Duration::from_secs(off_pause_sec)).await;
                self.act_o11_pump(cfg, turn_on_pump, true).await?;
            }
        }

        // Hết số lần thử lại -> Báo CRITICAL + gọi thoại Discord (+ tùy chọn bật lại bơm cũ)
        if sched.fallback_restore_prev_pump {
            let _ = self.act_o11_pump(cfg, turn_off_pump, true).await;
        }
        let final_flow = self.telemetry.read().await.fm21_flow_m3h.unwrap_or(0.0);
        self.raise_alert(AlertEvent {
            id: Uuid::new_v4().to_string(),
            timestamp: now_iso(),
            zone: "Ô 11 (Bơm cấp 1)".into(),
            code: "o11_rotation_low_flow".into(),
            severity: AlertSeverity::Critical,
            message: format!(
                "Chuyển ca {shift_label} (Bật P010{turn_on_pump}) thất bại sau {} lần thử lại: FM21={final_flow:.1} <= {min_flow:.0} m³/h! Yêu cầu kiểm tra hiện trường ngay.",
                sched.max_retry_count
            ),
            notify_discord: true,
            voice_call: true,
            acknowledged: false,
        })
        .await;

        Err(format!(
            "Agent Ô 11: Hết {} lần retry nhưng FM21={final_flow:.1} vẫn <= {min_flow:.0} m³/h.",
            sched.max_retry_count
        ))
    }

    async fn act_o11_pump(
        &self,
        cfg: &SongHoaSettings,
        pump_index: u8,
        turn_on: bool,
    ) -> Result<(), String> {
        let target_status = if turn_on {
            PumpStatus::Running
        } else {
            PumpStatus::Stopped
        };
        if (1..=3).contains(&pump_index) {
            self.expected_pumps.write().await[(pump_index - 1) as usize] = target_status;
        }
        if self.is_simulated() {
            let mut sim = self.sim_scenario.write().await;
            match pump_index {
                1 => sim.pump_p0101 = Some(target_status),
                2 => sim.pump_p0102 = Some(target_status),
                _ => sim.pump_p0103 = Some(target_status),
            }
            return Ok(());
        }

        let desktop = self.desktop.as_ref().unwrap();
        focus_matching_window(desktop, &cfg.system.scada_window_title).await;
        let cancel = CancellationToken::new();
        click_point(desktop, cfg.regions_roi.zone8_control_icon, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let btn = match (pump_index, turn_on) {
            (1, true) => cfg.regions_roi.zone8_o11_p1_aut,
            (1, false) => cfg.regions_roi.zone8_o11_p1_off,
            (2, true) => cfg.regions_roi.zone8_o11_p2_aut,
            (2, false) => cfg.regions_roi.zone8_o11_p2_off,
            (_, true) => cfg.regions_roi.zone8_o11_p3_aut,
            (_, false) => cfg.regions_roi.zone8_o11_p3_off,
        };
        click_point(desktop, btn, &cancel).await?;
        tokio::time::sleep(Duration::from_millis(350)).await;
        click_point(desktop, cfg.regions_roi.home_icon, &cancel).await?;
        Ok(())
    }

    /// Spawns the shared Frame Hub + all 12 independent single-responsibility agents + Schedule Coordinator.
    pub fn spawn_agents(self: &Arc<Self>, cancel: CancellationToken) {
        let (frame_tx, frame_rx) = watch::channel(FrameTick::default());

        // Schedule Coordinator: Agent O10 Timer Slot Rollover & Agent O11 3-Shift Pump Rotation (GMT+7)
        {
            let rt = Arc::clone(self);
            let c = cancel.clone();
            tokio::spawn(async move {
                run_schedule_coordinator(rt, c).await;
            });
        }

        // Human Mouse Override watcher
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
                            if input_ev.source.may_interrupt(false)
                                && matches!(input_ev.kind, InputKind::Motion { .. } | InputKind::Button { .. })
                            {
                                let pause_sec = rt.current_settings().control_safety.human_mouse_override_pause_sec;
                                *rt.human_override_until.write().await = now_unix_sec() + pause_sec;
                            }
                        }
                    }
                }
            });
        }

        // Shared single-capture Frame Hub (<6ms) so Agents 1..6 never capture redundantly
        {
            let rt = Arc::clone(self);
            let c = cancel.clone();
            tokio::spawn(async move {
                run_frame_hub(rt, frame_tx, c).await;
            });
        }

        // Nhóm 1: 6 independent monitoring agents (each subscribes to frame_rx)
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent01_pump1(rt, rx, c).await });
        }
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent02_flow_fm21(rt, rx, c).await });
        }
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent03_ph51(rt, rx, c).await });
        }
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent04_pt_camera(rt, rx, c).await });
        }
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx.clone(), cancel.clone());
            tokio::spawn(async move { run_agent05_clo710(rt, rx, c).await });
        }
        {
            let (rt, rx, c) = (Arc::clone(self), frame_rx, cancel.clone());
            tokio::spawn(async move { run_agent06_station_pressure(rt, rx, c).await });
        }

        // Nhóm 2: Agent 7 — Safety Watchdog & Interlock
        {
            let (rt, c) = (Arc::clone(self), cancel.clone());
            tokio::spawn(async move { run_agent07_watchdog(rt, c).await });
        }

        // Nhóm 4: Agent 11 (Discord Text) & Agent 12 (Discord Voice Alert)
        {
            let (rt, c) = (Arc::clone(self), cancel.clone());
            tokio::spawn(async move { run_agent11_discord_text(rt, c).await });
        }
        {
            let (rt, c) = (Arc::clone(self), cancel);
            tokio::spawn(async move { run_agent12_discord_voice(rt, c).await });
        }
    }
}

async fn run_frame_hub(
    rt: Arc<SongHoaRuntime>,
    frame_tx: watch::Sender<FrameTick>,
    cancel: CancellationToken,
) {
    let mut tick = 0u64;
    loop {
        let interval = rt.current_settings().system.poll_interval_sec.max(1);
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
        }
        tick += 1;
        let frame = if !rt.is_simulated()
            && let Some(desktop) = &rt.desktop
        {
            match desktop.observe_passive(CaptureRequest::default()).await {
                Ok(obs) => {
                    *rt.latest_frame.write().await = Some(obs.frame.clone());
                    Some(obs.frame)
                }
                Err(e) => {
                    rt.push_log("FrameHub", "warn", format!("Lỗi chụp màn hình: {e}"))
                        .await;
                    None
                }
            }
        } else {
            None
        };

        {
            let mut snap = rt.telemetry.write().await;
            snap.timestamp = now_iso();
            snap.unix_sec = now_unix_sec();
            snap.simulated = rt.is_simulated();
        }
        let _ = frame_tx.send(FrameTick { tick, frame });

        // Give the 6 read-only agents a brief beat to merge their zone readings, then notify Agent 7 Watchdog
        tokio::time::sleep(Duration::from_millis(120)).await;
        let snap = rt.telemetry.read().await.clone();
        let _ = rt.bus_tx.send(BusEvent::TelemetryUpdated(snap));
    }
}

/// Agent 1 — Zone 1 Raw Water Pumps HSV Monitor
async fn run_agent01_pump1(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    const ID: &str = "agent_01_pump1_monitor";
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => if res.is_err() { break },
        }
        if !rt.is_agent_enabled(ID) {
            continue;
        }
        let cfg = rt.current_settings();
        let interval = cfg.system.poll_interval_sec.max(1);
        let ft = rx.borrow().clone();

        let (p1, p2, p3) = if let Some(frame) = ft.frame {
            let p1 = crop_roi(&frame, cfg.regions_roi.zone1_pumps.p0101)
                .map(|c| classify_pump_hsv(&c).0)
                .unwrap_or(PumpStatus::Unknown);
            let p2 = crop_roi(&frame, cfg.regions_roi.zone1_pumps.p0102)
                .map(|c| classify_pump_hsv(&c).0)
                .unwrap_or(PumpStatus::Unknown);
            let p3 = crop_roi(&frame, cfg.regions_roi.zone1_pumps.p0103)
                .map(|c| classify_pump_hsv(&c).0)
                .unwrap_or(PumpStatus::Unknown);
            (p1, p2, p3)
        } else {
            let sim = rt.sim_scenario.read().await.clone();
            (
                sim.pump_p0101.unwrap_or(PumpStatus::Running),
                sim.pump_p0102.unwrap_or(PumpStatus::Stopped),
                sim.pump_p0103.unwrap_or(PumpStatus::Stopped),
            )
        };

        let running = {
            let mut snap = rt.telemetry.write().await;
            snap.pump_p0101 = p1;
            snap.pump_p0102 = p2;
            snap.pump_p0103 = p3;
            if p1 == PumpStatus::Running {
                snap.pump_runtime_sec[0] += interval;
            }
            if p2 == PumpStatus::Running {
                snap.pump_runtime_sec[1] += interval;
            }
            if p3 == PumpStatus::Running {
                snap.pump_runtime_sec[2] += interval;
            }
            snap.running_pump_count()
        };
        rt.set_agent_status(
            ID,
            "running",
            format!("Chu kỳ #{} | Chạy {running}/3 bơm (P0101={p1:?}, P0102={p2:?}, P0103={p3:?})", ft.tick),
        )
        .await;
    }
}

/// Agent 2 — Zone 2 FM21 Flow & Totalizer OCR Monitor
async fn run_agent02_flow_fm21(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    const ID: &str = "agent_02_flow_fm21";
    let mut med = Median3::default();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => if res.is_err() { break },
        }
        if !rt.is_agent_enabled(ID) {
            continue;
        }
        let cfg = rt.current_settings();
        let interval = cfg.system.poll_interval_sec.max(1);
        let ft = rx.borrow().clone();

        if let Some(frame) = ft.frame {
            if !cfg.system.vision_model.trim().is_empty()
                && let Some(c) = crop_roi(&frame, cfg.regions_roi.zone2_flow_raw_fm21)
                && let Ok(v) = ocr_roi_with_vision(
                    &rt.http,
                    &cfg.system,
                    &c,
                    "Read the two green numbers on black background (top: flow m3/h, bottom: total m3). Return JSON: {\"flow\": number|null, \"total\": number|null}",
                )
                .await
            {
                let mut snap = rt.telemetry.write().await;
                if let Some(f) = v.get("flow").and_then(|x| x.as_f64()) {
                    snap.fm21_flow_m3h = Some(med.push(f));
                }
                if let Some(t) = v.get("total").and_then(|x| x.as_f64()) {
                    snap.fm21_total_m3 = Some(t);
                }
            }
        } else {
            let sim = rt.sim_scenario.read().await.clone();
            let jitter = ((ft.tick % 5) as f64 - 2.0) * 0.2;
            let raw = sim.fm21_flow_m3h.unwrap_or(291.7 + jitter);
            let mut snap = rt.telemetry.write().await;
            snap.fm21_flow_m3h = Some(med.push(raw));
            if !sim.fm21_stagnant {
                snap.fm21_total_m3 = Some(
                    snap.fm21_total_m3.unwrap_or(1_677_722.0) + (raw / 3600.0) * interval as f64,
                );
            }
        }
        let (f, tot) = {
            let s = rt.telemetry.read().await;
            (s.fm21_flow_m3h.unwrap_or(0.0), s.fm21_total_m3.unwrap_or(0.0))
        };
        rt.set_agent_status(ID, "running", format!("FM21={f:.1} m³/h | Tổng={tot:.1} m³"))
            .await;
    }
}

/// Agent 3 — Zone 3 pH51 OCR Monitor
async fn run_agent03_ph51(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    const ID: &str = "agent_03_ph51";
    let mut med = Median3::default();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => if res.is_err() { break },
        }
        if !rt.is_agent_enabled(ID) {
            continue;
        }
        let cfg = rt.current_settings();
        let ft = rx.borrow().clone();

        if let Some(frame) = ft.frame {
            if !cfg.system.vision_model.trim().is_empty()
                && let Some(c) = crop_roi(&frame, cfg.regions_roi.zone3_ph51)
                && let Ok(v) = ocr_roi_with_vision(
                    &rt.http,
                    &cfg.system,
                    &c,
                    "Read pH51 numeric value. Return JSON: {\"ph51\": number|null}",
                )
                .await
                && let Some(ph) = v.get("ph51").and_then(|x| x.as_f64())
            {
                rt.telemetry.write().await.ph51 = Some(med.push(ph));
            }
        } else {
            let sim = rt.sim_scenario.read().await.clone();
            let jitter = ((ft.tick % 5) as f64 - 2.0) * 0.01;
            let val = sim.ph51.unwrap_or(7.4 + jitter);
            rt.telemetry.write().await.ph51 = Some(med.push(val));
        }
        let ph = rt.telemetry.read().await.ph51.unwrap_or(0.0);
        rt.set_agent_status(ID, "running", format!("pH51={ph:.2} (Median-3)"))
            .await;
    }
}

/// Agent 4 — Zone 4 Phuoc Thuan Camera (NoxPlayer / Tiandy) Liveness & Meter Monitor
async fn run_agent04_pt_camera(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    const ID: &str = "agent_04_pt_camera";
    let mut med_press = Median3::default();
    let mut last_cam_ts = String::new();
    let mut last_cam_change_sec = now_unix_sec();

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => if res.is_err() { break },
        }
        if !rt.is_agent_enabled(ID) {
            continue;
        }
        let cfg = rt.current_settings();
        let interval = cfg.system.poll_interval_sec.max(1);
        let now = now_unix_sec();
        let ft = rx.borrow().clone();

        if let Some(frame) = ft.frame {
            if !cfg.system.vision_model.trim().is_empty()
                && let Some(c) = crop_roi(&frame, cfg.regions_roi.zone4_phuoc_thuan_cam)
                && let Ok(v) = ocr_roi_with_vision(
                    &rt.http,
                    &cfg.system,
                    &c,
                    "Read the Tiandy camera top-left timestamp, green LCD flow m3/h, totalizer m3, and pressure bar (if shown). Return JSON: {\"timestamp\": string|null, \"flow\": number|null, \"total\": number|null, \"pressure\": number|null}",
                )
                .await
            {
                let mut snap = rt.telemetry.write().await;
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
                    snap.pt_pressure_bar = Some(med_press.push(p));
                }
            }
        } else {
            let sim = rt.sim_scenario.read().await.clone();
            let jitter = ((ft.tick % 5) as f64 - 2.0) * 0.02;
            let mut snap = rt.telemetry.write().await;
            snap.pt_flow_m3h = Some(237.3 + jitter * 10.0);
            snap.pt_total_m3 = Some(
                snap.pt_total_m3.unwrap_or(8_744_473.1) + (237.3 / 3600.0) * interval as f64,
            );
            snap.pt_pressure_bar = Some(med_press.push(sim.pt_pressure_bar.unwrap_or(3.15 + jitter)));
            snap.pt_cam_alive = !sim.pt_cam_frozen;
            if snap.pt_cam_alive {
                snap.pt_cam_timestamp = Some(now_iso());
            }
        }

        let (p, alive) = {
            let s = rt.telemetry.read().await;
            (s.pt_pressure_bar.unwrap_or(0.0), s.pt_cam_alive)
        };
        rt.set_agent_status(
            ID,
            if alive { "running" } else { "error" },
            format!(
                "Áp Phước Thuận={p:.2} bar | Camera={}",
                if alive { "ONLINE" } else { "MẤT TÍN HIỆU" }
            ),
        )
        .await;
    }
}

/// Agent 5 — Zone 5 Clo710 Residual Chlorine Monitor
async fn run_agent05_clo710(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    const ID: &str = "agent_05_clo710";
    let mut med = Median3::default();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => if res.is_err() { break },
        }
        if !rt.is_agent_enabled(ID) {
            continue;
        }
        let cfg = rt.current_settings();
        let ft = rx.borrow().clone();

        if let Some(frame) = ft.frame {
            if !cfg.system.vision_model.trim().is_empty()
                && let Some(c) = crop_roi(&frame, cfg.regions_roi.zone5_clo710)
                && let Ok(v) = ocr_roi_with_vision(
                    &rt.http,
                    &cfg.system,
                    &c,
                    "Read Clo710 residual chlorine value in mg/L. Return JSON: {\"clo710\": number|null}",
                )
                .await
                && let Some(clo) = v.get("clo710").and_then(|x| x.as_f64())
            {
                rt.telemetry.write().await.clo710_mg_l = Some(med.push(clo));
            }
        } else {
            let sim = rt.sim_scenario.read().await.clone();
            let jitter = ((ft.tick % 5) as f64 - 2.0) * 0.005;
            let val = sim.clo710_mg_l.unwrap_or(0.60 + jitter);
            rt.telemetry.write().await.clo710_mg_l = Some(med.push(val));
        }
        let clo = rt.telemetry.read().await.clo710_mg_l.unwrap_or(0.0);
        rt.set_agent_status(ID, "running", format!("Clo710={clo:.2} mg/L"))
            .await;
    }
}

/// Agent 6 — Zone 6 Station Pressure PS7016 / SV Monitor
async fn run_agent06_station_pressure(
    rt: Arc<SongHoaRuntime>,
    mut rx: watch::Receiver<FrameTick>,
    cancel: CancellationToken,
) {
    const ID: &str = "agent_06_station_pressure";
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = rx.changed() => if res.is_err() { break },
        }
        if !rt.is_agent_enabled(ID) {
            continue;
        }
        let cfg = rt.current_settings();
        let ft = rx.borrow().clone();

        if let Some(frame) = ft.frame {
            if !cfg.system.vision_model.trim().is_empty()
                && let Some(c) = crop_roi(&frame, cfg.regions_roi.zone6_pressure_ps7016_sv)
                && let Ok(v) = ocr_roi_with_vision(
                    &rt.http,
                    &cfg.system,
                    &c,
                    "Read PS7016 actual pressure and SV setpoint in bar. Return JSON: {\"ps7016\": number|null, \"sv\": number|null}",
                )
                .await
            {
                let mut snap = rt.telemetry.write().await;
                if let Some(pv) = v.get("ps7016").and_then(|x| x.as_f64()) {
                    snap.ps7016_bar = Some(pv);
                }
                if let Some(sv) = v.get("sv").and_then(|x| x.as_f64()) {
                    snap.sv_bar = Some(sv);
                }
            }
        } else {
            let sim = rt.sim_scenario.read().await.clone();
            let mut snap = rt.telemetry.write().await;
            let sv = sim.sv_bar.unwrap_or(snap.sv_bar.unwrap_or(4.0));
            snap.sv_bar = Some(sv);
            snap.ps7016_bar = Some(sim.ps7016_bar.unwrap_or(sv));
        }

        let (pv, sv) = {
            let s = rt.telemetry.read().await;
            (s.ps7016_bar.unwrap_or(0.0), s.sv_bar.unwrap_or(0.0))
        };
        rt.set_agent_status(ID, "running", format!("PS7016={pv:.2} bar | SV={sv:.2} bar"))
            .await;
    }
}

/// Agent 7 — Safety Watchdog & Interlock Rule Engine
async fn run_agent07_watchdog(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    const ID: &str = "agent_07_watchdog";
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
        if !rt.is_agent_enabled(ID) {
            continue;
        }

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

        // Zone 2: FM21 Flow & Stagnant Totalizer
        let n_run = snap.running_pump_count();
        let z2 = &cfg.alerts.zone2_flow_fm21;
        if n_run > 0 {
            let min_req = match n_run {
                1 => z2.min_flow_1_pump,
                2 => z2.min_flow_2_pumps,
                _ => z2.min_flow_3_pumps,
            };
            if let Some(q) = snap.fm21_flow_m3h
                && sustained(&mut timers, "z2_low_flow", q < min_req, now, z2.debounce_sec)
            {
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

        // Zone 3: pH51
        let z3 = &cfg.alerts.zone3_ph51;
        if let Some(ph) = snap.ph51 {
            ph_history.push_back((now, ph));
            let win_sec = z3.delta_window_min * 60;
            while ph_history
                .front()
                .is_some_and(|(t, _)| now.saturating_sub(*t) > win_sec)
            {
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
                        "pH51={ph:.2} vượt ngưỡng CRITICAL [{:.2}–{:.2}]! Kiểm tra BỂ PAC / BỂ XÚT hoặc đầu dò pH51.",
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
                    message: format!("pH51={ph:.2} ngoài dải WARN [{:.2}–{:.2}].", z3.warn_min, z3.warn_max),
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

        // Zone 4: Phuoc Thuan Camera Liveness + Pressure Interlock -> Agent 10 (Vùng 8B)
        let z4 = &cfg.alerts.zone4_phuoc_thuan;
        if !snap.pt_cam_alive {
            rt.raise_alert(AlertEvent {
                id: Uuid::new_v4().to_string(),
                timestamp: now_iso(),
                zone: "Vùng 4 (Camera Phước Thuận)".into(),
                code: "z4_cam_frozen".into(),
                severity: AlertSeverity::Critical,
                message: "Mất tín hiệu / đứng hình camera Tiandy Trạm Phước Thuận — ĐÃ KHÓA TẠM THỜI tự động hạ áp Agent 10!".into(),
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
                        "Áp suất Trạm Phước Thuận cao ({pt_bar:.2} bar >= cảnh báo sớm {:.2} bar).",
                        z4.warn_pressure_bar
                    ),
                    notify_discord: z4.notify_discord,
                    voice_call: false,
                    acknowledged: false,
                })
                .await;
            }

            let a10 = &cfg.agent_10_pressure_timer;
            if sustained(
                &mut timers,
                "z4_over_pressure",
                pt_bar > a10.trigger_phuoc_thuan_bar,
                now,
                a10.confirm_duration_sec,
            ) {
                rt.raise_alert(AlertEvent {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_iso(),
                    zone: "Vùng 4 (Trạm Phước Thuận)".into(),
                    code: "z4_over_pressure".into(),
                    severity: AlertSeverity::Critical,
                    message: format!(
                        "Áp suất Trạm Phước Thuận = {pt_bar:.2} bar vượt ngưỡng {:.2} bar liên tục {}s!",
                        a10.trigger_phuoc_thuan_bar, a10.confirm_duration_sec
                    ),
                    notify_discord: z4.notify_discord,
                    voice_call: z4.voice_call_discord,
                    acknowledged: false,
                })
                .await;

                if a10.enabled && z4.auto_adjust_via_zone8 {
                    let last_ctrl = *rt.last_control_sec.read().await;
                    if now.saturating_sub(last_ctrl) >= a10.cooldown_sec {
                        let (_, _, now_min) = crate::songhoa::settings::vn_clock_now();
                        if let Some((slot_idx, slot)) = a10.find_slot_for_minute(now_min) {
                            rt.submit_control_request(
                                "Agent 7 -> Agent Ô 10 (Liên động Áp Phước Thuận)",
                                format!(
                                    "Áp Phước Thuận {pt_bar:.2} bar > {:.1} bar → Ghi {:.1} bar vào Ô 10 khung giờ `Timer: {}` (gốc {:.1} bar)",
                                    a10.trigger_phuoc_thuan_bar,
                                    a10.target_setpoint_bar,
                                    slot.label,
                                    slot.default_bar
                                ),
                                ControlCommand::SetTimerSlotSv {
                                    slot_index: slot_idx,
                                    slot_label: slot.label.clone(),
                                    target_bar: a10.target_setpoint_bar,
                                    is_restore: false,
                                },
                            )
                            .await;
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
            while clo_history
                .front()
                .is_some_and(|(t, _)| now.saturating_sub(*t) > 300)
            {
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
                        "Clo dư Clo710={clo:.2} mg/L vượt ngưỡng CRITICAL [{:.2}–{:.2}] mg/L! Kiểm tra BỒN CLORATOR.",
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

        // Zone 6: |PS7016 - SV|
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
                        "PS7016={pv:.2} bar lệch SV={sv:.2} bar (|Δ|={diff:.2} > {:.2} bar) quá {} phút.",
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
            ID,
            "running",
            format!("Chế độ {:?} | Đã kiểm tra 6 vùng lúc {}", cfg.system.mode, snap.timestamp),
        )
        .await;
    }
}

/// Agent 11 — Dedicated Discord Text, Periodic Report & Control Log Agent
async fn run_agent11_discord_text(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    const ID: &str = "agent_11_discord_text";
    let mut rx = rt.bus_tx.subscribe();
    let mut last_report_sec = now_unix_sec();

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            ev = rx.recv() => {
                if !rt.is_agent_enabled(ID) { continue; }
                if let Ok(event) = ev {
                    let cfg = rt.current_settings();
                    match event {
                        BusEvent::AlertRaised(alert) if alert.notify_discord => {
                            let msg = format_alert_message(&alert, &cfg.discord.oncall_role_id);
                            let png = capture_alert_png(&rt).await;
                            match send_discord_message(
                                &rt.http,
                                &cfg.discord,
                                DiscordTarget::Alert,
                                &msg,
                                png.map(|b| ("scada_alert.png", b)),
                            ).await {
                                Ok(_) => rt.set_agent_status(ID, "running", format!("Đã gửi cảnh báo {} lên Discord.", alert.zone)).await,
                                Err(e) => rt.push_log("Agent11-Discord", "warn", format!("Chưa gửi được Discord: {e}")).await,
                            }
                        }
                        BusEvent::ControlProposed(prop) => {
                            let msg = format!(
                                "🛡️ **YÊU CẦU DUYỆT LỆNH (HITL)** (`{}`)\n• Nguồn: {}\n• Lý do: {}\n_Mở Dashboard để bấm [Đồng ý] hoặc [Hủy]._",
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
            _ = tokio::time::sleep(Duration::from_secs(10)) => {
                if !rt.is_agent_enabled(ID) { continue; }
                let cfg = rt.current_settings();
                let now = now_unix_sec();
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
                    rt.set_agent_status(ID, "running", "Đã gửi báo cáo định kỳ 6 vùng lên Discord.").await;
                }
            }
        }
    }
}

/// Agent 12 — Dedicated Discord Voice Alert Agent (TTS repeat until /ack)
async fn run_agent12_discord_voice(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    const ID: &str = "agent_12_discord_voice";
    let mut rx = rt.bus_tx.subscribe();
    let mut last_voice_sec = 0u64;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            ev = rx.recv() => {
                if !rt.is_agent_enabled(ID) { continue; }
                if let Ok(BusEvent::AlertRaised(alert)) = ev
                    && alert.voice_call
                {
                    let cfg = rt.current_settings();
                    let spoken = format!("Cảnh báo trạm cấp nước Sông Hỏa tại {}. {}", alert.zone, alert.message);
                    match trigger_voice_alert(&rt.http, &cfg.discord, &spoken).await {
                        Ok(_) => rt.set_agent_status(ID, "running", format!("Đang phát cảnh báo thoại cho {}.", alert.zone)).await,
                        Err(e) => rt.set_agent_status(ID, "idle", format!("Voice Bridge chưa chạy: {e}")).await,
                    }
                    last_voice_sec = now_unix_sec();
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(5)) => {
                if !rt.is_agent_enabled(ID) { continue; }
                let cfg = rt.current_settings();
                let now = now_unix_sec();
                let repeat_sec = cfg.discord.voice_repeat_interval_sec.max(15);
                if now.saturating_sub(last_voice_sec) >= repeat_sec {
                    let pending_voice = {
                        let alerts = rt.alerts.read().await;
                        alerts.iter().find(|a| !a.acknowledged && a.voice_call).cloned()
                    };
                    if let Some(alert) = pending_voice {
                        let spoken = format!("Nhắc lại cảnh báo Sông Hỏa chưa xác nhận tại {}. {}", alert.zone, alert.message);
                        let _ = trigger_voice_alert(&rt.http, &cfg.discord, &spoken).await;
                        rt.set_agent_status(ID, "running", format!("Lặp lại còi thoại cho {} (chờ /ack).", alert.zone)).await;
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

/// Coordinates real-time GMT+7 schedules for:
/// - Agent Ô 10: Restoring original Timer setpoint when rolling over to a new slot.
/// - Agent Ô 11: Triggering 3-shift single-swap raw water pump rotation (03:00 / 10:00 / 17:00).
async fn run_schedule_coordinator(rt: Arc<SongHoaRuntime>, cancel: CancellationToken) {
    let mut last_timer_slot: Option<usize> = None;
    let mut last_pump_shift: Option<usize> = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(15)) => {}
        }

        let cfg = rt.current_settings();
        let (_, _, now_min) = crate::songhoa::settings::vn_clock_now();

        // 1. Agent Ô 10 Slot Rollover Restore
        if let Some((cur_slot_idx, _)) = cfg.agent_10_pressure_timer.find_slot_for_minute(now_min) {
            if let Some(prev_idx) = last_timer_slot
                && prev_idx != cur_slot_idx
                && cfg.agent_10_pressure_timer.restore_original_on_slot_change
            {
                let prev_orig = rt.overridden_timer_slots.read().await.get(&prev_idx).copied();
                if let Some(orig_bar) = prev_orig
                    && let Some(prev_slot) = cfg.agent_10_pressure_timer.timer_slots.get(prev_idx)
                {
                    rt.submit_control_request(
                        "Agent Ô 10 (Slot Rollover)",
                        format!(
                            "Sang khung giờ mới → Khôi phục Ô 10 `Timer: {}` về giá trị gốc {:.1} bar",
                            prev_slot.label, orig_bar
                        ),
                        ControlCommand::SetTimerSlotSv {
                            slot_index: prev_idx,
                            slot_label: prev_slot.label.clone(),
                            target_bar: orig_bar,
                            is_restore: true,
                        },
                    )
                    .await;
                }
            }
            last_timer_slot = Some(cur_slot_idx);
        }

        // 2. Agent Ô 11 3-Shift Raw Pump Rotation (3,1 -> 1,2 -> 2,3)
        if cfg.agent_11_raw_pump_scheduler.enabled
            && rt.is_agent_enabled("agent_09_pump1_control")
            && let Some((shift_idx, shift)) =
                cfg.agent_11_raw_pump_scheduler.find_shift_for_minute(now_min)
        {
            if let Some(prev_shift) = last_pump_shift
                && prev_shift != shift_idx
            {
                let label = format!("{}-{}", shift.start, shift.end);
                rt.submit_control_request(
                    "Agent Ô 11 (Lịch đổi ca bơm cấp 1)",
                    format!(
                        "Đến ca `{label}` (cặp P010{}, P010{}): Tắt P010{} -> Bật P010{} + check FM21 > {:.0} m³/h",
                        shift.pumps[0],
                        shift.pumps[1],
                        shift.transition_off,
                        shift.transition_on,
                        cfg.agent_11_raw_pump_scheduler.min_flow_verify_m3h
                    ),
                    ControlCommand::RotatePumpShift {
                        shift_label: label,
                        turn_off_pump: shift.transition_off,
                        turn_on_pump: shift.transition_on,
                    },
                )
                .await;
            }
            last_pump_shift = Some(shift_idx);
        }
    }
}

