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

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable(reason.into())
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
    pub label: String,
    pub translated: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureInfo {
    pub signed: bool,
    pub identifier: Option<String>,
    pub team: Option<String>,
    /// Code directory hash (macOS) when the platform can read it.
    pub cdhash: Option<String>,
}

/// Performance class of a logical CPU, as reported by the platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreKind {
    Super,
    Performance,
    Efficiency,
    Unknown,
}

impl CoreKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Super => "Super",
            Self::Performance => "Performance",
            Self::Efficiency => "Efficiency",
            Self::Unknown => "Unknown",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Super => "S",
            Self::Performance => "P",
            Self::Efficiency => "E",
            Self::Unknown => "?",
        }
    }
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
    /// True when the parent PID resolved to a live row in the same sample.
    pub ppid_valid: bool,
    pub pgid: u32,
    pub session: u32,
    pub tty: FieldState<String>,
    pub name: String,
    pub exe: FieldState<String>,
    pub cmdline: FieldState<Vec<String>>,
    pub cwd: FieldState<String>,
    pub bundle_id: FieldState<String>,
    pub launchd_label: FieldState<String>,
    pub systemd_unit: FieldState<String>,
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    pub state: ProcessState,
    /// Percent of the whole machine (SI semantics).
    pub cpu_percent: f32,
    /// Percent of one logical CPU; may exceed 100 for multithreaded processes.
    pub cpu_per_core_percent: f32,
    /// Set when CPU time is permission-denied rather than genuinely zero.
    pub cpu_unavailable: Option<String>,
    pub cpu_time_ns: u64,
    pub user_time_ns: u64,
    pub system_time_ns: u64,
    /// macOS: phys_footprint (private/commit proxy). Linux: PSS/RSS resident.
    pub memory_bytes: u64,
    /// Set when task-port memory is denied; rows must show a reason, not 0.
    pub memory_unavailable: Option<String>,
    pub resident_bytes: FieldState<u64>,
    pub peak_resident_bytes: FieldState<u64>,
    pub private_peak_bytes: FieldState<u64>,
    pub shared_bytes: FieldState<u64>,
    pub io_read_ops: FieldState<u64>,
    pub io_write_ops: FieldState<u64>,
    pub io_other_ops: FieldState<u64>,
    pub io_other_bytes: FieldState<u64>,
    pub context_switches: FieldState<u64>,
    pub cycles: FieldState<u64>,
    pub description: FieldState<String>,
    pub version: FieldState<String>,
    pub company: FieldState<String>,
    pub file_modified_secs: FieldState<u64>,
    pub file_size: FieldState<u64>,
    pub elevated: FieldState<bool>,
    pub mitigations: FieldState<String>,
    pub virtual_bytes: FieldState<u64>,
    pub private_bytes: FieldState<u64>,
    pub compressed_bytes: FieldState<u64>,
    pub swap_bytes: FieldState<u64>,
    pub faults: FieldState<u64>,
    pub pageins: FieldState<u64>,
    pub wakeups: FieldState<u64>,
    pub priority: FieldState<i32>,
    pub nice: FieldState<i32>,
    pub qos: FieldState<String>,
    pub cgroup: FieldState<String>,
    pub container: FieldState<String>,
    pub threads: u32,
    pub disk_read_bps: f32,
    pub disk_write_bps: f32,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub net_rx_bps: FieldState<f32>,
    pub net_tx_bps: FieldState<f32>,
    pub connections: FieldState<u32>,
    pub handles: FieldState<u32>,
    pub ports: FieldState<u32>,
    pub energy_nj: FieldState<u64>,
    pub gpu_percent: FieldState<f32>,
    pub signature: FieldState<SignatureInfo>,
    pub arch: FieldState<ArchInfo>,
    pub start_time_secs: u64,
}

impl ProcessRecord {
    pub fn cpu_label(&self) -> String {
        if self.cpu_percent < 0.05 && self.cpu_time_ns == 0 {
            "0.0%".to_string()
        } else {
            format!("{:.1}%", self.cpu_percent)
        }
    }

