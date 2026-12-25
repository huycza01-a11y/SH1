use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SystemState {
    Active,
    ShutdownPending,
    Standby,
    Warmup,
}

impl Default for SystemState {
    fn default() -> Self {
        Self::Active
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PumpStatus {
    Running,
    Stopped,
    Alarm,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverity {
    Info,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub timestamp: String,
    pub unix_sec: u64,
    pub simulated: bool,
    pub system_state: SystemState,
    pub standby_remaining_sec: Option<u64>,

    // Ô 1: Bơm nước thô cấp 1
    pub pump_p0101: PumpStatus,
    pub pump_p0102: PumpStatus,
    pub pump_p0103: PumpStatus,
    pub pump_runtime_sec: [u64; 3],

    // Cụm bơm hóa chất PAC, Xút, Clorator
    pub chemical_pumps_all_stopped: bool,
    pub chemical_pumps_running: usize,

    // Ô 2: Lưu lượng cấp 1 (FM02) & Bể chứa 2000 m³
    pub fm02_flow_m3h: Option<f64>,
    pub fm02_total_m3: Option<f64>,
    pub total_in_today_m3: f64,
    pub tank_estimated_volume_m3: f64,
    pub tank_time_to_overflow_hours: Option<f64>,

    // Ô 3: pH & Độ đục nước sạch (pH51 / NTU51)
    pub ph51: Option<f64>,
    pub ntu51: Option<f64>,

    // Ô 4: Camera Hồ Cốc (NoxPlayer Tiandy)
    pub cam_pressure_bar: Option<f64>,
    pub cam_flow_m3h: Option<f64>,
    pub cam_alive: bool,
    pub cam_refresh_count: u64,

    // Ô 5: Clo dư nước sạch (Clo710)
    pub clo710_mg_l: Option<f64>,

    // Ô 6: Lưu lượng cấp 2 (FM710) & Cân đối
    pub fm710_flow_m3h: Option<f64>,
    pub fm710_total_m3: Option<f64>,
    pub total_out_today_m3: f64,
    pub flow_balance_m3h: f64,
    pub runtime_hours_today: f64,

    // Ô 7: Áp suất cấp 2 (PS7016 / SV)
    pub ps7016_bar: Option<f64>,
    pub sv_bar: Option<f64>,
    pub delta_p_bar: Option<f64>,

    // DeskDive HWND Window Tracking
    pub window_tracking: crate::songhoa::window_tracker::WindowTrackingInfo,
}

impl TelemetrySnapshot {
    pub fn running_stage1_pumps(&self) -> Vec<String> {
        let mut res = Vec::new();
        if self.pump_p0101 == PumpStatus::Running {
            res.push("P0101".into());
        }
        if self.pump_p0102 == PumpStatus::Running {
            res.push("P0102".into());
        }
        if self.pump_p0103 == PumpStatus::Running {
            res.push("P0103".into());
        }
        res
    }

    pub fn running_pump_count(&self) -> usize {
        self.running_stage1_pumps().len()
    }
}

impl Default for TelemetrySnapshot {
    fn default() -> Self {
        Self {
            timestamp: now_iso(),
            unix_sec: now_unix_sec(),
            simulated: false,
            system_state: SystemState::Active,
            standby_remaining_sec: None,
            pump_p0101: PumpStatus::Running,
            pump_p0102: PumpStatus::Running,
            pump_p0103: PumpStatus::Stopped,
            pump_runtime_sec: [3600 * 4, 3600 * 4, 3600 * 2],
            chemical_pumps_all_stopped: false,
            chemical_pumps_running: 4,
            fm02_flow_m3h: Some(298.6),
            fm02_total_m3: Some(677722.0),
            total_in_today_m3: 3580.0,
            tank_estimated_volume_m3: 1350.0,
            tank_time_to_overflow_hours: None,
            ph51: Some(10.4),
            ntu51: Some(0.42),
            cam_pressure_bar: Some(3.3),
            cam_flow_m3h: Some(246.2),
            cam_alive: true,
            cam_refresh_count: 0,
            clo710_mg_l: Some(0.50),
            fm710_flow_m3h: Some(306.9),
            fm710_total_m3: Some(1677722.0),
            total_out_today_m3: 3680.0,
            flow_balance_m3h: -8.3,
            runtime_hours_today: 12.0,
            ps7016_bar: Some(4.0),
            sv_bar: Some(4.0),
            delta_p_bar: Some(0.0),
            window_tracking: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertEvent {
    pub code: String,
    pub zone: String,
    pub message: String,
    pub severity: AlertSeverity,
    pub timestamp: String,
    pub acknowledged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roi_png: Option<Vec<u8>>,
    pub call_triggered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventLogLine {
    pub timestamp: String,
    pub agent: String,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCard {
    pub id: String,
    pub name: String,
    pub role: String,
    pub state: String, // "running" | "idle" | "standby" | "disabled" | "error"
    pub enabled: bool,
    pub last_activity: String,
    pub detail: String,
    pub group: String,
}

#[derive(Debug, Clone)]
pub enum BusEvent {
    TelemetryUpdated(TelemetrySnapshot),
    AlertRaised(AlertEvent),
    Log(EventLogLine),
    AlertsAcknowledged { actor: String },
    SystemStateChanged { from: SystemState, to: SystemState },
}

pub fn now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let vn = now + 7 * 3600;
    let sec = vn % 60;
    let min = (vn / 60) % 60;
    let hour = (vn / 3600) % 24;
    let days = vn / 86400;

    let mut year = 1970;
    let mut d = days;
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
        let days_in_year = if leap { 366 } else { 365 };
        if d < days_in_year {
            break;
        }
        d -= days_in_year;
        year += 1;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let month_days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 1;
    for &md in &month_days {
        if d < md {
            break;
        }
        d -= md;
        month += 1;
    }
    let day = d + 1;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}")
}

pub fn now_unix_sec() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
