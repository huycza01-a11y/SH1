use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub type RoiRect = [u32; 4];
pub type RoiPoint = [u32; 2];

fn default_true() -> bool {
    true
}
fn default_plant_name() -> String {
    "Nhà máy nước Sông Hỏa".to_string()
}
fn default_report_interval() -> u64 {
    60
}
fn default_alert_cooldown() -> u64 {
    15
}
fn default_poll_interval() -> u64 {
    2
}
fn default_scada_win() -> String {
    "UltraViewer".to_string()
}
fn default_nox_win() -> String {
    "NoxPlayer1".to_string()
}
fn default_vision_provider() -> String {
    "local".to_string()
}
fn default_vision_endpoint() -> String {
    "http://127.0.0.1:11434".to_string()
}
fn default_vision_model() -> String {
    "qwen2.5vl:7b".to_string()
}
fn default_confirm_minutes() -> u64 {
    15
}
fn default_warmup_minutes() -> u64 {
    3
}
fn default_stage1_pumps() -> Vec<String> {
    vec!["P0101".into(), "P0102".into(), "P0103".into()]
}
fn default_chemical_pumps() -> Vec<String> {
    vec![
        "P8054".into(),
        "P80511".into(),
        "P80519".into(),
        "P8064".into(),
        "P80611".into(),
        "P80619".into(),
        "P72240".into(),
        "P72250".into(),
    ]
}
fn default_grace_period() -> u64 {
    60
}
fn default_flow_loss_threshold() -> f64 {
    50.0
}
fn default_low_flow_threshold() -> f64 {
    200.0
}
fn default_debounce_3() -> u64 {
    3
}
fn default_tank_capacity() -> f64 {
    2000.0
}
fn default_initial_tank_volume() -> f64 {
    1200.0
}
fn default_overflow_warning_hours() -> f64 {
    1.5
}
fn default_ph_min() -> f64 {
    10.0
}
fn default_ph_max() -> f64 {
    10.8
}
fn default_pressure_max() -> f64 {
    3.5
}
fn default_max_refresh_retries() -> u64 {
    3
}
fn default_refresh_wait() -> u64 {
    8
}
fn default_clo_min() -> f64 {
    0.2
}
fn default_clo_max() -> f64 {
    0.8
}
fn default_notify_stop_before_full() -> u64 {
    60
}
fn default_max_deviation_bar() -> f64 {
    0.3
}
fn default_debounce_120() -> u64 {
    120
}