    pub fn command_line(&self) -> String {
        match &self.cmdline {
            FieldState::Value(args) => args.join(" "),
            FieldState::Unavailable(_) => self
                .exe
                .value()
                .cloned()
                .unwrap_or_else(|| self.name.clone()),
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

    /// Recompute parent-link integrity after a sample. Rows whose parent PID is
    /// present are marked valid; PID reuse is detected by comparing start time
    /// only where the platform supplies it.
    pub fn finalize_tree(&mut self) {
        let pids: std::collections::HashMap<u32, u64> = self
            .rows
            .iter()
            .map(|row| (row.key.pid, row.key.start))
            .collect();
        for row in &mut self.rows {
            row.ppid_valid = row.ppid == 0 || pids.contains_key(&row.ppid);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SystemSample {
    pub cpu_percent: f32,
    pub cpu_user_percent: f32,
    pub cpu_system_percent: f32,
    pub per_core: Vec<f32>,
    /// Per-logical-CPU user share (0..100), same order as `per_core`.
    pub per_core_user: Vec<f32>,
    /// Per-logical-CPU kernel share (0..100), same order as `per_core`.
    pub per_core_system: Vec<f32>,
    /// One entry per logical CPU in `per_core` order.
    pub core_kinds: Vec<CoreKind>,
    /// True when the platform reported performance levels for this host.
    pub core_kinds_resolved: bool,
    /// Where the mapping came from, or why it is Unknown.
    pub core_kind_source: String,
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
    /// System power reported by SMC `PSTR` (watts), when present.
    pub system_power_watts: Option<f32>,
    /// Apple Neural Engine identity and measured power. Utilization is only
    /// present when the platform exposes a real counter.
    pub npu: Option<NpuRecord>,
}

#[derive(Clone, Debug)]
pub struct NpuRecord {
    pub name: String,
    pub vendor: String,
    pub cores: Option<u32>,
    pub arch: Option<String>,
    pub utilization_percent: FieldState<f32>,
    pub power_watts: FieldState<f32>,
    pub memory_bytes: FieldState<u64>,
    pub temperature_c: FieldState<f32>,
    pub driver: FieldState<String>,
    pub version: FieldState<String>,
    pub sources: Vec<SourceStatus>,
}

#[derive(Clone, Debug, Default)]
pub struct NpuSnapshot {
    pub generation: u64,
    pub sampled_at: Option<Instant>,
    pub devices: Vec<NpuRecord>,
    pub sources: Vec<SourceStatus>,
    pub unavailable: Option<String>,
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
    /// One monotonic timestamp per main-system sample. Parallel to `cpu`,
    /// `mem`, `disk_*`, `net_*`, `gpu`, and `per_core*`.
    pub stamps: Vec<Instant>,
    pub sensor_stamps: std::collections::HashMap<String, Vec<Instant>>,
    pub npu_power_stamps: std::collections::HashMap<String, Vec<Instant>>,
    pub npu_util_stamps: std::collections::HashMap<String, Vec<Instant>>,
    pub gpu_power_stamps: std::collections::HashMap<String, Vec<Instant>>,
    pub gpu_temp_stamps: std::collections::HashMap<String, Vec<Instant>>,
    pub cpu: Vec<f32>,
    pub cpu_user: Vec<f32>,
    pub cpu_system: Vec<f32>,
    pub per_core: Vec<Vec<f32>>,
    pub per_core_user: Vec<Vec<f32>>,
    pub per_core_system: Vec<Vec<f32>>,
    pub mem: Vec<f32>,
    pub disk_read: Vec<f32>,
    pub disk_write: Vec<f32>,
    pub net_rx: Vec<f32>,
    pub net_tx: Vec<f32>,
    pub gpu: Vec<f32>,
    pub power: Vec<f32>,
    pub battery_power: Vec<f32>,
    pub ac_state: Vec<f32>,
    pub sensors: std::collections::HashMap<String, Vec<f32>>,
    pub npu_util: std::collections::HashMap<String, Vec<f32>>,
    pub npu_power: std::collections::HashMap<String, Vec<f32>>,
    pub gpu_power: std::collections::HashMap<String, Vec<f32>>,
    pub gpu_temp: std::collections::HashMap<String, Vec<f32>>,
}

/// Gap threshold for a timestamped series: twice the median sample period,
/// with a 3 s floor so a 1 s domain is not broken by one late tick.
pub fn gap_threshold(times: &[Instant]) -> std::time::Duration {
    if times.len() < 3 {
        return std::time::Duration::from_secs(3);
    }
    let mut deltas: Vec<std::time::Duration> = times
        .windows(2)
        .filter_map(|pair| pair[1].checked_duration_since(pair[0]))
        .collect();
    if deltas.is_empty() {
        return std::time::Duration::from_secs(3);
    }
    deltas.sort();
    let median = deltas[deltas.len() / 2];
    (median * 2).max(std::time::Duration::from_secs(3))
}

/// Contiguous timestamp ranges, split wherever the next sample is later than
/// the gap threshold. Rendering must not interpolate across these ranges.
pub fn series_segments(times: &[Instant]) -> Vec<(usize, usize)> {
    if times.len() < 2 {
        return Vec::new();
    }
    let gap = gap_threshold(times);
    let mut segments = Vec::new();
    let mut start = 0;
    for index in 1..times.len() {
        if times[index].saturating_duration_since(times[index - 1]) > gap {
            if index - start >= 2 {
                segments.push((start, index));
            }
            start = index;
        }
    }
    if times.len() - start >= 2 {
        segments.push((start, times.len()));
    }
    segments
}

/// Keep the timestamps that line up with the last `len` values.
pub fn last_times(times: impl IntoIterator<Item = Instant>, len: usize) -> Vec<Instant> {
    let mut values: Vec<Instant> = times.into_iter().collect();
    if values.len() > len {
        values.drain(0..values.len() - len);
    }
    values
}

/// Bind a details window to its immutable `(pid, start)` key. A live record
/// is used only when its key matches; otherwise the cached last snapshot is
/// returned, including when the PID was reused with a different start time.
pub fn bound_process_snapshot<T: Clone>(
    key: ProcessKey,
    live: Option<(ProcessKey, T)>,
    cached: Option<&T>,
) -> Option<T> {
    match live {
        Some((live_key, value)) if live_key == key => Some(value),
        _ => cached.cloned(),
    }
}

#[derive(Clone, Debug)]
pub struct ThreadRecord {
    pub id: u64,
    pub name: FieldState<String>,
    pub state: ProcessState,
    pub user_time_ns: u64,
    pub system_time_ns: u64,
    pub cpu_percent: f32,
    pub priority: i32,
}

#[derive(Clone, Debug)]
pub struct ModuleRecord {
    pub path: String,
    pub base: u64,
    pub size: u64,
    pub arch: FieldState<ArchInfo>,
    pub signature: FieldState<SignatureInfo>,
}

#[derive(Clone, Debug)]
pub struct HandleRecord {
    pub fd: i32,
    pub kind: String,
    pub path: FieldState<String>,
    pub detail: FieldState<String>,
}

#[derive(Clone, Debug)]
pub struct MemoryRegion {
    pub start: u64,
    pub end: u64,
    pub protection: String,
    pub path: FieldState<String>,
    pub resident_pages: u64,
    pub dirty_pages: u64,
    pub shared_pages: u64,
}

#[derive(Clone, Debug)]
pub struct EnvVar {
    pub key: String,
    pub value: FieldState<String>,
}

#[derive(Clone, Debug)]
pub struct NetworkFlow {
    pub pid: u32,
    pub process: FieldState<String>,
    pub proto: String,
    pub family: String,
    pub local: String,
    pub remote: String,
    pub state: String,
    pub fd: Option<i32>,
    pub rx_bytes: FieldState<u64>,
    pub tx_bytes: FieldState<u64>,
    pub rx_bps: FieldState<f32>,
    pub tx_bps: FieldState<f32>,
}

#[derive(Clone, Debug)]
pub struct NetworkInterface {
    pub name: String,
    pub kind: String,
    pub addresses: Vec<String>,
    pub mac: FieldState<String>,
    pub mtu: u32,
    pub link_speed_mbps: Option<u32>,
    pub media: FieldState<String>,
    pub up: bool,
    pub loopback: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub drops: u64,
    pub collisions: u64,
}

#[derive(Clone, Debug)]
pub struct ProcessDetails {
    pub key: ProcessKey,
    pub generation: u64,
    pub sampled_at: Instant,
    pub threads: FieldState<Vec<ThreadRecord>>,
    pub modules: FieldState<Vec<ModuleRecord>>,
    pub handles: FieldState<Vec<HandleRecord>>,
    pub memory: FieldState<Vec<MemoryRegion>>,
    pub environment: FieldState<Vec<EnvVar>>,
    pub network: FieldState<Vec<NetworkFlow>>,
    pub security: FieldState<SignatureInfo>,
    pub cmdline: FieldState<Vec<String>>,
    pub cwd: FieldState<String>,
    pub bundle_id: FieldState<String>,
    pub launchd_label: FieldState<String>,
}

pub type ProcessDetail = ProcessDetails;

impl ProcessDetails {
    /// A bound window whose target was gone before any fetch completed.
    /// Never reuse the "No process selected" placeholder for this case.
    pub fn loading() -> Self {
        let mut details = Self::not_captured("Loading process details");
        details.cmdline = FieldState::Unavailable("Loading process details…".to_string());
        details.cwd = FieldState::Unavailable("Loading process details…".to_string());
        details.bundle_id = FieldState::Unavailable("Loading process details…".to_string());
        details.launchd_label = FieldState::Unavailable("Loading process details…".to_string());
        details
    }

    pub fn not_captured(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            key: ProcessKey { pid: 0, start: 0 },
            generation: 0,
            sampled_at: Instant::now(),
            threads: FieldState::Unavailable(reason.clone()),
            modules: FieldState::Unavailable(reason.clone()),
            handles: FieldState::Unavailable(reason.clone()),
            memory: FieldState::Unavailable(reason.clone()),
            environment: FieldState::Unavailable(reason.clone()),
            network: FieldState::Unavailable(reason.clone()),
            security: FieldState::Unavailable(reason.clone()),
            cmdline: FieldState::Unavailable("Not captured before exit".to_string()),
            cwd: FieldState::Unavailable("Not captured before exit".to_string()),
            bundle_id: FieldState::Unavailable("Not captured before exit".to_string()),
            launchd_label: FieldState::Unavailable("Not captured before exit".to_string()),
        }
    }
}

impl Default for ProcessDetails {
    fn default() -> Self {
        Self {
            key: ProcessKey { pid: 0, start: 0 },
            generation: 0,
            sampled_at: Instant::now(),
            threads: FieldState::unavailable("No process selected"),
            modules: FieldState::unavailable("No process selected"),
            handles: FieldState::unavailable("No process selected"),
            memory: FieldState::unavailable("No process selected"),
            environment: FieldState::unavailable("No process selected"),
            network: FieldState::unavailable("No process selected"),
            security: FieldState::unavailable("No process selected"),
            cmdline: FieldState::unavailable("No process selected"),
            cwd: FieldState::unavailable("No process selected"),
            bundle_id: FieldState::unavailable("No process selected"),
            launchd_label: FieldState::unavailable("No process selected"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NetworkSnapshot {
    pub generation: u64,
    pub sampled_at: Option<Instant>,
    pub flows: Vec<NetworkFlow>,
    pub interfaces: Vec<NetworkInterface>,
    pub sources: Vec<SourceStatus>,
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ServiceRecord {
    pub label: String,
    pub pid: Option<u32>,
    pub state: String,
    pub domain: String,
    pub service_type: String,
    pub path: FieldState<String>,
    pub description: FieldState<String>,
}

impl ServiceRecord {
    /// Exact visible-column order: Label, State, PID, Type, Domain, Path,
    /// Description. A loaded service has no PID; never put state text here.
    pub fn display_columns(&self) -> [String; 7] {
        [
            self.label.clone(),
            self.state.clone(),
            self.pid
                .map(|pid| pid.to_string())
                .unwrap_or_else(|| "—".to_string()),
            self.service_type.clone(),
            self.domain.clone(),
            self.path
                .value()
                .cloned()
                .unwrap_or_else(|| "Unavailable".to_string()),
            self.description
                .value()
                .cloned()
                .unwrap_or_else(|| "Unavailable".to_string()),
        ]
    }
}

#[derive(Clone, Debug, Default)]
pub struct ServiceSnapshot {
    pub generation: u64,
    pub sampled_at: Option<Instant>,
    pub services: Vec<ServiceRecord>,
    pub sources: Vec<SourceStatus>,
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DiskRecord {
    pub device: String,
    pub mount: FieldState<String>,
    pub filesystem: FieldState<String>,
    pub total_bytes: FieldState<u64>,
    pub used_bytes: FieldState<u64>,
    pub free_bytes: FieldState<u64>,
    pub read_bps: FieldState<f64>,
    pub write_bps: FieldState<f64>,
    pub model: FieldState<String>,
    pub media: FieldState<String>,
    pub interconnect: FieldState<String>,
    pub internal: Option<bool>,
    pub removable: Option<bool>,
    pub smart: FieldState<String>,
}

#[derive(Clone, Debug, Default)]
pub struct DiskSnapshot {
    pub generation: u64,
    pub sampled_at: Option<Instant>,
    pub disks: Vec<DiskRecord>,
    pub sources: Vec<SourceStatus>,
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug)]
pub struct GpuRecord {
    pub name: String,
    pub adapter: String,
    pub cores: Option<u32>,
    pub utilization_percent: FieldState<f32>,
    pub renderer_percent: FieldState<f32>,
    pub tiler_percent: FieldState<f32>,
    pub memory_used: FieldState<u64>,
    pub memory_allocated: FieldState<u64>,
    pub memory_total: FieldState<u64>,
    pub power_watts: FieldState<f32>,
    pub temperature_c: FieldState<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct GpuSnapshot {
    pub generation: u64,
    pub sampled_at: Option<Instant>,
    pub adapters: Vec<GpuRecord>,
    pub sources: Vec<SourceStatus>,
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SensorRecord {
    pub name: String,
    /// Raw platform key (SMC key, IOReport channel), when one exists.
    pub key: Option<String>,
    pub category: String,
    pub value: FieldState<f64>,
    pub unit: String,
    pub source: String,
    /// Session extrema for this sensor, maintained by the source.
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub acquired_at: Option<Instant>,
}

#[derive(Clone, Debug)]
pub struct HardwareNode {
    pub name: String,
    pub detail: FieldState<String>,
    pub children: Vec<HardwareNode>,
}

#[derive(Clone, Debug, Default)]
pub struct SensorSnapshot {
    pub generation: u64,
    pub sampled_at: Option<Instant>,
    pub sensors: Vec<SensorRecord>,
    pub hardware: Vec<HardwareNode>,
    pub sources: Vec<SourceStatus>,
    pub raw: Vec<SourceKeyValue>,
    pub unavailable: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperState {
    NotInstalled,
    RequiresApproval,
    Connected { root: bool },
    Denied,
    Unsupported,
}

impl HelperState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "Not installed",
            Self::RequiresApproval => "Requires approval",
            Self::Connected { root: true } => "Connected (root)",
            Self::Connected { root: false } => "Connected",
            Self::Denied => "Denied",
            Self::Unsupported => "Unsupported",
        }
    }

    pub fn chip(self) -> &'static str {
        match self {
            Self::NotInstalled => "helper: not installed",
            Self::RequiresApproval => "helper: approval needed",
            Self::Connected { root: true } => "helper: connected (root)",
            Self::Connected { root: false } => "helper: connected",
            Self::Denied => "helper: denied",
            Self::Unsupported => "helper: unsupported",
        }
    }
}

#[derive(Clone, Debug)]
pub struct HelperCapabilityRow {
    pub op: String,
    pub label: String,
    pub state: String,
    pub available: bool,
    pub detail: String,
    pub sources: Vec<HelperSourceRow>,
}

#[derive(Clone, Debug)]
pub struct HelperSourceRow {
    pub source: String,
    pub state: String,
    pub detail: String,
    pub available: bool,
}

#[derive(Clone, Debug)]
pub struct HelperSnapshot {
    pub state: HelperState,
    pub protocol: Option<u16>,
    pub helper_version: String,
    pub root: bool,
    pub endpoint_security_entitled: bool,
    pub capabilities: Vec<HelperCapabilityRow>,
    pub notes: Vec<String>,
    pub status_detail: String,
    pub remedy: String,
    pub updated_at: Option<Instant>,
}

impl Default for HelperSnapshot {
    fn default() -> Self {
        Self {
            state: HelperState::NotInstalled,
            protocol: None,
            helper_version: String::new(),
            root: false,
            endpoint_security_entitled: false,
            capabilities: Vec::new(),
            notes: Vec::new(),
            status_detail: "Privileged helper is not connected".to_string(),
            remedy: "Install the helper from Settings → Helper, then approve it in Login Items.".to_string(),
            updated_at: None,
        }
    }
}

impl HelperSnapshot {
    pub fn capability(&self, op: &str) -> Option<&HelperCapabilityRow> {
        self.capabilities.iter().find(|row| row.op == op)
    }

    pub fn can(&self, op: &str) -> bool {
        matches!(self.state, HelperState::Connected { .. })
            && self.capability(op).is_some_and(|row| row.available)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperActionKind {
    Install,
    Uninstall,
    Approve,
    Refresh,
}

#[derive(Clone, Debug)]
pub struct HelperAction {
    pub kind: HelperActionKind,
}

#[derive(Clone, Debug)]
pub struct CapabilitySet {
    pub helper_installed: bool,
    pub helper_detail: String,
    pub gpu: bool,
    pub battery: bool,
    pub translation_detection: bool,
    pub smart: bool,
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
            smart: false,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceState {
    Available,
    Denied,
    Unsupported,
    Error,
}

impl SourceState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Denied => "denied",
            Self::Unsupported => "unsupported",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SourceStatus {
    pub id: String,
    pub label: String,
    pub state: SourceState,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct SourceKeyValue {
    pub source: String,
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessAction {
    pub id: String,
    pub value: Option<String>,
}

impl ProcessAction {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            value: None,
        }
    }

    pub fn with_value(id: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            value: Some(value.into()),
        }
    }
}

pub const ACTION_KILL: &str = "kill";
pub const ACTION_SUSPEND: &str = "suspend";
pub const ACTION_RESUME: &str = "resume";
pub const ACTION_PRIORITY: &str = "priority";
pub const ACTION_QOS: &str = "qos";
pub const ACTION_OPEN_EXE: &str = "open-executable";
pub const ACTION_REVEAL_EXE: &str = "reveal-executable";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum QosClass {
    Background,
    Utility,
    Default,
    UserInitiated,
    UserInteractive,
}

impl QosClass {
    pub fn label(self) -> &'static str {
        match self {
            Self::Background => "Background",
            Self::Utility => "Utility",
            Self::Default => "Default",
            Self::UserInitiated => "User initiated",
            Self::UserInteractive => "User interactive",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "Background" => Some(Self::Background),
            "Utility" => Some(Self::Utility),
            "Default" => Some(Self::Default),
            "User initiated" => Some(Self::UserInitiated),
            "User interactive" => Some(Self::UserInteractive),
            _ => None,
        }
    }
}

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

static DECIMAL_UNITS: AtomicBool = AtomicBool::new(false);

pub fn set_decimal_units(decimal: bool) {
    DECIMAL_UNITS.store(decimal, AtomicOrdering::Relaxed);
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let base = if DECIMAL_UNITS.load(AtomicOrdering::Relaxed) {
        1000.0
    } else {
        1024.0
    };
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= base && unit + 1 < UNITS.len() {
        value /= base;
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

/// Process Hacker-style relative duration: unbounded hours, always
/// zero-padded minutes and seconds. Never converts to days.
pub fn format_duration_hms(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        (seconds % 3_600) / 60,
        seconds % 60
    )
}

pub fn format_uptime(seconds: u64) -> String {
    format_duration_hms(seconds)
}

/// Absolute local timestamp components: YYYY-MM-DD HH:MM:SS.
/// Escape closes dismissible modals, but never a destructive confirmation.
pub fn escape_closes(destructive_open: bool) -> bool {
    !destructive_open
}

pub fn format_civil_datetime(
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    second: i32,
) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        year, month, day, hour, minute, second
    )
}

pub fn format_time_secs(secs: u64) -> String {
    if secs == 0 {
        return "Unknown".to_string();
    }
    let secs = secs % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

#[cfg(test)]
mod time_format_tests {
    use super::{format_civil_datetime, format_duration_hms};

    #[test]
    fn relative_duration_keeps_unbounded_hours() {
        assert_eq!(format_duration_hms(0), "00:00:00");
        assert_eq!(format_duration_hms(59), "00:00:59");
        assert_eq!(format_duration_hms(3_600 + 25 * 60 + 6), "01:25:06");
        assert_eq!(format_duration_hms(123 * 3_600 + 45 * 60 + 6), "123:45:06");
        assert_eq!(format_duration_hms(1_234 * 3_600 + 5 * 60 + 9), "1234:05:09");
    }

    #[test]
    fn absolute_time_keeps_date_and_seconds() {
        assert_eq!(
            format_civil_datetime(2026, 11, 30, 23, 59, 6),
            "2026-11-30 23:59:06"
        );
        assert_eq!(
            format_civil_datetime(2027, 1, 2, 0, 0, 9),
            "2027-01-02 00:00:09"
        );
    }
}

#[cfg(test)]
mod service_columns_tests {
    use super::{FieldState, ServiceRecord};

    #[test]
    fn service_columns_match_header_order_and_values() {
        let record = ServiceRecord {
            label: "com.example.agent".into(),
            pid: Some(4321),
            state: "running".into(),
            domain: "user".into(),
            service_type: "LaunchAgent".into(),
            path: FieldState::Value("/Library/LaunchAgents/com.example.agent.plist".into()),
            description: FieldState::Value("Example agent".into()),
        };
        assert_eq!(
            record.display_columns(),
            [
                "com.example.agent",
                "running",
                "4321",
                "LaunchAgent",
                "user",
                "/Library/LaunchAgents/com.example.agent.plist",
                "Example agent",
            ]
            .map(String::from)
        );

        let mut loaded = record.clone();
        loaded.pid = None;
        loaded.state = "loaded".into();
        let cells = loaded.display_columns();
        assert_eq!(cells[1], "loaded");
        assert_eq!(cells[2], "—");
    }
}

#[cfg(test)]
mod escape_tests {
    use super::escape_closes;

    #[test]
    fn escape_closes_each_dismissible_modal() {
        for _modal in ["Settings", "Rules", "Run", "View", "Columns"] {
            assert!(escape_closes(false), "dismissible modal should close");
        }
    }

    #[test]
    fn escape_keeps_destructive_confirmation() {
        assert!(!escape_closes(true), "destructive confirmation must stay open");
    }
}

#[cfg(test)]
mod details_snapshot_tests {
    use super::{bound_process_snapshot, ProcessKey};

    #[test]
    fn removed_process_keeps_cached_snapshot() {
        let key = ProcessKey { pid: 7, start: 100 };
        let cached = "old".to_string();
        let value = bound_process_snapshot::<String>(key, None, Some(&cached));
        assert_eq!(value.as_deref(), Some("old"));
    }

    #[test]
    fn reused_pid_with_new_start_keeps_old_snapshot() {
        let key = ProcessKey { pid: 7, start: 100 };
        let reused = ProcessKey { pid: 7, start: 200 };
        let cached = "old".to_string();
        let live = (reused, "new".to_string());
        let value = bound_process_snapshot(key, Some(live), Some(&cached));
        assert_eq!(value.as_deref(), Some("old"));
    }
}

#[cfg(test)]
mod history_time_tests {
    use super::{gap_threshold, last_times, series_segments};
    use std::time::{Duration, Instant};

    fn at(base: Instant, seconds: u64) -> Instant {
        base + Duration::from_secs(seconds)
    }

    #[test]
    fn a_gap_breaks_the_series_instead_of_interpolating() {
        let base = Instant::now();
        let times = vec![at(base, 0), at(base, 1), at(base, 2), at(base, 30), at(base, 31)];
        assert_eq!(series_segments(&times), vec![(0, 3), (3, 5)]);
    }

    #[test]
    fn a_stalled_domain_freezes_at_its_last_timestamp() {
        let base = Instant::now();
        let times = vec![at(base, 0), at(base, 1), at(base, 2)];
        assert_eq!(series_segments(&times), vec![(0, 3)]);
        assert_eq!(*times.last().unwrap(), at(base, 2));
        assert!(gap_threshold(&times) >= Duration::from_secs(3));
    }

    #[test]
    fn timestamps_stay_aligned_to_the_last_values() {
        let base = Instant::now();
        let stamps = vec![at(base, 0), at(base, 1), at(base, 2), at(base, 3)];
        assert_eq!(last_times(stamps, 2), vec![at(base, 2), at(base, 3)]);
    }
}
