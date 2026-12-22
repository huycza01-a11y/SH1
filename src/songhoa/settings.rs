use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperatingMode {
    Monitor,
    Hitl,
    Auto,
}

impl Default for OperatingMode {
    fn default() -> Self {
        Self::Hitl
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemSettings {
    pub name: String,
    pub mode: OperatingMode,
    pub poll_interval_sec: u64,
    pub scada_window_title: String,
    pub nox_window_title: String,
    pub kill_switch_hotkey: String,
    pub vision_provider: String, // "ollama" | "openai_compat" | "gemini"
    pub vision_endpoint: String,
    pub vision_api_key: String,
    pub vision_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone1PumpsAlertSettings {
    pub alert_on_unexpected_stop: bool,
    pub voice_call_on_unexpected_stop: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone2FlowAlertSettings {
    pub min_flow_1_pump: f64,
    pub min_flow_2_pumps: f64,
    pub min_flow_3_pumps: f64,
    pub nominal_flow_per_pump: f64,
    pub max_deviation_percent: f64,
    pub stagnant_totalizer_min: u64,
    pub debounce_sec: u64,
    pub notify_discord: bool,
    pub voice_call_discord: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone3PhAlertSettings {
    pub warn_min: f64,
    pub warn_max: f64,
    pub critical_min: f64,
    pub critical_max: f64,
    pub max_delta_step: f64,
    pub delta_window_min: u64,
    pub max_lab_drift: f64,
    pub last_lab_ph: Option<f64>,
    pub debounce_sec: u64,
    pub notify_discord: bool,
    pub voice_call_discord: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone4PhuocThuanSettings {
    pub warn_pressure_bar: f64,
    pub trigger_adjust_pressure_bar: f64,
    pub auto_adjust_via_zone8: bool,
    pub confirm_duration_sec: u64,
    pub cam_freeze_timeout_sec: u64,
    pub notify_discord: bool,
    pub voice_call_discord: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone5CloAlertSettings {
    pub warn_min_mg_l: f64,
    pub warn_max_mg_l: f64,
    pub critical_min_mg_l: f64,
    pub critical_max_mg_l: f64,
    pub rapid_drop_mg_l_per_5min: f64,
    pub debounce_sec: u64,
    pub notify_discord: bool,
    pub voice_call_discord: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone6StationPressureSettings {
    pub max_pv_sv_diff_bar: f64,
    pub diff_duration_min: u64,
    pub notify_discord: bool,
    pub voice_call_discord: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertSettings {
    pub zone1_pumps: Zone1PumpsAlertSettings,
    pub zone2_flow_fm21: Zone2FlowAlertSettings,
    pub zone3_ph51: Zone3PhAlertSettings,
    pub zone4_phuoc_thuan: Zone4PhuocThuanSettings,
    pub zone5_clo710: Zone5CloAlertSettings,
    pub zone6_station_pressure: Zone6StationPressureSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlSafetySettings {
    pub auto_login_zone7: bool,
    pub sv_hard_min_bar: f64,
    pub sv_hard_max_bar: f64,
    pub step_adjust_bar: f64,
    pub cooldown_sec: u64,
    pub human_mouse_override_pause_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscordSettings {
    pub bot_token: String,
    pub webhook_report_url: String,
    pub webhook_alert_url: String,
    pub webhook_control_url: String,
    pub report_channel_id: String,
    pub alert_channel_id: String,
    pub control_channel_id: String,
    pub voice_channel_id: String,
    pub oncall_role_id: String,
    pub report_interval_min: u64,
    pub voice_repeat_interval_sec: u64,
    pub tts_voice: String,
    pub voice_bridge_url: String,
}

/// `[x, y, width, height]` in source screen pixels.
pub type RoiRect = [u32; 4];
/// `[x, y]` point in source screen pixels.
pub type RoiPoint = [u32; 2];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone1PumpRois {
    pub p0101: RoiRect,
    pub p0102: RoiRect,
    pub p0103: RoiRect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionsRoiSettings {
    pub zone1_pumps: Zone1PumpRois,
    pub zone2_flow_raw_fm21: RoiRect,
    pub zone3_ph51: RoiRect,
    pub zone4_phuoc_thuan_cam: RoiRect,
    pub zone5_clo710: RoiRect,
    pub zone6_pressure_ps7016_sv: RoiRect,
    pub zone7_login_icon: RoiPoint,
    pub zone7_user_box: RoiPoint,
    pub zone7_pass_box: RoiPoint,
    pub zone7_ok_btn: RoiPoint,
    pub zone8_control_icon: RoiPoint,
    pub zone8_pump1_btn: RoiPoint,
    pub zone8_pump2_btn: RoiPoint,
    pub zone8_pump3_btn: RoiPoint,
    pub zone8_sv_input: RoiPoint,
    pub zone8_sv_confirm_btn: RoiPoint,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSecuritySettings {
    pub app_lock_enabled: bool,
    pub password_salt: String,
    pub password_hash: String,
    pub session_timeout_min: u64,
}

impl Default for AppSecuritySettings {
    fn default() -> Self {
        Self {
            app_lock_enabled: true,
            password_salt: String::new(),
            password_hash: String::new(),
            session_timeout_min: 60,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongHoaSettings {
    pub system: SystemSettings,
    pub alerts: AlertSettings,
    pub control_safety: ControlSafetySettings,
    pub discord: DiscordSettings,
    pub regions_roi: RegionsRoiSettings,
    #[serde(default = "default_enabled_agents")]
    pub enabled_agents: std::collections::BTreeMap<String, bool>,
    #[serde(default)]
    pub security: AppSecuritySettings,
}

pub fn default_enabled_agents() -> std::collections::BTreeMap<String, bool> {
    let ids = [
        "agent_01_pump1_monitor",
        "agent_02_flow_fm21",
        "agent_03_ph51",
        "agent_04_pt_camera",
        "agent_05_clo710",
        "agent_06_station_pressure",
        "agent_07_watchdog",
        "agent_08_auth_zone7",
        "agent_09_pump1_control",
        "agent_10_sv_control",
        "agent_11_discord_text",
        "agent_12_discord_voice",
    ];
    ids.into_iter().map(|id| (id.to_string(), true)).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub ok: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub timestamp: String,
    pub category: String,
    pub actor: String,
    pub summary: String,
    pub details: serde_json::Value,
}

impl Default for SongHoaSettings {
    fn default() -> Self {
        Self {
            system: SystemSettings {
                name: "SCADA_SONGHOA_AGENT".to_string(),
                mode: OperatingMode::Hitl,
                poll_interval_sec: 5,
                scada_window_title: "SCADA_SONGHOA".to_string(),
                nox_window_title: "NoxPlayer1".to_string(),
                kill_switch_hotkey: "ctrl+alt+pause".to_string(),
                vision_provider: "ollama".to_string(),
                vision_endpoint: "http://127.0.0.1:11434".to_string(),
                vision_api_key: String::new(),
                vision_model: "qwen2.5vl:7b".to_string(),
            },
            alerts: AlertSettings {
                zone1_pumps: Zone1PumpsAlertSettings {
                    alert_on_unexpected_stop: true,
                    voice_call_on_unexpected_stop: true,
                },
                zone2_flow_fm21: Zone2FlowAlertSettings {
                    min_flow_1_pump: 100.0,
                    min_flow_2_pumps: 200.0,
                    min_flow_3_pumps: 300.0,
                    nominal_flow_per_pump: 280.0,
                    max_deviation_percent: 20.0,
                    stagnant_totalizer_min: 10,
                    debounce_sec: 20,
                    notify_discord: true,
                    voice_call_discord: true,
                },
                zone3_ph51: Zone3PhAlertSettings {
                    warn_min: 6.7,
                    warn_max: 8.2,
                    critical_min: 6.5,
                    critical_max: 8.5,
                    max_delta_step: 0.5,
                    delta_window_min: 10,
                    max_lab_drift: 0.3,
                    last_lab_ph: None,
                    debounce_sec: 20,
                    notify_discord: true,
                    voice_call_discord: false,
                },
                zone4_phuoc_thuan: Zone4PhuocThuanSettings {
                    warn_pressure_bar: 3.3,
                    trigger_adjust_pressure_bar: 3.5,
                    auto_adjust_via_zone8: true,
                    confirm_duration_sec: 30,
                    cam_freeze_timeout_sec: 60,
                    notify_discord: true,
                    voice_call_discord: true,
                },
                zone5_clo710: Zone5CloAlertSettings {
                    warn_min_mg_l: 0.35,
                    warn_max_mg_l: 0.75,
                    critical_min_mg_l: 0.30,
                    critical_max_mg_l: 0.80,
                    rapid_drop_mg_l_per_5min: 0.15,
                    debounce_sec: 20,
                    notify_discord: true,
                    voice_call_discord: true,
                },
                zone6_station_pressure: Zone6StationPressureSettings {
                    max_pv_sv_diff_bar: 0.5,
                    diff_duration_min: 3,
                    notify_discord: true,
                    voice_call_discord: true,
                },
            },
            control_safety: ControlSafetySettings {
                auto_login_zone7: true,
                sv_hard_min_bar: 2.5,
                sv_hard_max_bar: 4.5,
                step_adjust_bar: 0.1,
                cooldown_sec: 240,
                human_mouse_override_pause_sec: 60,
            },
            discord: DiscordSettings {
                bot_token: String::new(),
                webhook_report_url: String::new(),
                webhook_alert_url: String::new(),
                webhook_control_url: String::new(),
                report_channel_id: String::new(),
                alert_channel_id: String::new(),
                control_channel_id: String::new(),
                voice_channel_id: String::new(),
                oncall_role_id: String::new(),
                report_interval_min: 30,
                voice_repeat_interval_sec: 45,
                tts_voice: "vi-VN-HoaiMyNeural".to_string(),
                voice_bridge_url: "http://127.0.0.1:7861".to_string(),
            },
            regions_roi: RegionsRoiSettings {
                // Default relative coordinates mapped to 1920x1080 reference layout;
                // operators calibrate directly in Tab 6 using mouse drag.
                zone1_pumps: Zone1PumpRois {
                    p0101: [375, 575, 42, 62],
                    p0102: [418, 575, 42, 62],
                    p0103: [460, 575, 42, 62],
                },
                zone2_flow_raw_fm21: [512, 425, 76, 48],
                zone3_ph51: [722, 718, 96, 32],
                zone4_phuoc_thuan_cam: [1100, 280, 530, 350],
                zone5_clo710: [1445, 750, 92, 32],
                zone6_pressure_ps7016_sv: [1525, 815, 118, 58],
                zone7_login_icon: [322, 955],
                zone7_user_box: [960, 480],
                zone7_pass_box: [960, 530],
                zone7_ok_btn: [960, 585],
                zone8_control_icon: [560, 955],
                zone8_pump1_btn: [620, 460],
                zone8_pump2_btn: [720, 460],
                zone8_pump3_btn: [820, 460],
                zone8_sv_input: [1080, 540],
                zone8_sv_confirm_btn: [1180, 540],
            },
            enabled_agents: default_enabled_agents(),
            security: AppSecuritySettings::default(),
        }
    }
}

impl SongHoaSettings {
    pub fn validate(&self) -> ValidationReport {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        if self.system.poll_interval_sec == 0 || self.system.poll_interval_sec > 300 {
            errors.push("Chu kỳ chụp màn hình (poll_interval_sec) phải từ 1 đến 300 giây.".into());
        }

        // Zone 2 Flow
        let z2 = &self.alerts.zone2_flow_fm21;
        if z2.min_flow_1_pump <= 0.0
            || z2.min_flow_2_pumps < z2.min_flow_1_pump
            || z2.min_flow_3_pumps < z2.min_flow_2_pumps
        {
            errors.push("Ngưỡng lưu lượng tối thiểu FM21 phải tăng dần (1 bơm <= 2 bơm <= 3 bơm) và > 0.".into());
        }

        // Zone 3 pH
        let z3 = &self.alerts.zone3_ph51;
        if z3.critical_min >= z3.warn_min
            || z3.warn_min >= z3.warn_max
            || z3.warn_max >= z3.critical_max
        {
            errors.push(
                "Ngưỡng pH51 không hợp lệ: yêu cầu critical_min < warn_min < warn_max < critical_max."
                    .into(),
            );
        }

        // Zone 4 Phuoc Thuan
        let z4 = &self.alerts.zone4_phuoc_thuan;
        if z4.warn_pressure_bar <= 0.0 || z4.warn_pressure_bar > z4.trigger_adjust_pressure_bar {
            errors.push(
                "Áp suất cảnh báo sớm Phước Thuận phải > 0 và <= ngưỡng kích hoạt hạ áp."
                    .into(),
            );
        }
        if !z4.notify_discord {
            warnings.push("Cảnh báo Discord cho Áp suất Trạm Phước Thuận đang bị tắt!".into());
        }

        // Zone 5 Clo
        let z5 = &self.alerts.zone5_clo710;
        if z5.critical_min_mg_l >= z5.warn_min_mg_l
            || z5.warn_min_mg_l >= z5.warn_max_mg_l
            || z5.warn_max_mg_l >= z5.critical_max_mg_l
        {
            errors.push(
                "Ngưỡng Clo710 không hợp lệ: yêu cầu critical_min < warn_min < warn_max < critical_max."
                    .into(),
            );
        }
        if !z5.notify_discord || !z5.voice_call_discord {
            warnings.push("Cảnh báo hoặc gọi thoại khẩn cấp cho Clo dư (Clo710) đang bị tắt!".into());
        }

        // Control Safety Hard Limits
        let cs = &self.control_safety;
        if cs.sv_hard_min_bar < 1.0 || cs.sv_hard_min_bar >= cs.sv_hard_max_bar {
            errors.push("Giới hạn cứng SV_min phải >= 1.0 bar và nhỏ hơn SV_max.".into());
        }
        if cs.sv_hard_max_bar > 8.0 {
            errors.push("Giới hạn cứng SV_max vượt quá mức an toàn 8.0 bar.".into());
        }
        if cs.step_adjust_bar <= 0.0 || cs.step_adjust_bar > 0.5 {
            errors.push("Bước chỉnh áp suất ΔSV phải nằm trong khoảng (0, 0.5] bar.".into());
        }
        if cs.cooldown_sec < 10 {
            warnings.push("Thời gian chờ ổn định (cooldown) dưới 10 giây có thể gây dao động áp suất.".into());
        }

        ValidationReport {
            ok: errors.is_empty(),
            errors,
            warnings,
        }
    }
}

pub struct SettingsStore {
    settings_path: PathBuf,
    audit_path: PathBuf,
}

impl SettingsStore {
    pub fn new(settings_path: impl AsRef<Path>) -> std::io::Result<Self> {
        let settings_path = settings_path.as_ref().to_path_buf();
        if let Some(parent) = settings_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let audit_path = settings_path.with_file_name("songhoa_audit.jsonl");
        Ok(Self {
            settings_path,
            audit_path,
        })
    }

    pub fn load(&self) -> std::io::Result<SongHoaSettings> {
        if !self.settings_path.exists() {
            let default = SongHoaSettings::default();
            self.save(&default)?;
            return Ok(default);
        }
        let raw = fs::read_to_string(&self.settings_path)?;
        match serde_json::from_str::<SongHoaSettings>(&raw) {
            Ok(cfg) => Ok(cfg),
            Err(_) => {
                let backup = self.settings_path.with_extension("json.bak");
                let _ = fs::copy(&self.settings_path, backup);
                let default = SongHoaSettings::default();
                self.save(&default)?;
                Ok(default)
            }
        }
    }

    pub fn save(&self, settings: &SongHoaSettings) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(settings)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = self.settings_path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.settings_path)?;
        Ok(())
    }

    pub fn append_audit(&self, record: &AuditRecord) -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.audit_path)?;
        let line = serde_json::to_string(record)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writeln!(file, "{line}")?;
        Ok(())
    }

    pub fn recent_audits(&self, limit: usize) -> Vec<AuditRecord> {
        let Ok(raw) = fs::read_to_string(&self.audit_path) else {
            return Vec::new();
        };
        let mut items: Vec<AuditRecord> = raw
            .lines()
            .filter_map(|line| serde_json::from_str::<AuditRecord>(line).ok())
            .collect();
        if items.len() > limit {
            items = items.split_off(items.len() - limit);
        }
        items.reverse();
        items
    }

    pub fn settings_path(&self) -> &Path {
        &self.settings_path
    }
}