fn default_shifts() -> Vec<PumpShift> {
    vec![
        PumpShift {
            start: "03:00".into(),
            end: "10:00".into(),
            pumps: vec!["P0103".into(), "P0101".into()],
        },
        PumpShift {
            start: "10:00".into(),
            end: "17:00".into(),
            pumps: vec!["P0101".into(), "P0102".into()],
        },
        PumpShift {
            start: "17:00".into(),
            end: "03:00".into(),
            pumps: vec!["P0102".into(), "P0103".into()],
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemSettings {
    #[serde(default = "default_plant_name")]
    pub plant_name: String,
    pub discord_webhook_url: String,
    #[serde(default)]
    pub on_call_target: String,
    #[serde(default = "default_report_interval")]
    pub periodic_report_interval_minutes: u64,
    #[serde(default = "default_alert_cooldown")]
    pub alert_cooldown_minutes: u64,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_sec: u64,
    #[serde(default = "default_scada_win")]
    pub scada_window_title: String,
    #[serde(default = "default_nox_win")]
    pub nox_window_title: String,
    #[serde(default = "default_vision_provider")]
    pub vision_provider: String, // "local" | "ollama" | "openai_compat" | "gemini"
    #[serde(default = "default_vision_endpoint")]
    pub vision_endpoint: String,
    #[serde(default = "default_vision_model")]
    pub vision_model: String,
    #[serde(default)]
    pub vision_api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NightShutdownGuardConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_confirm_minutes")]
    pub confirm_minutes: u64,
    #[serde(default = "default_warmup_minutes")]
    pub warmup_minutes: u64,
    #[serde(default = "default_stage1_pumps")]
    pub stage1_pumps: Vec<String>,
    #[serde(default = "default_chemical_pumps")]
    pub chemical_pumps: Vec<String>,
    #[serde(default)]
    pub keep_zone4_pressure_alarm_in_standby: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PumpShift {
    pub start: String,
    pub end: String,
    pub pumps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent1Stage1PumpsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_grace_period")]
    pub grace_period_minutes: u64,
    #[serde(default = "default_shifts")]
    pub schedule: Vec<PumpShift>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent2Stage1FlowConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_low_flow_threshold")]
    pub low_flow_threshold_m3h: f64,
    #[serde(default = "default_flow_loss_threshold")]
    pub flow_loss_threshold_m3h: f64,
    #[serde(default = "default_debounce_3")]
    pub debounce_count: u64,
    #[serde(default = "default_true")]
    pub call_on_flow_loss: bool,
    #[serde(default = "default_tank_capacity")]
    pub tank_capacity_m3: f64,
    #[serde(default = "default_initial_tank_volume")]
    pub initial_tank_volume_m3: f64,
    #[serde(default = "default_overflow_warning_hours")]
    pub overflow_warning_hours: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent3CleanPhConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_ph_min")]
    pub ph_min: f64,
    #[serde(default = "default_ph_max")]
    pub ph_max: f64,
    #[serde(default = "default_debounce_3")]
    pub debounce_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent4CameraHoCocConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_pressure_max")]
    pub pressure_max_bar: f64,
    #[serde(default = "default_true")]
    pub call_on_high_pressure: bool,
    #[serde(default = "default_true")]
    pub auto_refresh_double_click: bool,
    #[serde(default)]
    pub refresh_button_roi_center: RoiPoint,
    #[serde(default = "default_max_refresh_retries")]
    pub max_refresh_retries: u64,
    #[serde(default = "default_refresh_wait")]
    pub refresh_wait_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent5CleanChlorineConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_clo_min")]
    pub clo_min_mgl: f64,
    #[serde(default = "default_clo_max")]
    pub clo_max_mgl: f64,
    #[serde(default = "default_debounce_3")]
    pub debounce_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent6Stage2FlowConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_tank_capacity")]
    pub tank_capacity_m3: f64,
    #[serde(default = "default_notify_stop_before_full")]
    pub notify_stop_pump_before_full_minutes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent7Stage2PressureConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_deviation_bar")]
    pub max_deviation_bar: f64,
    #[serde(default = "default_debounce_120")]
    pub debounce_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Zone1PumpRois {
    pub p0101: RoiRect,
    pub p0102: RoiRect,
    pub p0103: RoiRect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChemicalPumpRois {
    pub p8054: RoiRect,
    pub p80511: RoiRect,
    pub p80519: RoiRect,
    pub p8064: RoiRect,
    pub p80611: RoiRect,
    pub p80619: RoiRect,
    pub p72240: RoiRect,
    pub p72250: RoiRect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionsRoiSettings {
    pub stage1_pumps: Zone1PumpRois,
    pub chemical_pumps: ChemicalPumpRois,
    pub fm02_flow: RoiRect,
    pub ph51: RoiRect,
    pub camera_ho_coc: RoiRect,
    pub camera_refresh_button: RoiPoint,
    pub clo710: RoiRect,
    pub fm710_flow: RoiRect,
    pub ps7016_sv: RoiRect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongHoaSettings {
    pub system: SystemSettings,
    pub night_shutdown_guard: NightShutdownGuardConfig,
    pub agent_1_stage1_pumps: Agent1Stage1PumpsConfig,
    pub agent_2_stage1_flow: Agent2Stage1FlowConfig,
    pub agent_3_clean_ph: Agent3CleanPhConfig,
    pub agent_4_camera_ho_coc: Agent4CameraHoCocConfig,
    pub agent_5_clean_chlorine: Agent5CleanChlorineConfig,
    pub agent_6_stage2_flow: Agent6Stage2FlowConfig,
    pub agent_7_stage2_pressure: Agent7Stage2PressureConfig,
    pub regions_roi: RegionsRoiSettings,
    #[serde(default = "default_enabled_agents")]
    pub enabled_agents: std::collections::BTreeMap<String, bool>,
}

pub fn default_enabled_agents() -> std::collections::BTreeMap<String, bool> {
    let ids = [
        "supervisor_night_guard",
        "agent_01_stage1_pumps",
        "agent_02_stage1_flow",
        "agent_03_clean_ph",
        "agent_04_camera_ho_coc",
        "agent_05_clean_chlorine",
        "agent_06_stage2_flow",
        "agent_07_stage2_pressure",
    ];
    ids.into_iter().map(|id| (id.to_string(), true)).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub ok: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Default for SongHoaSettings {
    fn default() -> Self {
        Self {
            system: SystemSettings {
                plant_name: "Nhà máy nước Sông Hỏa".to_string(),
                discord_webhook_url: "https://discord.com/api/webhooks/1585532535704649888/ugfssc9skoH6wH7eElikex3ggHdfjZvf-8zLj9pQdshtw8SO5LwLXTN5ITHKewdZjeDG".to_string(),
                on_call_target: String::new(),
                periodic_report_interval_minutes: 60,
                alert_cooldown_minutes: 15,
                poll_interval_sec: 2,
                scada_window_title: "UltraViewer".to_string(),
                nox_window_title: "NoxPlayer1".to_string(),
                vision_provider: "local".to_string(),
                vision_endpoint: "http://127.0.0.1:11434".to_string(),
                vision_model: "qwen2.5vl:7b".to_string(),
                vision_api_key: String::new(),
            },
            night_shutdown_guard: NightShutdownGuardConfig {
                enabled: true,
                confirm_minutes: 15,
                warmup_minutes: 3,
                stage1_pumps: default_stage1_pumps(),
                chemical_pumps: default_chemical_pumps(),
                keep_zone4_pressure_alarm_in_standby: false,
            },
            agent_1_stage1_pumps: Agent1Stage1PumpsConfig {
                enabled: true,
                grace_period_minutes: 60,
                schedule: default_shifts(),
            },
            agent_2_stage1_flow: Agent2Stage1FlowConfig {
                enabled: true,
                low_flow_threshold_m3h: 200.0,
                flow_loss_threshold_m3h: 50.0,
                debounce_count: 3,
                call_on_flow_loss: true,
                tank_capacity_m3: 2000.0,
                initial_tank_volume_m3: 1200.0,
                overflow_warning_hours: 1.5,
            },
            agent_3_clean_ph: Agent3CleanPhConfig {
                enabled: true,
                ph_min: 10.0,
                ph_max: 10.8,
                debounce_count: 3,
            },
            agent_4_camera_ho_coc: Agent4CameraHoCocConfig {
                enabled: true,
                pressure_max_bar: 3.5,
                call_on_high_pressure: true,
                auto_refresh_double_click: true,
                refresh_button_roi_center: [960, 540],
                max_refresh_retries: 3,
                refresh_wait_seconds: 8,
            },
            agent_5_clean_chlorine: Agent5CleanChlorineConfig {
                enabled: true,
                clo_min_mgl: 0.2,
                clo_max_mgl: 0.8,
                debounce_count: 3,
            },
            agent_6_stage2_flow: Agent6Stage2FlowConfig {
                enabled: true,
                tank_capacity_m3: 2000.0,
                notify_stop_pump_before_full_minutes: 60,
            },
            agent_7_stage2_pressure: Agent7Stage2PressureConfig {
                enabled: true,
                max_deviation_bar: 0.3,
                debounce_seconds: 120,
            },
            regions_roi: RegionsRoiSettings {
                stage1_pumps: Zone1PumpRois {
                    p0101: [120, 240, 48, 48],
                    p0102: [175, 240, 48, 48],
                    p0103: [230, 240, 48, 48],
                },
                chemical_pumps: ChemicalPumpRois {
                    p8054: [80, 100, 32, 32],
                    p80511: [118, 100, 32, 32],
                    p80519: [156, 100, 32, 32],
                    p8064: [80, 140, 32, 32],
                    p80611: [118, 140, 32, 32],
                    p80619: [156, 140, 32, 32],
                    p72240: [80, 180, 32, 32],
                    p72250: [118, 180, 32, 32],
                },
                fm02_flow: [310, 240, 150, 56],
                ph51: [480, 240, 110, 56],
                camera_ho_coc: [1280, 180, 620, 480],
                camera_refresh_button: [1590, 420],
                clo710: [620, 240, 110, 56],
                fm710_flow: [760, 240, 150, 56],
                ps7016_sv: [940, 240, 160, 64],
            },
            enabled_agents: default_enabled_agents(),
        }
    }
}

impl SongHoaSettings {
    pub fn validate(&self) -> ValidationReport {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        if self.system.discord_webhook_url.trim().is_empty() {
            warnings.push("Chưa cài đặt Discord Webhook URL.".into());
        }
        if self.agent_3_clean_ph.ph_min >= self.agent_3_clean_ph.ph_max {
            errors.push("pH tối thiểu phải nhỏ hơn pH tối đa.".into());
        }
        if self.agent_5_clean_chlorine.clo_min_mgl >= self.agent_5_clean_chlorine.clo_max_mgl {
            errors.push("Clo tối thiểu phải nhỏ hơn Clo tối đa.".into());
        }
        if self.agent_2_stage1_flow.tank_capacity_m3 <= 0.0 {
            errors.push("Dung tích bể chứa 2000m³ phải lớn hơn 0.".into());
        }

        ValidationReport {
            ok: errors.is_empty(),
            errors,
            warnings,
        }
    }
}

pub fn vn_clock_now() -> (u32, u32, u32) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let vn_sec = now + 7 * 3600;
    let sec_in_day = vn_sec % 86400;
    let h = (sec_in_day / 3600) as u32;
    let m = ((sec_in_day % 3600) / 60) as u32;
    let now_min = h * 60 + m;
    (h, m, now_min)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub timestamp: String,
    pub actor: String,
    pub category: String,
    pub summary: String,
}

pub struct SettingsStore {
    path: PathBuf,
    audit_path: PathBuf,
}

impl SettingsStore {
    pub fn new(path: &Path) -> Result<Self, std::io::Error> {
        let audit_path = path.with_extension("audit.jsonl");
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            audit_path,
        })
    }

    pub fn load(&self) -> Result<SongHoaSettings, std::io::Error> {
        if !self.path.exists() {
            let def = SongHoaSettings::default();
            let _ = self.save(&def);
            return Ok(def);
        }
        let content = match fs::read_to_string(&self.path) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("Không thể đọc file cài đặt ({e}) — sử dụng cấu hình mặc định.");
                return Ok(SongHoaSettings::default());
            }
        };
        match serde_json::from_str::<SongHoaSettings>(&content) {
            Ok(s) => Ok(s),
            Err(e) => {
                tracing::warn!("Không thể đọc file cài đặt ({e}) — sử dụng cấu hình mặc định.");
                let def = SongHoaSettings::default();
                let _ = self.save(&def);
                Ok(def)
            }
        }
    }

    pub fn save(&self, s: &SongHoaSettings) -> Result<(), std::io::Error> {
        let tmp = self.path.with_extension("tmp");
        let content = serde_json::to_string_pretty(s)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, content)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn append_audit(&self, record: &AuditRecord) -> Result<(), std::io::Error> {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.audit_path)?;
        let line = serde_json::to_string(record)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writeln!(f, "{line}")?;
        Ok(())
    }

    pub fn read_recent_audits(&self, limit: usize) -> Result<Vec<AuditRecord>, std::io::Error> {
        if !self.audit_path.exists() {
            return Ok(Vec::new());
        }
        let content = fs::read_to_string(&self.audit_path)?;
        let mut list = Vec::new();
        for line in content.lines().rev() {
            if let Ok(rec) = serde_json::from_str::<AuditRecord>(line) {
                list.push(rec);
                if list.len() >= limit {
                    break;
                }
            }
        }
        Ok(list)
    }
}
