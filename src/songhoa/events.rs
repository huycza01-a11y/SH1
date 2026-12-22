use serde::{Deserialize, Serialize};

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
    Warn,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub timestamp: String,
    pub unix_sec: u64,
    pub simulated: bool,
    // Zone 1: 3 raw water pumps
    pub pump_p0101: PumpStatus,
    pub pump_p0102: PumpStatus,
    pub pump_p0103: PumpStatus,
    pub pump_runtime_sec: [u64; 3],
    // Zone 2: FM21 flow
    pub fm21_flow_m3h: Option<f64>,
    pub fm21_total_m3: Option<f64>,
    // Zone 3: pH51
    pub ph51: Option<f64>,
    pub ntu51: Option<f64>,
    // Zone 4: Phuoc Thuan camera (NoxPlayer / Tiandy)
    pub pt_flow_m3h: Option<f64>,
    pub pt_total_m3: Option<f64>,
    pub pt_pressure_bar: Option<f64>,
    pub pt_cam_timestamp: Option<String>,
    pub pt_cam_alive: bool,
    // Zone 5: Clo710
    pub clo710_mg_l: Option<f64>,
    // Zone 6: Station pressure
    pub ps7016_bar: Option<f64>,
    pub sv_bar: Option<f64>,
}

impl TelemetrySnapshot {
    pub fn running_pump_count(&self) -> usize {
        [self.pump_p0101, self.pump_p0102, self.pump_p0103]
            .into_iter()
            .filter(|s| *s == PumpStatus::Running)
            .count()
    }
}

impl Default for TelemetrySnapshot {
    fn default() -> Self {
        Self {
            timestamp: now_iso(),
            unix_sec: now_unix_sec(),
            simulated: true,
            pump_p0101: PumpStatus::Running,
            pump_p0102: PumpStatus::Stopped,
            pump_p0103: PumpStatus::Stopped,
            pump_runtime_sec: [3600, 0, 0],
            fm21_flow_m3h: Some(291.7),
            fm21_total_m3: Some(1_677_722.0),
            ph51: Some(7.4),
            ntu51: Some(0.46),
            pt_flow_m3h: Some(237.3),
            pt_total_m3: Some(8_744_473.1),
            pt_pressure_bar: Some(3.1),
            pt_cam_timestamp: Some(now_iso()),
            pt_cam_alive: true,
            clo710_mg_l: Some(0.60),
            ps7016_bar: Some(4.0),
            sv_bar: Some(4.0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertEvent {
    pub id: String,
    pub timestamp: String,
    pub zone: String,
    pub code: String,
    pub severity: AlertSeverity,
    pub message: String,
    pub notify_discord: bool,
    pub voice_call: bool,
    pub acknowledged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlCommand {
    SetPump {
        pump_index: u8, // 1, 2, or 3
        turn_on: bool,
    },
    SetSv {
        target_bar: f64,
    },
    SetTimerSlotSv {
        slot_index: usize,
        slot_label: String,
        target_bar: f64,
        is_restore: bool,
    },
    RotatePumpShift {
        shift_label: String,
        turn_off_pump: u8,
        turn_on_pump: u8,
    },
    LoginScada,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Pending,
    Approved,
    Executed,
    Rejected,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlProposal {
    pub id: String,
    pub created_at: String,
    pub source: String,
    pub reason: String,
    pub command: ControlCommand,
    pub status: ProposalStatus,
    pub result_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStatusCard {
    pub id: String,
    pub group: String,
    pub name: String,
    pub role: String,
    pub enabled: bool,
    pub state: String,
    pub last_activity: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventLogLine {
    pub timestamp: String,
    pub agent: String,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event_type", rename_all = "snake_case")]
pub enum BusEvent {
    TelemetryUpdated(TelemetrySnapshot),
    AlertRaised(AlertEvent),
    ControlProposed(ControlProposal),
    ControlExecuted(ControlProposal),
    Log(EventLogLine),
    KillSwitchActivated { actor: String },
    AlertsAcknowledged { actor: String },
}

pub fn now_unix_sec() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_iso() -> String {
    let secs = now_unix_sec();
    // Simple UTC ISO-like timestamp without pulling extra chrono dependency into DeskDive.
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}-{month:02}-{day:02} {h:02}:{m:02}:{s:02} UTC")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
