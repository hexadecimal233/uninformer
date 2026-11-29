//! Core data types shared by the sampler, platform crates and UI.
//!
//! Values that may be unavailable because of privilege, hardware or API
//! failure are represented explicitly. The UI never turns them into zeroes.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcessKey {
    pub pid: u32,
    /// Start time in seconds since the epoch. Distinguishes PID reuse.
    pub start: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldState<T> {
    Value(T),
    Unavailable(String),
}

impl<T> FieldState<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Unavailable(_) => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unavailable(reason) => Some(reason),
            Self::Value(_) => None,
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> FieldState<U> {
        match self {
            Self::Value(value) => FieldState::Value(f(value)),
            Self::Unavailable(reason) => FieldState::Unavailable(reason),
        }
    }
}

impl<T> From<Option<T>> for FieldState<T> {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(value) => Self::Value(value),
            None => Self::Unavailable("Unavailable".to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchInfo {
    /// `arm64`, `x86_64`, `i386`, `arm`, ...
    pub label: String,
    /// True when the process is running under a translation layer.
    pub translated: bool,
    /// Optional interpreter / note, e.g. `Rosetta`, `qemu-x86_64`.
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureInfo {
    pub signed: bool,
    pub identifier: Option<String>,
    pub team: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Idle,
    Running,
    Sleeping,
    Stopped,
    Zombie,
    Unknown,
}

impl ProcessState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Running => "Running",
            Self::Sleeping => "Sleeping",
            Self::Stopped => "Stopped",
            Self::Zombie => "Zombie",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcessRecord {
    pub key: ProcessKey,
    pub ppid: u32,
    pub name: String,
    pub exe: FieldState<String>,
    pub user: String,
    pub uid: u32,
    pub state: ProcessState,
    /// Percent of one CPU; may exceed 100 for multithreaded processes.
    pub cpu_percent: f32,
    /// Total CPU time in nanoseconds.
    pub cpu_time_ns: u64,
    pub memory_bytes: u64,
    pub threads: u32,
    pub disk_read_bps: f32,
    pub disk_write_bps: f32,
    pub signature: FieldState<SignatureInfo>,
    pub arch: FieldState<ArchInfo>,
    pub start_time_secs: u64,
}

impl ProcessRecord {
    pub fn cpu_label(&self) -> String {
        if self.cpu_percent < 0.05 && self.cpu_time_ns == 0 {
            "—".to_string()
        } else {
            format!("{:.1}%", self.cpu_percent)
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcessTable {
    pub generation: u64,
    pub sampled_at: Instant,
    pub sample_cost: Duration,
    pub rows: Vec<ProcessRecord>,
}

impl Default for ProcessTable {
    fn default() -> Self {
        Self {
            generation: 0,
            sampled_at: Instant::now(),
            sample_cost: Duration::ZERO,
            rows: Vec::new(),
        }
    }
}

impl ProcessTable {
    pub fn find(&self, key: ProcessKey) -> Option<&ProcessRecord> {
        self.rows.iter().find(|row| row.key == key)
    }

    pub fn process_count(&self) -> usize {
        self.rows.len()
    }

    pub fn thread_count(&self) -> u64 {
        self.rows.iter().map(|row| row.threads as u64).sum()
    }
}

#[derive(Clone, Debug, Default)]
pub struct SystemSample {
    pub cpu_percent: f32,
    pub per_core: Vec<f32>,
    pub cpu_brand: String,
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub uptime_secs: u64,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub gpu_name: Option<String>,
    pub gpu_percent: Option<f32>,
    pub gpu_mem_used: Option<u64>,
    pub gpu_mem_total: Option<u64>,
    pub battery_percent: Option<u8>,
    pub battery_charging: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct SystemSnapshot {
    pub generation: u64,
    pub sampled_at: Instant,
    pub sample: SystemSample,
}

impl Default for SystemSnapshot {
    fn default() -> Self {
        Self {
            generation: 0,
            sampled_at: Instant::now(),
            sample: SystemSample::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct HistoryData {
    pub cpu: Vec<f32>,
    pub mem: Vec<f32>,
    pub disk_read: Vec<f32>,
    pub disk_write: Vec<f32>,
    pub net_rx: Vec<f32>,
    pub net_tx: Vec<f32>,
}

#[derive(Clone, Debug)]
pub struct CapabilitySet {
    pub helper_installed: bool,
    pub helper_detail: String,
    pub gpu: bool,
    pub battery: bool,
    pub translation_detection: bool,
    pub notes: Vec<String>,
}

impl Default for CapabilitySet {
    fn default() -> Self {
        Self {
            helper_installed: false,
            helper_detail: "Privileged helper not installed".to_string(),
            gpu: false,
            battery: false,
            translation_detection: true,
            notes: Vec::new(),
        }
    }
}

impl CapabilitySet {
    pub fn helper_label(&self) -> &'static str {
        if self.helper_installed {
            "helper active"
        } else {
            "limited mode"
        }
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", bytes)
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn format_rate(bytes_per_sec: f64) -> String {
    if bytes_per_sec <= 0.0 {
        "0 B/s".to_string()
    } else {
        format!("{}/s", format_bytes(bytes_per_sec as u64))
    }
}

pub fn format_percent(value: f32) -> String {
    format!("{value:.1}%")
}

pub fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

pub fn format_time_secs(secs: u64) -> String {
    // Deliberately simple and locale-independent; the UI only needs a stable
    // compact timestamp for process start times.
    if secs == 0 {
        return "—".to_string();
    }
    let secs = secs % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}
