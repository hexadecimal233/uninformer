use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CStr;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Instant;

use uninformer_model::{
    ArchInfo, CapabilitySet, DiskRecord, DiskSnapshot, EnvVar, FieldState, GpuRecord, GpuSnapshot,
    HandleRecord, HardwareNode, MemoryRegion, ModuleRecord, NetworkFlow, NetworkInterface,
    CoreKind, NetworkSnapshot, NpuRecord, NpuSnapshot, ProcessAction, ProcessDetails, ProcessKey,
    ProcessRecord, ProcessState, SensorRecord, SensorSnapshot, ServiceRecord, ServiceSnapshot,
    SignatureInfo, SourceKeyValue, SourceState, SourceStatus, SystemSample, ThreadRecord,
    ACTION_KILL, ACTION_PRIORITY, ACTION_RESUME, ACTION_SUSPEND,
};
use uninformer_platform::{
    DiskSource, GpuSource, NetworkSource, NpuSource, Platform, ProcessSource, SensorSource,
    ServiceSource, SystemSource,
};

use crate::parsers::{
    classify_arch, machine_from_uname, parse_cmdline, parse_diskstats, parse_environ, parse_elf,
    parse_inet_diag, parse_loadavg, parse_maps, parse_meminfo, parse_net_dev, parse_stat,
    parse_status, parse_uptime, DiskStat, ElfInfo, MapEntry,
};

pub struct LinuxPlatform;

impl LinuxPlatform {
    pub fn new() -> Self {
        Self
    }

    /// Systemd unit operations exposed to the UI. There is no trait method in
    /// the platform boundary yet, so this is an inherent API.
    pub fn service_action(&self, label: &str, action: &str, value: Option<&str>) -> Result<(), String> {
        systemd_action(label, action, value, uninformer_ipc::ServiceScope::System)
    }

    pub fn systemd_available(&self) -> bool {
        systemd_connection(uninformer_ipc::ServiceScope::System).is_ok()
    }

    /// `GetUnit` + `GetAll` for one unit, exposed as raw key/values.
    pub fn systemd_unit_properties(&self, label: &str) -> Result<Vec<SourceKeyValue>, String> {
        systemd_unit_properties(label)
    }
}

impl Default for LinuxPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl Platform for LinuxPlatform {
    fn name(&self) -> &'static str {
        "Linux"
    }

    fn service_action(
        &self,
        action: uninformer_ipc::ServiceAction,
        name: &str,
        scope: uninformer_ipc::ServiceScope,
    ) -> Result<(), String> {
        let action = match action {
            uninformer_ipc::ServiceAction::Start => "start",
            uninformer_ipc::ServiceAction::Stop => "stop",
            uninformer_ipc::ServiceAction::Restart => "restart",
            uninformer_ipc::ServiceAction::Enable | uninformer_ipc::ServiceAction::Load => "enable",
            uninformer_ipc::ServiceAction::Disable | uninformer_ipc::ServiceAction::Unload => "disable",
        };
        systemd_action(name, action, None, scope)
    }

    fn capabilities(&self) -> CapabilitySet {
        let gpu = drm_cards().join(" ");
        let battery = power_supply_present();
        let smart = false;
        CapabilitySet {
            helper_installed: false,
            helper_detail: "Unprivileged procfs/sysfs/netlink/D-Bus only; privileged helper is not required for own-user data".to_string(),
            gpu: !gpu.is_empty(),
            battery,
            translation_detection: true,
            smart,
            notes: vec![
                if gpu.is_empty() {
                    "No DRM card found under /sys/class/drm; GPU utilization unavailable".to_string()
                } else {
                    format!("DRM adapters: {gpu}")
                },
                "SMART requires the privileged helper; per-disk state is reported as unavailable"
                    .to_string(),
                "Systemd services use zbus; non-systemd hosts fall back to /proc cgroups"
                    .to_string(),
            ],
        }
    }

    fn process_source(&self) -> Box<dyn ProcessSource> {
        Box::new(LinuxProcessSource::new())
    }

    fn system_source(&self) -> Box<dyn SystemSource> {
        Box::new(LinuxSystemSource::new())
    }

    fn process_details(&self, key: ProcessKey) -> ProcessDetails {
        collect_details(key)
    }

    fn process_action(&self, key: ProcessKey, action: ProcessAction) -> Result<(), String> {
        process_action(key, action)
    }

    fn network_source(&self) -> Box<dyn NetworkSource> {
        Box::new(LinuxNetworkSource::new())
    }

    fn service_source(&self) -> Box<dyn ServiceSource> {
        Box::new(LinuxServiceSource::new())
    }

    fn disk_source(&self) -> Box<dyn DiskSource> {
        Box::new(LinuxDiskSource::new())
    }

    fn gpu_source(&self) -> Box<dyn GpuSource> {
        Box::new(LinuxGpuSource::new())
    }

    fn sensor_source(&self) -> Box<dyn SensorSource> {
        Box::new(LinuxSensorSource::new())
    }

    fn npu_source(&self) -> Box<dyn NpuSource> {
        Box::new(LinuxNpuSource::new())
    }
}

// ── Process source ─────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
struct PrevProc {
    cpu_ticks: u64,
    read_bytes: u64,
    write_bytes: u64,
    at: Instant,
}

struct LinuxProcessSource {
    previous: HashMap<ProcessKey, PrevProc>,
    users: HashMap<u32, String>,
    tty_cache: HashMap<u32, String>,
    tty_refresh: Instant,
    clock_ticks: u64,
    logical_cpus: f64,
    host_machine: u16,
    host_machine_name: String,
    binfmt: Vec<BinfmtHandler>,
}

#[derive(Clone, Debug)]
struct BinfmtHandler {
    name: String,
    interpreter: String,
}

impl LinuxProcessSource {
    fn new() -> Self {
        let clock_ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        let (host_machine, host_machine_name) = host_machine();
        Self {
            previous: HashMap::new(),
            users: HashMap::new(),
            tty_cache: HashMap::new(),
            tty_refresh: Instant::now() - std::time::Duration::from_secs(60),
            clock_ticks,
            logical_cpus: unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as f64,
            host_machine,
            host_machine_name,
            binfmt: read_binfmt_handlers(),
        }
    }

    fn user(&mut self, uid: u32) -> String {
        if let Some(name) = self.users.get(&uid) {
            return name.clone();
        }
        let name = user_name(uid).unwrap_or_else(|| format!("uid {uid}"));
        self.users.insert(uid, name.clone());
        name
    }

    fn tty(&mut self, tty_nr: i32) -> FieldState<String> {
        if tty_nr <= 0 {
            return FieldState::Unavailable("No controlling terminal".to_string());
        }
        if self.tty_refresh.elapsed() >= std::time::Duration::from_secs(30) {
            self.tty_refresh = Instant::now();
            self.tty_cache = scan_dev_ttys();
        }
        let dev = tty_nr as u32;
        match self.tty_cache.get(&dev) {
            Some(name) => FieldState::Value(name.clone()),
            None => FieldState::Value(format!("dev {}", dev_t_label(dev))),
        }
    }

    fn snapshot(&mut self, now: Instant) -> Vec<ProcessRecord> {
        let mut rows = Vec::new();
        let mut next_previous = HashMap::new();
        let entries = match std::fs::read_dir("/proc") {
            Ok(entries) => entries,
            Err(_) => return rows,
        };
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            if pid <= 0 {
                continue;
            }
            let base = entry.path();
            let stat_text = match std::fs::read_to_string(base.join("stat")) {
                Ok(text) => text,
                Err(err) => {
                    rows.push(inaccessible_row(pid, &err));
                    continue;
                }
            };
            let Some(stat) = parse_stat(&stat_text) else {
                rows.push(inaccessible_row(pid, &std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unparseable /proc/<pid>/stat",
                )));
                continue;
            };
            let status_text = std::fs::read_to_string(base.join("status")).unwrap_or_default();
            let status = parse_status(&status_text);
            let key = ProcessKey {
                pid: stat.pid,
                start: stat.starttime,
            };
            let cpu_ticks = stat.utime.saturating_add(stat.stime);
            let (read_bytes, write_bytes, io_reason, io_syscr, io_syscw, io_cancelled) =
                read_proc_io(&base);
            let (cpu_percent, read_bps, write_bps) = if let Some(previous) = self.previous.get(&key) {
                let elapsed = now.duration_since(previous.at).as_secs_f64();
                if elapsed > 0.0 {
                    let cpu_delta = cpu_ticks.saturating_sub(previous.cpu_ticks) as f64
                        / self.clock_ticks as f64;
                    let per_core = (cpu_delta / elapsed * 100.0) as f32;
                    (
                        per_core / self.logical_cpus as f32,
                        (read_bytes.saturating_sub(previous.read_bytes) as f64 / elapsed) as f32,
                        (write_bytes.saturating_sub(previous.write_bytes) as f64 / elapsed) as f32,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                }
            } else {
                (0.0, 0.0, 0.0)
            };
            next_previous.insert(
                key,
                PrevProc {
                    cpu_ticks,
                    read_bytes,
                    write_bytes,
                    at: now,
                },
            );

            let memory = read_pss_or_rss(&base, status.vm_rss);
            let exe_path = std::fs::read_link(base.join("exe")).ok();
            let exe = match &exe_path {
                Some(path) => FieldState::Value(path.to_string_lossy().into_owned()),
                None => FieldState::Unavailable(exe_reason(pid)),
            };
            let cmdline_bytes = std::fs::read(base.join("cmdline")).unwrap_or_default();
            let cmdline = if cmdline_bytes.is_empty() {
                FieldState::Unavailable(
                    "cmdline is empty (kernel thread, zombie, or hidden)".to_string(),
                )
            } else {
                FieldState::Value(parse_cmdline(&cmdline_bytes))
            };
            let cgroup = read_cgroup_unit(&base);
            let container = read_container(&base);
            let private_bytes = read_private_bytes(&base);
            let cwd = match std::fs::read_link(base.join("cwd")) {
                Ok(path) => FieldState::Value(path.to_string_lossy().into_owned()),
                Err(_) => FieldState::Unavailable(cwd_reason(pid)),
            };
            let unit = cgroup.clone();
            let handles = count_fds(&base).map_or_else(
                || FieldState::Unavailable("File descriptor directory is not readable".to_string()),
                FieldState::Value,
            );
            let arch = classify_process(
                pid,
                exe_path.as_deref(),
                cmdline.value().map(Vec::as_slice).unwrap_or(&[]),
                self.host_machine,
                &self.host_machine_name,
                &self.binfmt,
            );
            rows.push(ProcessRecord {
                key,
                ppid: stat.ppid,
                ppid_valid: false,
                pgid: stat.pgrp,
                session: stat.session,
                tty: self.tty(stat.tty_nr),
                name: stat.name,
                exe,
                cmdline,
                cwd,
                bundle_id: FieldState::Unavailable("Linux has no application bundle identifier".to_string()),
                launchd_label: FieldState::Unavailable("launchd is macOS-only".to_string()),
                systemd_unit: unit,
                user: self.user(status.uid),
                uid: status.uid,
                gid: status.gid,
                state: linux_state(stat.state),
                cpu_percent,
                cpu_per_core_percent: cpu_percent * self.logical_cpus as f32,
                cpu_unavailable: None,
                cpu_time_ns: ticks_to_ns(cpu_ticks, self.clock_ticks),
                user_time_ns: ticks_to_ns(stat.utime, self.clock_ticks),
                system_time_ns: ticks_to_ns(stat.stime, self.clock_ticks),
                memory_bytes: memory,
                memory_unavailable: None,
                resident_bytes: FieldState::Value(memory),
                peak_resident_bytes: FieldState::Value(status.vm_hwm),
                private_peak_bytes: FieldState::Unavailable(
                    "VmPeak is virtual address space, not private peak memory".to_string(),
                ),
                shared_bytes: read_shared_bytes(&base),
                io_read_ops: FieldState::Value(io_syscr),
                io_write_ops: FieldState::Value(io_syscw),
                io_other_ops: FieldState::Unavailable(
                    "Linux has no third I/O operation class".to_string(),
                ),
                io_other_bytes: if io_cancelled > 0 {
                    FieldState::Value(io_cancelled)
                } else {
                    FieldState::Unavailable("No cancelled-write (other) bytes reported".to_string())
                },
                context_switches: FieldState::Value(
                    status
                        .voluntary_ctxt
                        .saturating_add(status.nonvoluntary_ctxt),
                ),
                cycles: FieldState::Unavailable(
                    "Per-process CPU cycles require perf_event (privileged)".to_string(),
                ),
                description: FieldState::Unavailable(
                    "Linux desktop Name/Comment requires parsing .desktop files".to_string(),
                ),
                version: FieldState::Unavailable(
                    "Package version is not available from procfs".to_string(),
                ),
                company: FieldState::Unavailable(
                    "Package maintainer is not available from procfs".to_string(),
                ),
                file_modified_secs: exe_path
                    .as_ref()
                    .and_then(|path| std::fs::metadata(path).ok())
                    .and_then(|meta| meta.modified().ok())
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| FieldState::Value(duration.as_secs()))
                    .unwrap_or_else(|| FieldState::Unavailable("Executable metadata is not readable".to_string())),
                file_size: exe_path
                    .as_ref()
                    .and_then(|path| std::fs::metadata(path).ok())
                    .map(|meta| FieldState::Value(meta.len()))
                    .unwrap_or_else(|| FieldState::Unavailable("Executable metadata is not readable".to_string())),
                elevated: FieldState::Value(status.uid == 0),
                mitigations: FieldState::Value(format!(
                    "seccomp={:?} no_new_privs={:?} cap_eff={:?}",
                    status.seccomp, status.no_new_privs, status.cap_eff
                )),
                virtual_bytes: FieldState::Value(stat.vsize),
                private_bytes,
                compressed_bytes: FieldState::Unavailable(
                    "Linux does not expose per-process compressed memory".to_string(),
                ),
                swap_bytes: FieldState::Value(status.vm_swap),
                faults: FieldState::Value(stat.minflt.saturating_add(stat.majflt)),
                pageins: FieldState::Unavailable(
                    "Per-process page-in counters are not exposed by procfs".to_string(),
                ),
                wakeups: FieldState::Unavailable(
                    "Per-process wakeup counts are not exposed by procfs".to_string(),
                ),
                priority: FieldState::Value(stat.priority),
                nice: FieldState::Value(stat.nice),
                qos: FieldState::Unavailable(
                    "Linux has no macOS-style QoS classes; use priority and nice".to_string(),
                ),
                cgroup,
                container,
                threads: stat.threads,
                disk_read_bps: read_bps,
                disk_write_bps: write_bps,
                io_read_bytes: read_bytes,
                io_write_bytes: write_bytes,
                net_rx_bps: FieldState::Unavailable(
                    "Per-process network bytes need eBPF or the privileged helper".to_string(),
                ),
                net_tx_bps: FieldState::Unavailable(
                    "Per-process network bytes need eBPF or the privileged helper".to_string(),
                ),
                connections: FieldState::Unavailable(
                    "Per-process connection counts require sock_diag inode mapping".to_string(),
                ),
                handles,
                ports: FieldState::Unavailable(
                    "Per-process port socket counts are provided by process details via sock_diag"
                        .to_string(),
                ),
                energy_nj: FieldState::Unavailable("RAPL energy is system-wide, not per-process".to_string()),
                gpu_percent: FieldState::Unavailable("Per-process GPU usage requires vendor APIs".to_string()),
                signature: FieldState::Unavailable(no_codesign_reason()),
                arch,
                start_time_secs: stat.starttime / self.clock_ticks,
            });
            let _ = io_reason;
        }
        self.previous = next_previous;
        rows
    }
}

impl ProcessSource for LinuxProcessSource {
    fn sample(&mut self, now: Instant) -> Vec<ProcessRecord> {
        self.snapshot(now)
    }
}

fn inaccessible_row(pid: i32, err: &std::io::Error) -> ProcessRecord {
    let reason = if err.kind() == std::io::ErrorKind::PermissionDenied {
        format!("/proc/{pid}/stat is not readable (hidepid or permission)")
    } else {
        format!("/proc/{pid}/stat is unavailable: {err}")
    };
    ProcessRecord {
        key: ProcessKey { pid: pid as u32, start: 0 },
        ppid: 0,
        ppid_valid: false,
        pgid: 0,
        session: 0,
        tty: FieldState::Unavailable(reason.clone()),
        name: format!("pid {pid}"),
        exe: FieldState::Unavailable(reason.clone()),
        cmdline: FieldState::Unavailable(reason.clone()),
        cwd: FieldState::Unavailable(reason.clone()),
        bundle_id: FieldState::Unavailable("Linux has no application bundle identifier".to_string()),
        launchd_label: FieldState::Unavailable("launchd is macOS-only".to_string()),
        systemd_unit: FieldState::Unavailable(reason.clone()),
        user: "unknown".to_string(),
        uid: 0,
        gid: 0,
        state: ProcessState::Unknown,
        cpu_percent: 0.0,
        cpu_per_core_percent: 0.0,
        cpu_unavailable: Some(reason.clone()),
        cpu_time_ns: 0,
        user_time_ns: 0,
        system_time_ns: 0,
        memory_bytes: 0,
        memory_unavailable: Some(err.to_string()),
        resident_bytes: FieldState::Unavailable(reason.clone()),
        peak_resident_bytes: FieldState::Unavailable(reason.clone()),
        private_peak_bytes: FieldState::Unavailable(reason.clone()),
        shared_bytes: FieldState::Unavailable(reason.clone()),
        io_read_ops: FieldState::Unavailable(reason.clone()),
        io_write_ops: FieldState::Unavailable(reason.clone()),
        io_other_ops: FieldState::Unavailable(reason.clone()),
        io_other_bytes: FieldState::Unavailable(reason.clone()),
        context_switches: FieldState::Unavailable(reason.clone()),
        cycles: FieldState::Unavailable(reason.clone()),
        description: FieldState::Unavailable(reason.clone()),
        version: FieldState::Unavailable(reason.clone()),
        company: FieldState::Unavailable(reason.clone()),
        file_modified_secs: FieldState::Unavailable(reason.clone()),
        file_size: FieldState::Unavailable(reason.clone()),
        elevated: FieldState::Unavailable(reason.clone()),
        mitigations: FieldState::Unavailable(reason.clone()),
        virtual_bytes: FieldState::Unavailable(reason.clone()),
        private_bytes: FieldState::Unavailable(reason.clone()),
        compressed_bytes: FieldState::Unavailable(reason.clone()),
        swap_bytes: FieldState::Unavailable(reason.clone()),
        faults: FieldState::Unavailable(reason.clone()),
        pageins: FieldState::Unavailable(reason.clone()),
        wakeups: FieldState::Unavailable(reason.clone()),
        priority: FieldState::Unavailable(reason.clone()),
        nice: FieldState::Unavailable(reason.clone()),
        qos: FieldState::Unavailable(reason.clone()),
        cgroup: FieldState::Unavailable(reason.clone()),
        container: FieldState::Unavailable(reason.clone()),
        threads: 0,
        disk_read_bps: 0.0,
        disk_write_bps: 0.0,
        io_read_bytes: 0,
        io_write_bytes: 0,
        net_rx_bps: FieldState::Unavailable(reason.clone()),
        net_tx_bps: FieldState::Unavailable(reason.clone()),
        connections: FieldState::Unavailable(reason.clone()),
        handles: FieldState::Unavailable(reason.clone()),
        ports: FieldState::Unavailable(reason.clone()),
        energy_nj: FieldState::Unavailable(reason.clone()),
        gpu_percent: FieldState::Unavailable(reason.clone()),
        signature: FieldState::Unavailable(no_codesign_reason()),
        arch: FieldState::Unavailable(reason),
        start_time_secs: 0,
    }
}

fn no_codesign_reason() -> String {
    "Linux has no system-wide code-signing database (use IMA/SELinux policy separately)"
        .to_string()
}

fn exe_reason(pid: i32) -> String {
    format!("/proc/{pid}/exe is not readable (hidepid, deleted executable, or permission)")
}

fn cwd_reason(pid: i32) -> String {
    format!("/proc/{pid}/cwd is not readable (permission or process exited)")
}

fn ticks_to_ns(ticks: u64, hz: u64) -> u64 {
    ticks.saturating_mul(1_000_000_000 / hz.max(1))
}

fn linux_state(state: char) -> ProcessState {
    match state {
        'R' => ProcessState::Running,
        'S' | 'D' => ProcessState::Sleeping,
        'T' | 't' => ProcessState::Stopped,
        'Z' => ProcessState::Zombie,
        'I' => ProcessState::Idle,
        _ => ProcessState::Unknown,
    }
}

fn read_proc_io(base: &Path) -> (u64, u64, Option<String>, u64, u64, u64) {
    let text = match std::fs::read_to_string(base.join("io")) {
        Ok(text) => text,
        Err(err) => return (0, 0, Some(format!("/proc io unavailable: {err}")), 0, 0, 0),
    };
    let value = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key).map(str::trim))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    (
        value("read_bytes:"),
        value("write_bytes:"),
        None,
        value("syscr:"),
        value("syscw:"),
        value("cancelled_write_bytes:"),
    )
}

fn read_pss_or_rss(base: &Path, rss: u64) -> u64 {
    let pss = std::fs::read_to_string(base.join("smaps_rollup"))
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("Pss:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
                .map(|kb| kb.saturating_mul(1024))
        });
    if let Some(pss) = pss {
        return pss;
    }
    if rss > 0 {
        return rss;
    }
    std::fs::read_to_string(base.join("statm"))
        .ok()
        .and_then(|text| {
            text.split_whitespace()
                .nth(1)
                .and_then(|pages| pages.parse::<u64>().ok())
                .map(|pages| pages.saturating_mul(page_size()))
        })
        .unwrap_or(0)
}

fn read_shared_bytes(base: &Path) -> FieldState<u64> {
    let Ok(text) = std::fs::read_to_string(base.join("smaps_rollup")) else {
        return FieldState::Unavailable("smaps_rollup is not readable".to_string());
    };
    let mut total = 0u64;
    for line in text.lines() {
        if line.starts_with("Shared_Clean:") || line.starts_with("Shared_Dirty:") {
            if let Some(kb) = line
                .split_whitespace()
                .nth(1)
                .and_then(|value| value.parse::<u64>().ok())
            {
                total = total.saturating_add(kb.saturating_mul(1024));
            }
        }
    }
    if total > 0 {
        FieldState::Value(total)
    } else {
        FieldState::Unavailable("No shared pages reported".to_string())
    }
}

fn read_private_bytes(base: &Path) -> FieldState<u64> {
    let Ok(text) = std::fs::read_to_string(base.join("smaps_rollup")) else {
        return FieldState::Unavailable(
            "smaps_rollup is not readable (hidepid or kernel without it)".to_string(),
        );
    };
    let mut total = 0u64;
    for line in text.lines() {
        if line.starts_with("Private_Clean:")
            || line.starts_with("Private_Dirty:")
            || line.starts_with("Private_Hugetlb:")
        {
            if let Some(kb) = line
                .split_whitespace()
                .nth(1)
                .and_then(|value| value.parse::<u64>().ok())
            {
                total = total.saturating_add(kb.saturating_mul(1024));
            }
        }
    }
    if total > 0 {
        FieldState::Value(total)
    } else {
        FieldState::Unavailable("Private memory is not reported by smaps_rollup".to_string())
    }
}

fn read_container(base: &Path) -> FieldState<String> {
    let Ok(text) = std::fs::read_to_string(base.join("cgroup")) else {
        return FieldState::Unavailable("cgroup membership is not readable".to_string());
    };
    for line in text.lines() {
        let Some(path) = line.split(':').nth(2) else {
            continue;
        };
        if !(path.contains("docker") || path.contains("kubepods") || path.contains("containerd")
            || path.contains("lxc") || path.contains("podman"))
        {
            continue;
        }
        let id = path
            .split('/')
            .rev()
            .find(|segment| {
                let segment = segment.trim_start_matches("docker-").trim_end_matches(".scope");
                segment.len() >= 12 && segment.chars().all(|c| c.is_ascii_hexdigit())
            })
            .map(|segment| {
                segment
                    .trim_start_matches("docker-")
                    .trim_end_matches(".scope")
                    .chars()
                    .take(12)
                    .collect::<String>()
            })
            .unwrap_or_else(|| path.to_string());
        return FieldState::Value(id);
    }
    FieldState::Unavailable("Process is not inside a container cgroup".to_string())
}

fn scan_dev_ttys() -> HashMap<u32, String> {
    use std::os::unix::fs::MetadataExt as _;
    let mut map = HashMap::new();
    let mut directories = vec![PathBuf::from("/dev")];
    if let Ok(entries) = std::fs::read_dir("/dev/pts") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Ok(metadata) = entry.metadata() {
                let rdev = metadata.rdev();
                if rdev != 0 && rdev <= u32::MAX as u64 {
                    map.insert(rdev as u32, format!("pts/{name}"));
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("tty") || name.starts_with("pts")) {
                continue;
            }
            if let Ok(metadata) = entry.metadata() {
                let rdev = metadata.rdev();
                if rdev != 0 && rdev <= u32::MAX as u64 {
                    map.entry(rdev as u32).or_insert(name);
                }
            }
        }
    }
    directories.clear();
    map
}

fn dev_t_label(dev: u32) -> String {
    let major = (dev >> 8) & 0xfff;
    let minor = (dev & 0xff) | ((dev >> 12) & 0xfff00);
    format!("{major}:{minor}")
}

/// Resolve CPU performance classes from the kernel's hybrid topology.
///
/// Prefers the x86 hybrid masks (`/sys/devices/cpu_core/cpus` and
/// `/sys/devices/cpu_atom/cpus`). Otherwise uses per-CPU `cpu_capacity`
/// (Arm big.LITTLE / capacity-aware scheduling), where the maximum capacity
/// group is Performance and lower capacities are Efficiency. When neither is
/// available every core stays Unknown; nothing is guessed.
fn read_core_kinds(count: usize) -> (Vec<CoreKind>, bool, String) {
    if count == 0 {
        return (Vec::new(), false, "No logical CPUs reported".to_string());
    }
    let mut kinds = vec![CoreKind::Unknown; count];
    let mut resolved = false;
    let mut apply_mask = |path: &str, kind: CoreKind, kinds: &mut [CoreKind], resolved: &mut bool| {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        for index in parse_cpu_mask(text.trim()) {
            if let Some(slot) = kinds.get_mut(index) {
                *slot = kind;
                *resolved = true;
            }
        }
        let _ = resolved;
    };
    apply_mask(
        "/sys/bus/event_source/devices/cpu_core/cpus",
        CoreKind::Performance,
        &mut kinds,
        &mut resolved,
    );
    apply_mask(
        "/sys/bus/event_source/devices/cpu_atom/cpus",
        CoreKind::Efficiency,
        &mut kinds,
        &mut resolved,
    );
    if resolved {
        return (kinds, true, "hybrid PMU cpu_core/cpu_atom masks".to_string());
    }
    let mut capacities = Vec::with_capacity(count);
    for index in 0..count {
        let capacity = std::fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{index}/cpu_capacity"
        ))
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok());
        capacities.push(capacity);
    }
    let known: Vec<u64> = capacities.iter().filter_map(|value| *value).collect();
    let Some(max) = known.iter().copied().max() else {
        return (
            kinds,
            false,
            "No hybrid PMU masks or cpu_capacity values".to_string(),
        );
    };
    let min = known.iter().copied().min().unwrap_or(max);
    if max == min {
        return (
            kinds,
            false,
            "All cores report equal capacity (no hybrid topology)".to_string(),
        );
    }
    for (index, capacity) in capacities.iter().enumerate() {
        if let Some(capacity) = capacity {
            kinds[index] = if *capacity == max {
                CoreKind::Performance
            } else {
                CoreKind::Efficiency
            };
            resolved = true;
        }
    }
    (
        kinds,
        resolved,
        "cpu_capacity groups (max = Performance, lower = Efficiency)".to_string(),
    )
}

/// Parse the kernel cpulist format: `0-3,8,10-11`.
fn parse_cpu_mask(text: &str) -> Vec<usize> {
    let mut cpus = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('-') {
            Some((start, end)) => {
                if let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) {
                    cpus.extend(start..=end);
                }
            }
            None => {
                if let Ok(index) = part.parse::<usize>() {
                    cpus.push(index);
                }
            }
        }
    }
    cpus
}

fn page_size() -> u64 {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64
}

fn count_fds(base: &Path) -> Option<u32> {
    std::fs::read_dir(base.join("fd"))
        .ok()
        .map(|entries| entries.flatten().count() as u32)
}

fn read_cgroup_unit(base: &Path) -> FieldState<String> {
    let text = match std::fs::read_to_string(base.join("cgroup")) {
        Ok(text) => text,
        Err(err) => return FieldState::Unavailable(format!("cgroup unavailable: {err}")),
    };
    let unit = text
        .lines()
        .filter_map(|line| line.split(':').nth(2))
        .flat_map(|path| path.split('/'))
        .find(|segment| segment.ends_with(".service") || segment.ends_with(".scope"))
        .map(str::to_string);
    match unit {
        Some(unit) => FieldState::Value(unit),
        None => FieldState::Unavailable("process is not inside a systemd unit path".to_string()),
    }
}

fn user_name(uid: u32) -> Option<String> {
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut buffer = vec![0 as libc::c_char; 4096];
        let mut result: *mut libc::passwd = ptr::null_mut();
        if libc::getpwuid_r(uid, &mut pwd, buffer.as_mut_ptr(), buffer.len(), &mut result) != 0
            || result.is_null()
        {
            return None;
        }
        let name = CStr::from_ptr(pwd.pw_name).to_string_lossy().into_owned();
        (!name.is_empty()).then_some(name)
    }
}

fn host_machine() -> (u16, String) {
    unsafe {
        let mut uts: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut uts) == 0 {
            let machine = CStr::from_ptr(uts.machine.as_ptr()).to_string_lossy().into_owned();
            return (machine_from_uname(&machine), machine);
        }
    }
    (0, std::env::consts::ARCH.to_string())
}

// ── Emulation classification ────────────────────────────────────────────────

fn read_binfmt_handlers() -> Vec<BinfmtHandler> {
    let dir = Path::new("/proc/sys/fs/binfmt_misc");
    let mut handlers = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return handlers;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "status" || name == "register" {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let interpreter = text
            .lines()
            .find_map(|line| line.strip_prefix("interpreter ").map(str::trim))
            .map(str::to_string);
        if let Some(interpreter) = interpreter {
            handlers.push(BinfmtHandler { name, interpreter });
        }
    }
    handlers
}

fn classify_process(
    pid: i32,
    exe: Option<&Path>,
    cmdline: &[String],
    host_machine: u16,
    _host_name: &str,
    binfmt: &[BinfmtHandler],
) -> FieldState<ArchInfo> {
    let exe_name = exe.and_then(|path| path.file_name()).map(|name| name.to_string_lossy().into_owned());
    let handler = binfmt.iter().find(|handler| {
        exe_name
            .as_deref()
            .is_some_and(|name| name == handler.name || name.contains(&handler.name))
            || exe
                .map(|path| path.to_string_lossy().contains(&handler.interpreter))
                .unwrap_or(false)
    });
    let guest_path = handler
        .and_then(|_| cmdline.iter().skip(1).find(|arg| !arg.starts_with('-')).map(PathBuf::from))
        .or_else(|| exe.map(Path::to_path_buf));
    let elf = guest_path.as_deref().and_then(read_elf);
    let Some(elf) = elf else {
        return FieldState::Unavailable(
            "ELF header/PT_INTERP is not readable for this process".to_string(),
        );
    };
    let personality = std::fs::read_to_string(format!("/proc/{pid}/personality"))
        .ok()
        .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
        .unwrap_or(0);
    let auxv_platform = read_auxv_platform(pid);
    let interpreter = handler.map(|handler| handler.interpreter.as_str());
    let classification = classify_arch(
        host_machine,
        &elf,
        exe_name.as_deref(),
        interpreter,
        personality,
        auxv_platform.as_deref(),
    );
    FieldState::Value(ArchInfo {
        label: classification.label,
        translated: classification.translated,
        detail: classification.detail,
    })
}

fn read_elf(path: &Path) -> Option<ElfInfo> {
    std::fs::read(path).ok().and_then(|data| parse_elf(&data))
}

fn read_auxv_platform(pid: i32) -> Option<String> {
    let data = std::fs::read(format!("/proc/{pid}/auxv")).ok()?;
    if data.len() < 16 {
        return None;
    }
    let mut offset = 0;
    while offset + 16 <= data.len() {
        let kind = u64::from_ne_bytes(data[offset..offset + 8].try_into().ok()?);
        let value = u64::from_ne_bytes(data[offset + 8..offset + 16].try_into().ok()?);
        if kind == 15 {
            let file = std::fs::File::open(format!("/proc/{pid}/mem")).ok()?;
            let mut bytes = Vec::new();
            let mut cursor = value;
            loop {
                let mut byte = [0u8; 1];
                if file.read_at(&mut byte, cursor).ok()? != 1 || byte[0] == 0 {
                    break;
                }
                bytes.push(byte[0]);
                cursor = cursor.saturating_add(1);
                if bytes.len() > 256 {
                    break;
                }
            }
            return String::from_utf8(bytes).ok();
        }
        offset += 16;
    }
    None
}

// ── System source ──────────────────────────────────────────────────────────

struct LinuxSystemSource {
    previous_cores: Vec<[u64; 4]>,
    previous_disk: Option<(u64, u64, Instant)>,
    previous_net: Option<(u64, u64, Instant)>,
}

impl LinuxSystemSource {
    fn new() -> Self {
        Self {
            previous_cores: Vec::new(),
            previous_disk: None,
            previous_net: None,
        }
    }
}

impl SystemSource for LinuxSystemSource {
    fn sample(&mut self) -> SystemSample {
        let now = Instant::now();
        let (cpu_percent, cpu_user_percent, cpu_system_percent, per_core, per_core_user, per_core_system, brand) =
            read_cpu(&mut self.previous_cores);
        let mem = parse_meminfo(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default());
        let (load1, load5, load15) =
            parse_loadavg(&std::fs::read_to_string("/proc/loadavg").unwrap_or_default());
        let uptime_secs = parse_uptime(&std::fs::read_to_string("/proc/uptime").unwrap_or_default()) as u64;
        let disk = parse_diskstats(&std::fs::read_to_string("/proc/diskstats").unwrap_or_default());
        let (disk_read, disk_write) = disk_totals(&disk);
        let (disk_read_bps, disk_write_bps) =
            rate_pair(&mut self.previous_disk, disk_read, disk_write, now);
        let net = parse_net_dev(&std::fs::read_to_string("/proc/net/dev").unwrap_or_default());
        let (net_rx, net_tx) = net_totals(&net);
        let (net_rx_bps, net_tx_bps) = rate_pair(&mut self.previous_net, net_rx, net_tx, now);
        let (gpu_name, gpu_percent, gpu_mem_used, gpu_mem_total) = read_gpu_primary();
        let battery = read_battery();
        let (core_kinds, core_kinds_resolved, core_kind_source) =
            read_core_kinds(per_core.len());
        SystemSample {
            cpu_percent,
            cpu_user_percent,
            cpu_system_percent,
            per_core,
            per_core_user,
            per_core_system,
            core_kinds,
            core_kinds_resolved,
            core_kind_source,
            cpu_brand: brand,
            mem_total: mem.total,
            mem_used: mem.total.saturating_sub(mem.available),
            swap_total: mem.swap_total,
            swap_used: mem.swap_total.saturating_sub(mem.swap_free),
            load1,
            load5,
            load15,
            uptime_secs,
            disk_read_bps,
            disk_write_bps,
            net_rx_bps,
            net_tx_bps,
            gpu_name,
            gpu_percent,
            gpu_mem_used,
            gpu_mem_total,
            battery_percent: battery.map(|b| b.0),
            battery_charging: battery.map(|b| b.1),
            system_power_watts: None,
            npu: None,
        }
    }
}

fn disk_totals(disks: &[DiskStat]) -> (u64, u64) {
    disks.iter().fold((0, 0), |(r, w), disk| {
        (
            r.saturating_add(disk.sectors_read.saturating_mul(512)),
            w.saturating_add(disk.sectors_written.saturating_mul(512)),
        )
    })
}

fn net_totals(interfaces: &[crate::parsers::NetDevStat]) -> (u64, u64) {
    interfaces.iter().fold((0, 0), |(rx, tx), interface| {
        if interface.name == "lo" {
            (rx, tx)
        } else {
            (
                rx.saturating_add(interface.rx_bytes),
                tx.saturating_add(interface.tx_bytes),
            )
        }
    })
}

fn rate_pair(
    previous: &mut Option<(u64, u64, Instant)>,
    first: u64,
    second: u64,
    now: Instant,
) -> (f64, f64) {
    let output = if let Some((old_first, old_second, at)) = previous {
        let elapsed = now.duration_since(*at).as_secs_f64();
        if elapsed > 0.0 {
            (
                first.saturating_sub(*old_first) as f64 / elapsed,
                second.saturating_sub(*old_second) as f64 / elapsed,
            )
        } else {
            (0.0, 0.0)
        }
    } else {
        (0.0, 0.0)
    };
    *previous = Some((first, second, now));
    output
}

fn read_cpu(previous: &mut Vec<[u64; 4]>) -> (f32, f32, f32, Vec<f32>, Vec<f32>, Vec<f32>, String) {
    let text = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let mut per_core = Vec::new();
    let mut per_core_user = Vec::new();
    let mut per_core_system = Vec::new();
    let mut current = Vec::new();
    let mut total_user = 0u64;
    let mut total_system = 0u64;
    let mut total_ticks = 0u64;
    for line in text
        .lines()
        .filter(|line| line.starts_with("cpu") && !line.starts_with("cpu "))
    {
        let values: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .take(4)
            .filter_map(|value| value.parse().ok())
            .collect();
        if values.len() < 4 {
            continue;
        }
        let ticks = [values[0], values[1], values[2], values[3]];
        let index = current.len();
        let percent = if let Some(old) = previous.get(index) {
            let deltas = [
                ticks[0].saturating_sub(old[0]),
                ticks[1].saturating_sub(old[1]),
                ticks[2].saturating_sub(old[2]),
                ticks[3].saturating_sub(old[3]),
            ];
            let total: u64 = deltas.iter().sum();
            total_user = total_user.saturating_add(deltas[0]);
            // Linux nice ticks are equivalent to macOS's nice bucket and are
            // reported as part of system time.
            total_system = total_system
                .saturating_add(deltas[1])
                .saturating_add(deltas[2]);
            total_ticks = total_ticks.saturating_add(total);
            if total > 0 {
                per_core_user.push((deltas[0] as f64 / total as f64 * 100.0) as f32);
                per_core_system.push(((deltas[1] + deltas[2]) as f64 / total as f64 * 100.0) as f32);
                ((total - deltas[3]) as f64 / total as f64 * 100.0) as f32
            } else {
                per_core_user.push(0.0);
                per_core_system.push(0.0);
                0.0
            }
        } else {
            0.0
        };
        if per_core_user.len() < per_core.len() + 1 {
            per_core_user.push(0.0);
            per_core_system.push(0.0);
        }
        per_core.push(percent);
        current.push(ticks);
    }
    *previous = current;
    let average = if per_core.is_empty() {
        0.0
    } else {
        per_core.iter().sum::<f32>() / per_core.len() as f32
    };
    let (user_percent, system_percent) = if total_ticks > 0 {
        (
            (total_user as f64 / total_ticks as f64 * 100.0) as f32,
            (total_system as f64 / total_ticks as f64 * 100.0) as f32,
        )
    } else {
        (0.0, 0.0)
    };
    let brand = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split(':').nth(1))
                .map(|value| value.trim().to_string())
        })
        .unwrap_or_default();
    (
        average,
        user_percent,
        system_percent,
        per_core,
        per_core_user,
        per_core_system,
        brand,
    )
}

// ── GPU / battery ──────────────────────────────────────────────────────────

fn drm_cards() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut cards: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.strip_prefix("card")
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| c.is_ascii_digit())
                && !name.contains('-')
        })
        .collect();
    cards.sort();
    cards
}

fn read_gpu_primary() -> (Option<String>, Option<f32>, Option<u64>, Option<u64>) {
    let Some(card) = drm_cards().into_iter().next() else {
        return (None, None, None, None);
    };
    let base = PathBuf::from("/sys/class/drm").join(&card).join("device");
    let name = std::fs::read_to_string(base.join("product_name"))
        .ok()
        .map(|v| v.trim().to_string())
        .or_else(|| {
            std::fs::read_to_string(base.join("uevent")).ok().and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("DRIVER=").map(str::to_string))
            })
        });
    let percent = std::fs::read_to_string(base.join("gpu_busy_percent"))
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok());
    let used = read_sys_u64(&base.join("mem_info_vram_used"));
    let total = read_sys_u64(&base.join("mem_info_vram_total"));
    (name, percent, used, total)
}

fn read_sys_u64(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_battery() -> Option<(u8, bool)> {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return None;
    };
    for entry in entries.flatten() {
        let base = entry.path();
        let Some(capacity) = read_sys_u64(&base.join("capacity")) else {
            continue;
        };
        let status = std::fs::read_to_string(base.join("status")).unwrap_or_default();
        return Some((
            capacity.min(100) as u8,
            status.trim().eq_ignore_ascii_case("Charging"),
        ));
    }
    None
}

fn power_supply_present() -> bool {
    std::fs::read_dir("/sys/class/power_supply")
        .map(|mut entries| entries.any(|entry| entry.is_ok()))
        .unwrap_or(false)
}

// ── Network source ─────────────────────────────────────────────────────────

struct LinuxNetworkSource {
    previous: HashMap<String, (u64, u64, Instant)>,
}

impl LinuxNetworkSource {
    fn new() -> Self {
        Self {
            previous: HashMap::new(),
        }
    }
}

impl NetworkSource for LinuxNetworkSource {
    fn sample(&mut self) -> NetworkSnapshot {
        let now = Instant::now();
        let mut sources = Vec::new();
        let interfaces = collect_interfaces(&mut self.previous, now, &mut sources);
        let (flows, flow_status) = collect_flows();
        sources.push(flow_status);
        let dns = read_resolv_conf();
        sources.push(SourceStatus {
            id: "dns".to_string(),
            label: "resolv.conf".to_string(),
            state: if dns.is_empty() { SourceState::Unsupported } else { SourceState::Available },
            detail: if dns.is_empty() {
                "/etc/resolv.conf has no nameserver entries".to_string()
            } else {
                format!("nameservers: {}", dns.join(", "))
            },
        });
        let routes = read_route_count();
        sources.push(SourceStatus {
            id: "routes".to_string(),
            label: "procfs routes".to_string(),
            state: if routes > 0 { SourceState::Available } else { SourceState::Unsupported },
            detail: format!("{routes} kernel routes from /proc/net/route"),
        });
        NetworkSnapshot {
            generation: 0,
            sampled_at: Some(now),
            flows,
            interfaces,
            sources,
            unavailable: None,
        }
    }
}

fn collect_interfaces(
    previous: &mut HashMap<String, (u64, u64, Instant)>,
    now: Instant,
    sources: &mut Vec<SourceStatus>,
) -> Vec<NetworkInterface> {
    let mut addresses: HashMap<String, Vec<String>> = HashMap::new();
    let mut flags: HashMap<String, u32> = HashMap::new();
    let mut list: *mut libc::ifaddrs = ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } == 0 {
        let mut current = list;
        while !current.is_null() {
            let entry = unsafe { &*current };
            let name = unsafe { CStr::from_ptr(entry.ifa_name) }
                .to_string_lossy()
                .into_owned();
            flags.insert(name.clone(), entry.ifa_flags);
            if let Some(address) = sockaddr_string(entry.ifa_addr) {
                addresses.entry(name).or_default().push(address);
            }
            current = entry.ifa_next;
        }
        unsafe { libc::freeifaddrs(list) };
        sources.push(SourceStatus {
            id: "getifaddrs".to_string(),
            label: "getifaddrs".to_string(),
            state: SourceState::Available,
            detail: "interface addresses enumerated".to_string(),
        });
    } else {
        sources.push(SourceStatus {
            id: "getifaddrs".to_string(),
            label: "getifaddrs".to_string(),
            state: SourceState::Error,
            detail: format!("getifaddrs failed: {}", std::io::Error::last_os_error()),
        });
    }

    let sys = Path::new("/sys/class/net");
    let Ok(entries) = std::fs::read_dir(sys) else {
        sources.push(SourceStatus {
            id: "sysfs-net".to_string(),
            label: "sysfs net".to_string(),
            state: SourceState::Unsupported,
            detail: "/sys/class/net is not available".to_string(),
        });
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let base = entry.path();
        let rx_bytes = read_sys_u64(&base.join("statistics/rx_bytes")).unwrap_or(0);
        let tx_bytes = read_sys_u64(&base.join("statistics/tx_bytes")).unwrap_or(0);
        let (rx_bps, tx_bps) = if let Some((old_rx, old_tx, at)) = previous.get(&name) {
            let elapsed = now.duration_since(*at).as_secs_f64();
            if elapsed > 0.0 {
                (
                    rx_bytes.saturating_sub(*old_rx) as f64 / elapsed,
                    tx_bytes.saturating_sub(*old_tx) as f64 / elapsed,
                )
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        previous.insert(name.clone(), (rx_bytes, tx_bytes, now));
        let if_flags = flags.get(&name).copied().unwrap_or(0);
        out.push(NetworkInterface {
            name: name.clone(),
            kind: if name == "lo" { "Loopback".to_string() } else if name.starts_with("wl") { "Wi-Fi".to_string() } else if name.starts_with("tun") || name.starts_with("tap") { "VPN / tunnel".to_string() } else { "Ethernet".to_string() },
            addresses: addresses.remove(&name).unwrap_or_default(),
            mac: FieldState::Unavailable("MAC address is not read from sysfs yet".to_string()),
            mtu: 0,
            link_speed_mbps: None,
            media: FieldState::Unavailable("Interface media is not read from sysfs yet".to_string()),
            rx_errors: 0,
            tx_errors: 0,
            drops: 0,
            collisions: 0,
            up: if_flags & libc::IFF_UP as u32 != 0,
            loopback: if_flags & libc::IFF_LOOPBACK as u32 != 0,
            rx_bytes,
            tx_bytes,
            rx_bps,
            tx_bps,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn sockaddr_string(addr: *const libc::sockaddr) -> Option<String> {
    if addr.is_null() {
        return None;
    }
    unsafe {
        match (*addr).sa_family as i32 {
            libc::AF_INET => {
                let addr = &*(addr as *const libc::sockaddr_in);
                Some(Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr)).to_string())
            }
            libc::AF_INET6 => {
                let addr = &*(addr as *const libc::sockaddr_in6);
                Some(Ipv6Addr::from(addr.sin6_addr.s6_addr).to_string())
            }
            _ => None,
        }
    }
}

fn read_resolv_conf() -> Vec<String> {
    std::fs::read_to_string("/etc/resolv.conf")
        .map(|text| {
            text.lines()
                .filter_map(|line| line.strip_prefix("nameserver ").map(str::trim))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn read_route_count() -> usize {
    std::fs::read_to_string("/proc/net/route")
        .map(|text| text.lines().skip(1).filter(|line| !line.trim().is_empty()).count())
        .unwrap_or(0)
}

const NETLINK_SOCK_DIAG: i32 = 4;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_DONE: u16 = 3;
const NLMSG_ERROR: u16 = 2;

#[repr(C)]
struct NlMsgHdr {
    len: u32,
    kind: u16,
    flags: u16,
    seq: u32,
    pid: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct InetDiagSockId {
    sport: u16,
    dport: u16,
    src: [u32; 4],
    dst: [u32; 4],
    if_: u32,
    cookie: [u32; 2],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct InetDiagReqV2 {
    family: u8,
    protocol: u8,
    ext: u8,
    pad: u8,
    states: u32,
    id: InetDiagSockId,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct UnixDiagReq {
    family: u8,
    protocol: u8,
    pad: u16,
    states: u32,
    ino: u32,
    show: u32,
    cookie: [u32; 2],
}

fn collect_flows() -> (Vec<NetworkFlow>, SourceStatus) {
    let mut flows = Vec::new();
    let inode_pid = socket_inode_map();
    let mut errors = Vec::new();
    for (protocol, name) in [(6u8, "tcp"), (17u8, "udp")] {
        for family in [libc::AF_INET as u8, libc::AF_INET6 as u8] {
            match sock_diag_inet(family, protocol) {
                Ok(bytes) => {
                    for flow in parse_inet_diag(&bytes) {
                        flows.push(flow_to_record(flow, name, &inode_pid));
                    }
                }
                Err(err) => errors.push(format!("{name}/{}: {err}", if family == 2 { "v4" } else { "v6" })),
            }
        }
    }
    match sock_diag_unix() {
        Ok(bytes) => {
            for flow in parse_unix_diag(&bytes) {
                flows.push(flow_to_record(flow, "unix", &inode_pid));
            }
        }
        Err(err) => errors.push(format!("unix: {err}")),
    }
    flows.sort_by(|a, b| {
        a.pid
            .cmp(&b.pid)
            .then_with(|| a.proto.cmp(&b.proto))
            .then_with(|| a.local.cmp(&b.local))
    });
    let status = if errors.is_empty() {
        SourceStatus {
            id: "sock_diag".to_string(),
            label: "sock_diag".to_string(),
            state: SourceState::Available,
            detail: format!("{} flows via INET_DIAG/UNIX_DIAG", flows.len()),
        }
    } else {
        SourceStatus {
            id: "sock_diag".to_string(),
            label: "sock_diag".to_string(),
            state: SourceState::Error,
            detail: errors.join("; "),
        }
    };
    (flows, status)
}

fn flow_to_record(flow: crate::parsers::DiagFlow, proto: &str, inode_pid: &HashMap<u64, u32>) -> NetworkFlow {
    let pid = inode_pid.get(&flow.inode).copied().unwrap_or(0);
    let process = if pid == 0 {
        FieldState::Unavailable("socket inode not present in readable /proc/<pid>/fd".to_string())
    } else {
        FieldState::Value(format!("pid {pid}"))
    };
    NetworkFlow {
        pid,
        process,
        proto: proto.to_string(),
        family: if flow.family == libc::AF_INET as u8 {
            "IPv4".to_string()
        } else if flow.family == libc::AF_INET6 as u8 {
            "IPv6".to_string()
        } else {
            "UNIX".to_string()
        },
        local: flow.local,
        remote: flow.remote,
        state: tcp_state(flow.state),
        fd: None,
        rx_bytes: FieldState::Unavailable("sock_diag does not expose byte counters".to_string()),
        tx_bytes: FieldState::Unavailable("sock_diag does not expose byte counters".to_string()),
        rx_bps: FieldState::Unavailable("sock_diag does not expose byte counters".to_string()),
        tx_bps: FieldState::Unavailable("sock_diag does not expose byte counters".to_string()),
    }
}

fn tcp_state(state: u8) -> String {
    match state {
        1 => "Established",
        2 => "SynSent",
        3 => "SynRecv",
        4 => "FinWait1",
        5 => "FinWait2",
        6 => "TimeWait",
        7 => "Close",
        8 => "CloseWait",
        9 => "LastAck",
        10 => "Listen",
        11 => "Closing",
        12 => "NewSynRecv",
        _ => "Unknown",
    }
    .to_string()
}

fn socket_inode_map() -> HashMap<u64, u32> {
    let mut map = HashMap::new();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return map;
    };
    for process in procs.flatten() {
        let Some(pid) = process.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let text = target.to_string_lossy();
            if let Some(inode) = text.strip_prefix("socket:[").and_then(|s| s.strip_suffix(']')) {
                if let Ok(inode) = inode.parse::<u64>() {
                    map.entry(inode).or_insert(pid);
                }
            }
        }
    }
    map
}

fn sock_diag_inet(family: u8, protocol: u8) -> Result<Vec<u8>, String> {
    let req = InetDiagReqV2 {
        family,
        protocol,
        ext: 0,
        pad: 0,
        states: u32::MAX,
        id: InetDiagSockId::default(),
    };
    sock_diag_request(family, &req)
}

fn sock_diag_unix() -> Result<Vec<u8>, String> {
    let req = UnixDiagReq {
        family: libc::AF_UNIX as u8,
        protocol: 0,
        pad: 0,
        states: u32::MAX,
        ino: 0,
        show: 0x3f,
        cookie: [0; 2],
    };
    sock_diag_request(libc::AF_UNIX as u8, &req)
}

fn sock_diag_request<T>(family: u8, request: &T) -> Result<Vec<u8>, String> {
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, NETLINK_SOCK_DIAG);
        if fd < 0 {
            return Err(format!("socket(NETLINK_SOCK_DIAG): {}", std::io::Error::last_os_error()));
        }
        let mut addr: libc::sockaddr_nl = std::mem::zeroed();
        addr.nl_family = libc::AF_NETLINK as u16;
        if libc::bind(fd, &addr as *const _ as *const libc::sockaddr, std::mem::size_of::<libc::sockaddr_nl>() as u32) < 0 {
            let err = std::io::Error::last_os_error();
            libc::close(fd);
            return Err(format!("bind(netlink): {err}"));
        }
        let payload = std::slice::from_raw_parts(request as *const T as *const u8, std::mem::size_of::<T>());
        let total = std::mem::size_of::<NlMsgHdr>() + payload.len();
        let mut message = vec![0u8; total];
        let header = NlMsgHdr {
            len: total as u32,
            kind: SOCK_DIAG_BY_FAMILY,
            flags: NLM_F_REQUEST | NLM_F_DUMP,
            seq: 1,
            pid: 0,
        };
        message[..std::mem::size_of::<NlMsgHdr>()].copy_from_slice(std::slice::from_raw_parts(
            &header as *const _ as *const u8,
            std::mem::size_of::<NlMsgHdr>(),
        ));
        message[std::mem::size_of::<NlMsgHdr>()..].copy_from_slice(payload);
        let sent = libc::send(fd, message.as_ptr() as *const libc::c_void, message.len(), 0);
        if sent < 0 {
            let err = std::io::Error::last_os_error();
            libc::close(fd);
            return Err(format!("send(netlink): {err}"));
        }
        let mut response = Vec::new();
        let mut buffer = vec![0u8; 65536];
        loop {
            let read = libc::recv(fd, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len(), 0);
            if read < 0 {
                let err = std::io::Error::last_os_error();
                libc::close(fd);
                return Err(format!("recv(netlink): {err}"));
            }
            let read = read as usize;
            response.extend_from_slice(&buffer[..read]);
            let mut offset = 0usize;
            let mut done = false;
            while offset + std::mem::size_of::<NlMsgHdr>() <= read {
                let header = &*(buffer.as_ptr().add(offset) as *const NlMsgHdr);
                let len = header.len as usize;
                if len < std::mem::size_of::<NlMsgHdr>() || offset + len > read {
                    break;
                }
                match header.kind {
                    NLMSG_DONE => done = true,
                    NLMSG_ERROR => {
                        libc::close(fd);
                        return Err("netlink returned NLMSG_ERROR (permission or unsupported family)".to_string());
                    }
                    _ => {}
                }
                offset += (len + 3) & !3;
            }
            if done {
                break;
            }
        }
        libc::close(fd);
        let _ = family;
        Ok(response)
    }
}

fn parse_unix_diag(bytes: &[u8]) -> Vec<crate::parsers::DiagFlow> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + std::mem::size_of::<NlMsgHdr>() <= bytes.len() {
        let header = unsafe { &*(bytes.as_ptr().add(offset) as *const NlMsgHdr) };
        let len = header.len as usize;
        if len < 16 || offset + len > bytes.len() {
            break;
        }
        if header.kind == NLMSG_DONE {
            break;
        }
        if header.kind == SOCK_DIAG_BY_FAMILY {
            let payload = &bytes[offset + 16..offset + len];
            if payload.len() >= 16 {
                let family = payload[0];
                let state = payload[2];
                let inode = u32::from_ne_bytes([payload[4], payload[5], payload[6], payload[7]]) as u64;
                let mut unix_path = None;
                let mut attr = 16usize;
                while attr + 4 <= payload.len() {
                    let attr_len = u16::from_ne_bytes([payload[attr], payload[attr + 1]]) as usize;
                    let attr_type = u16::from_ne_bytes([payload[attr + 2], payload[attr + 3]]);
                    if attr_len < 4 || attr + attr_len > payload.len() {
                        break;
                    }
                    if attr_type == 0 {
                        let data = &payload[attr + 4..attr + attr_len];
                        let text = data.split(|b| *b == 0).next().unwrap_or(data);
                        unix_path = Some(String::from_utf8_lossy(text).into_owned());
                    }
                    attr += (attr_len + 3) & !3;
                }
                out.push(crate::parsers::DiagFlow {
                    family,
                    protocol: 0,
                    state,
                    local: unix_path.clone().unwrap_or_else(|| format!("inode {inode}")),
                    remote: String::new(),
                    inode,
                    uid: 0,
                    unix_path,
                    fd: None,
                });
            }
        }
        offset += (len + 3) & !3;
    }
    out
}

// ── Systemd services ───────────────────────────────────────────────────────

fn systemd_connection(scope: uninformer_ipc::ServiceScope) -> Result<zbus::blocking::Connection, String> {
    let result = match scope {
        uninformer_ipc::ServiceScope::User => zbus::blocking::Connection::session(),
        uninformer_ipc::ServiceScope::System => zbus::blocking::Connection::system(),
    };
    result
        .map_err(|err| format!("systemd D-Bus unavailable: {err}"))
}

fn systemd_manager(scope: uninformer_ipc::ServiceScope) -> Result<zbus::blocking::Proxy<'static>, String> {
    let connection = systemd_connection(scope)?;
    zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .map_err(|err| format!("systemd manager proxy: {err}"))
}

type SystemdUnitTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    zbus::zvariant::OwnedObjectPath,
    u32,
    String,
    zbus::zvariant::OwnedObjectPath,
);

fn list_systemd_units() -> Result<Vec<ServiceRecord>, String> {
    let manager = systemd_manager(uninformer_ipc::ServiceScope::System)?;
    // Keep the connection alive for the proxy call; Proxy holds its own Arc.
    let units: Vec<SystemdUnitTuple> = manager
        .call("ListUnits", &())
        .map_err(|err| format!("ListUnits: {err}"))?;
    Ok(units
        .into_iter()
        .map(
            |(name, description, load, active, sub, following, object, job_id, job_type, _job_path)| {
                let mut state = format!("{load}/{active}/{sub}");
                if job_id != 0 {
                    state.push_str(&format!(" job={job_type}:{job_id}"));
                }
                if !following.is_empty() {
                    state.push_str(&format!(" follows {following}"));
                }
                ServiceRecord {
                    label: name,
                    pid: None,
                    state,
                    domain: "system".to_string(),
                    service_type: "systemd".to_string(),
                    path: FieldState::Value(object.as_str().to_string()),
                    description: FieldState::Value(description),
                }
            },
        )
        .collect())
}

fn systemd_unit_properties(label: &str) -> Result<Vec<SourceKeyValue>, String> {
    let connection = systemd_connection(uninformer_ipc::ServiceScope::System)?;
    let manager = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .map_err(|err| format!("systemd manager proxy: {err}"))?;
    let path: zbus::zvariant::OwnedObjectPath = manager
        .call("GetUnit", &(label,))
        .map_err(|err| format!("GetUnit({label}): {err}"))?;
    let unit = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.systemd1",
        path.as_str(),
        "org.freedesktop.systemd1.Unit",
    )
    .map_err(|err| format!("unit proxy: {err}"))?;
    let all: HashMap<String, zbus::zvariant::OwnedValue> =
        unit.call("GetAll", &("org.freedesktop.systemd1.Unit",))
            .map_err(|err| format!("GetAll({label}): {err}"))?;
    Ok(all
        .into_iter()
        .map(|(key, value)| SourceKeyValue {
            source: "systemd".to_string(),
            key,
            value: format!("{value:?}"),
        })
        .collect())
}

fn systemd_action(label: &str, action: &str, value: Option<&str>, scope: uninformer_ipc::ServiceScope) -> Result<(), String> {
    let manager = systemd_manager(scope)?;
    match action {
        "start" | "stop" | "restart" => {
            let method = match action {
                "start" => "StartUnit",
                "stop" => "StopUnit",
                _ => "RestartUnit",
            };
            let mode = value.unwrap_or("replace");
            let _: zbus::zvariant::OwnedObjectPath = manager
                .call(method, &(label, mode))
                .map_err(|err| format!("{method}({label}): {err}"))?;
            Ok(())
        }
        "enable" | "disable" => {
            if action == "enable" {
                let _: (bool, Vec<(String, String, String)>) = manager
                    .call("EnableUnitFiles", &(vec![label], false, true))
                    .map_err(|err| format!("EnableUnitFiles({label}): {err}"))?;
            } else {
                let _: Vec<(String, String, String)> = manager
                    .call("DisableUnitFiles", &(vec![label], false))
                    .map_err(|err| format!("DisableUnitFiles({label}): {err}"))?;
            }
            let _: zbus::zvariant::OwnedObjectPath = manager
                .call("Reload", &())
                .map_err(|err| format!("Reload after {action}: {err}"))?;
            Ok(())
        }
        other => Err(format!("unsupported systemd action: {other}")),
    }
}

struct LinuxServiceSource;

impl LinuxServiceSource {
    fn new() -> Self {
        Self
    }
}

impl ServiceSource for LinuxServiceSource {
    fn sample(&mut self) -> ServiceSnapshot {
        let mut sources = Vec::new();
        match list_systemd_units() {
            Ok(services) => {
                sources.push(SourceStatus {
                    id: "systemd".to_string(),
                    label: "systemd D-Bus".to_string(),
                    state: SourceState::Available,
                    detail: format!("{} units via ListUnits", services.len()),
                });
                ServiceSnapshot {
                    generation: 0,
                    sampled_at: Some(Instant::now()),
                    services,
                    sources,
                    unavailable: None,
                }
            }
            Err(err) => {
                sources.push(SourceStatus {
                    id: "systemd".to_string(),
                    label: "systemd D-Bus".to_string(),
                    state: SourceState::Unsupported,
                    detail: err.clone(),
                });
                let services = cgroup_services();
                if services.is_empty() {
                    ServiceSnapshot {
                        generation: 0,
                        sampled_at: Some(Instant::now()),
                        services,
                        sources,
                        unavailable: Some(err),
                    }
                } else {
                    sources.push(SourceStatus {
                        id: "cgroup".to_string(),
                        label: "/proc cgroup fallback".to_string(),
                        state: SourceState::Available,
                        detail: format!("{} systemd units inferred from cgroups", services.len()),
                    });
                    ServiceSnapshot {
                        generation: 0,
                        sampled_at: Some(Instant::now()),
                        services,
                        sources,
                        unavailable: None,
                    }
                }
            }
        }
    }
}

fn cgroup_services() -> Vec<ServiceRecord> {
    let mut units: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(entry.path().join("cgroup")) else {
            continue;
        };
        let Some(unit) = text
            .lines()
            .filter_map(|line| line.split(':').nth(2))
            .flat_map(|path| path.split('/'))
            .find(|segment| segment.ends_with(".service"))
        else {
            continue;
        };
        units.entry(unit.to_string()).or_default().push(pid);
    }
    units
        .into_iter()
        .map(|(label, pids)| ServiceRecord {
            label,
            pid: pids.first().copied(),
            state: format!("running ({} processes)", pids.len()),
            domain: "system".to_string(),
            service_type: "systemd-cgroup".to_string(),
            path: FieldState::Unavailable("systemd D-Bus is unavailable; unit path unknown".to_string()),
            description: FieldState::Unavailable(
                "description requires the systemd D-Bus manager".to_string(),
            ),
        })
        .collect()
}

// ── Disk source ────────────────────────────────────────────────────────────

struct LinuxDiskSource {
    previous: HashMap<String, (u64, u64, Instant)>,
}

impl LinuxDiskSource {
    fn new() -> Self {
        Self {
            previous: HashMap::new(),
        }
    }
}

impl DiskSource for LinuxDiskSource {
    fn sample(&mut self) -> DiskSnapshot {
        let now = Instant::now();
        let mut sources = Vec::new();
        let mounts = read_mounts();
        let diskstats = parse_diskstats(
            &std::fs::read_to_string("/proc/diskstats").unwrap_or_default(),
        );
        let mut by_name: HashMap<&str, &DiskStat> =
            diskstats.iter().map(|stat| (stat.name.as_str(), stat)).collect();
        let mut disks = Vec::new();
        for (device, mount, fs, total, free) in mounts {
            let name = device
                .strip_prefix("/dev/")
                .unwrap_or(&device)
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .to_string();
            let stat = by_name.remove(name.as_str());
            let (read_bps, write_bps) = if let Some(stat) = stat {
                if let Some((old_r, old_w, at)) = self.previous.get(&name) {
                    let elapsed = now.duration_since(*at).as_secs_f64();
                    if elapsed > 0.0 {
                        (
                            stat.sectors_read.saturating_sub(*old_r) as f64 * 512.0 / elapsed,
                            stat.sectors_written.saturating_sub(*old_w) as f64 * 512.0 / elapsed,
                        )
                    } else {
                        (0.0, 0.0)
                    }
                } else {
                    (0.0, 0.0)
                }
            } else {
                (0.0, 0.0)
            };
            if let Some(stat) = stat {
                self.previous
                    .insert(name.clone(), (stat.sectors_read, stat.sectors_written, now));
            }
            let model = std::fs::read_to_string(format!("/sys/class/block/{name}/device/model"))
                .ok()
                .map(|v| v.trim().to_string());
            disks.push(DiskRecord {
                device,
                mount: FieldState::Value(mount),
                filesystem: FieldState::Value(fs),
                total_bytes: FieldState::Value(total),
                used_bytes: FieldState::Value(total.saturating_sub(free)),
                free_bytes: FieldState::Value(free),
                read_bps: FieldState::Value(read_bps),
                write_bps: FieldState::Value(write_bps),
                model: model.map(FieldState::Value).unwrap_or_else(|| {
                    FieldState::Unavailable("block model is not exposed in sysfs".to_string())
                }),
                media: FieldState::Value(if name.contains("nvme") { "NVMe".to_string() } else { "block device".to_string() }),
                interconnect: FieldState::Unavailable("block interconnect is not exposed in sysfs".to_string()),
                internal: None,
                removable: None,
                smart: FieldState::Unavailable(
                    "SMART requires the privileged helper (not enabled on this host)".to_string(),
                ),
            });
        }
        sources.push(SourceStatus {
            id: "proc-mounts".to_string(),
            label: "/proc/mounts + statvfs".to_string(),
            state: SourceState::Available,
            detail: format!("{} mounted filesystems", disks.len()),
        });
        sources.push(SourceStatus {
            id: "diskstats".to_string(),
            label: "/proc/diskstats".to_string(),
            state: SourceState::Available,
            detail: format!("{} block devices", diskstats.len()),
        });
        #[cfg(feature = "udev")]
        {
            sources.push(SourceStatus {
                id: "udev".to_string(),
                label: "libudev".to_string(),
                state: SourceState::Available,
                detail: "udev feature enabled".to_string(),
            });
        }
        #[cfg(not(feature = "udev"))]
        {
            sources.push(SourceStatus {
                id: "udev".to_string(),
                label: "libudev".to_string(),
                state: SourceState::Unsupported,
                detail: "udev feature not enabled; sysfs properties used".to_string(),
            });
        }
        DiskSnapshot {
            generation: 0,
            sampled_at: Some(now),
            disks,
            sources,
            unavailable: None,
        }
    }
}

fn read_mounts() -> Vec<(String, String, String, u64, u64)> {
    let text = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 {
            continue;
        }
        let device = fields[0].to_string();
        let mount = fields[1].replace("\\040", " ");
        let fs = fields[2].to_string();
        if !device.starts_with("/dev/") {
            continue;
        }
        let (total, free) = statvfs(&mount).unwrap_or((0, 0));
        out.push((device, mount, fs, total, free));
    }
    out
}

fn statvfs(path: &str) -> Option<(u64, u64)> {
    let c_path = std::ffi::CString::new(path).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let fragment = stat.f_frsize.max(1) as u64;
    Some((
        stat.f_blocks.saturating_mul(fragment),
        stat.f_bavail.saturating_mul(fragment),
    ))
}

// ── GPU source ─────────────────────────────────────────────────────────────

struct LinuxNpuSource {
    previous: Option<Instant>,
}

impl LinuxNpuSource {
    fn new() -> Self {
        Self { previous: None }
    }
}

impl NpuSource for LinuxNpuSource {
    fn sample(&mut self) -> NpuSnapshot {
        let now = Instant::now();
        let _ = self.previous.replace(now);
        let mut devices = Vec::new();
        let mut sources = Vec::new();
        let Ok(entries) = std::fs::read_dir("/sys/class/accel") else {
            return NpuSnapshot {
                generation: 0,
                sampled_at: Some(now),
                devices,
                sources: vec![SourceStatus {
                    id: "accel".to_string(),
                    label: "/sys/class/accel".to_string(),
                    state: SourceState::Unsupported,
                    detail: "No kernel accel class is present".to_string(),
                }],
                unavailable: Some("No NPU accelerator is exposed under /sys/class/accel".to_string()),
            };
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("accel") {
                continue;
            }
            let device = std::fs::canonicalize(path.join("device")).unwrap_or(path.clone());
            let label = first_text(&[
                device.join("name"),
                device.join("model"),
                device.join("product_name"),
            ])
            .unwrap_or_else(|| name.clone());
            let vendor_raw = first_text(&[device.join("vendor"), device.join("vendor_name")]);
            let vendor = vendor_raw
                .as_deref()
                .map(|value| match value.to_ascii_lowercase().as_str() {
                    "0x8086" | "intel" => "Intel".to_string(),
                    "0x1022" | "amd" => "AMD".to_string(),
                    "0x1d87" | "rockchip" => "Rockchip".to_string(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| "Unknown".to_string());
            let cores = first_u64(&[
                device.join("npu_cores"),
                device.join("num_cores"),
                device.join("core_count"),
                device.join("cores"),
            ])
            .map(|value| value as u32);
            let utilization = first_f64(&[
                device.join("utilization"),
                device.join("utilisation"),
                device.join("busy_percent"),
                device.join("gpu_busy_percent"),
            ])
            .filter(|value| (0.0..=100.0).contains(value));
            let power = first_u64(&[
                device.join("power1_input"),
                device.join("power_input"),
                device.join("power_uw"),
            ])
            .map(|value| value as f64 / 1_000_000.0);
            let memory = first_u64(&[
                device.join("memory_total"),
                device.join("total_memory"),
                device.join("mem_total"),
            ]);
            let temperature = first_u64(&[
                device.join("temp1_input"),
                device.join("temperature"),
            ])
            .map(|value| value as f64 / 1000.0);
            let driver = std::fs::read_link(device.join("driver"))
                .ok()
                .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()));
            let version = read_text(&device.join("driver/module/version"));
            let mut device_sources = Vec::new();
            device_sources.push(SourceStatus {
                id: "sysfs-npu".to_string(),
                label: "NPU sysfs".to_string(),
                state: SourceState::Available,
                detail: format!("{}", device.display()),
            });
            if utilization.is_none() {
                device_sources.push(SourceStatus {
                    id: "sysfs-npu-utilization".to_string(),
                    label: "NPU utilization".to_string(),
                    state: SourceState::Unsupported,
                    detail: "No utilization file is exposed by this driver".to_string(),
                });
            }
            if power.is_none() {
                device_sources.push(SourceStatus {
                    id: "sysfs-npu-power".to_string(),
                    label: "NPU power".to_string(),
                    state: SourceState::Unsupported,
                    detail: "No power file is exposed by this driver".to_string(),
                });
            }
            devices.push(NpuRecord {
                name: label,
                vendor,
                cores,
                arch: None,
                utilization_percent: utilization
                    .map(|value| FieldState::Value(value as f32))
                    .unwrap_or_else(|| {
                        FieldState::Unavailable(
                            "No utilization file is exposed by this driver".to_string(),
                        )
                    }),
                power_watts: power
                    .map(|value| FieldState::Value(value as f32))
                    .unwrap_or_else(|| {
                        FieldState::Unavailable(
                            "No power file is exposed by this driver".to_string(),
                        )
                    }),
                memory_bytes: memory
                    .map(FieldState::Value)
                    .unwrap_or_else(|| {
                        FieldState::Unavailable(
                            "No NPU memory counter is exposed by this driver".to_string(),
                        )
                    }),
                temperature_c: temperature
                    .map(|value| FieldState::Value(value as f32))
                    .unwrap_or_else(|| {
                        FieldState::Unavailable(
                            "No NPU temperature file is exposed by this driver".to_string(),
                        )
                    }),
                driver: driver
                    .map(FieldState::Value)
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("No driver symlink is exposed".to_string())
                    }),
                version: version
                    .map(FieldState::Value)
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("Driver version is not exposed".to_string())
                    }),
                sources: device_sources,
            });
        }
        sources.push(SourceStatus {
            id: "accel".to_string(),
            label: "/sys/class/accel".to_string(),
            state: if devices.is_empty() { SourceState::Unsupported } else { SourceState::Available },
            detail: format!("{} accelerator devices", devices.len()),
        });
        NpuSnapshot {
            generation: 0,
            sampled_at: Some(now),
            unavailable: devices
                .is_empty()
                .then(|| "No NPU accelerator is exposed under /sys/class/accel".to_string()),
            devices,
            sources,
        }
    }
}

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn first_text(paths: &[PathBuf]) -> Option<String> {
    paths.iter().find_map(|path| read_text(path))
}

fn first_u64(paths: &[PathBuf]) -> Option<u64> {
    paths.iter().find_map(|path| read_text(path).and_then(|value| value.parse().ok()))
}

fn first_f64(paths: &[PathBuf]) -> Option<f64> {
    paths.iter().find_map(|path| read_text(path).and_then(|value| value.parse().ok()))
}

struct LinuxGpuSource;

impl LinuxGpuSource {
    fn new() -> Self {
        Self
    }
}

impl GpuSource for LinuxGpuSource {
    fn sample(&mut self) -> GpuSnapshot {
        let mut adapters = Vec::new();
        let mut sources = Vec::new();
        for card in drm_cards() {
            let base = PathBuf::from("/sys/class/drm").join(&card).join("device");
            let name = std::fs::read_to_string(base.join("product_name"))
                .ok()
                .map(|v| v.trim().to_string())
                .or_else(|| {
                    std::fs::read_to_string(base.join("uevent")).ok().and_then(|text| {
                        text.lines()
                            .find_map(|line| line.strip_prefix("DRIVER=").map(str::to_string))
                    })
                })
                .unwrap_or_else(|| card.clone());
            let utilization = read_sys_u64(&base.join("gpu_busy_percent"))
                .map(|value| FieldState::Value(value as f32))
                .unwrap_or_else(|| {
                    FieldState::Unavailable(
                        "gpu_busy_percent is not exposed by this DRM driver".to_string(),
                    )
                });
            let used = read_sys_u64(&base.join("mem_info_vram_used"));
            let total = read_sys_u64(&base.join("mem_info_vram_total"));
            adapters.push(GpuRecord {
                name,
                adapter: card,
                cores: None,
                utilization_percent: utilization,
                renderer_percent: FieldState::Unavailable("DRM renderer utilization is not exposed".to_string()),
                tiler_percent: FieldState::Unavailable("DRM tiler utilization is not exposed".to_string()),
                memory_allocated: FieldState::Unavailable("DRM allocated memory is not exposed".to_string()),
                memory_used: used.map(FieldState::Value).unwrap_or_else(|| {
                    FieldState::Unavailable("mem_info_vram_used is not exposed".to_string())
                }),
                memory_total: total.map(FieldState::Value).unwrap_or_else(|| {
                    FieldState::Unavailable("mem_info_vram_total is not exposed".to_string())
                }),
                power_watts: FieldState::Unavailable("DRM GPU power is not exposed".to_string()),
                temperature_c: FieldState::Unavailable("DRM GPU temperature is not exposed".to_string()),
            });
        }
        sources.push(SourceStatus {
            id: "drm".to_string(),
            label: "/sys/class/drm".to_string(),
            state: if adapters.is_empty() { SourceState::Unsupported } else { SourceState::Available },
            detail: format!("{} DRM adapters", adapters.len()),
        });
        #[cfg(feature = "nvml")]
        {
            if let Ok(nvml) = nvml_wrapper::Nvml::init() {
                if let Ok(count) = nvml.device_count() {
                    for index in 0..count {
                        let Ok(device) = nvml.device_by_index(index) else { continue };
                        let name = device.name().unwrap_or_else(|_| format!("NVIDIA {index}"));
                        let util = device
                            .utilization_rates()
                            .ok()
                            .map(|rates| FieldState::Value(rates.gpu as f32))
                            .unwrap_or_else(|| FieldState::Unavailable("NVML utilization failed".to_string()));
                        let memory = device.memory_info().ok();
                        adapters.push(GpuRecord {
                            name,
                            adapter: format!("nvml:{index}"),
                            cores: None,
                            utilization_percent: util,
                            renderer_percent: FieldState::Unavailable("NVML renderer utilization is not exposed".to_string()),
                            tiler_percent: FieldState::Unavailable("NVML tiler utilization is not exposed".to_string()),
                            memory_allocated: FieldState::Unavailable("NVML allocated memory is not exposed".to_string()),
                            memory_used: memory.as_ref().map(|m| FieldState::Value(m.used)).unwrap_or_else(|| FieldState::Unavailable("NVML memory info failed".to_string())),
                            memory_total: memory.as_ref().map(|m| FieldState::Value(m.total)).unwrap_or_else(|| FieldState::Unavailable("NVML memory info failed".to_string())),
                            power_watts: FieldState::Unavailable("NVML power is not sampled".to_string()),
                            temperature_c: FieldState::Unavailable("NVML temperature is not sampled".to_string()),
                        });
                    }
                    sources.push(SourceStatus {
                        id: "nvml".to_string(),
                        label: "NVML".to_string(),
                        state: SourceState::Available,
                        detail: format!("{} NVIDIA devices", count),
                    });
                }
            } else {
                sources.push(SourceStatus {
                    id: "nvml".to_string(),
                    label: "NVML".to_string(),
                    state: SourceState::Unsupported,
                    detail: "NVML feature enabled but no NVIDIA driver library".to_string(),
                });
            }
        }
        GpuSnapshot {
            generation: 0,
            sampled_at: Some(Instant::now()),
            adapters,
            sources,
            unavailable: None,
        }
    }
}

// ── Sensor source ──────────────────────────────────────────────────────────

struct LinuxSensorSource;

impl LinuxSensorSource {
    fn new() -> Self {
        Self
    }
}

impl SensorSource for LinuxSensorSource {
    fn sample(&mut self) -> SensorSnapshot {
        let mut sensors = Vec::new();
        let mut sources = Vec::new();
        let mut raw = Vec::new();
        let mut hardware = Vec::new();
        read_hwmon(&mut sensors, &mut hardware, &mut sources);
        read_thermal(&mut sensors, &mut sources);
        read_cpufreq(&mut sensors, &mut sources);
        read_pressure(&mut sensors, &mut sources);
        read_vmstat(&mut raw);
        read_powercap(&mut sensors, &mut raw, &mut sources);
        read_power_supply(&mut sensors, &mut sources);
        SensorSnapshot {
            generation: 0,
            sampled_at: Some(Instant::now()),
            sensors,
            hardware,
            sources,
            raw,
            unavailable: None,
        }
    }
}

fn read_hwmon(
    sensors: &mut Vec<SensorRecord>,
    hardware: &mut Vec<HardwareNode>,
    sources: &mut Vec<SourceStatus>,
) {
    let Ok(entries) = std::fs::read_dir("/sys/class/hwmon") else {
        sources.push(SourceStatus {
            id: "hwmon".to_string(),
            label: "hwmon".to_string(),
            state: SourceState::Unsupported,
            detail: "/sys/class/hwmon is not available".to_string(),
        });
        return;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let base = entry.path();
        let chip = std::fs::read_to_string(base.join("name"))
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|_| entry.file_name().to_string_lossy().into_owned());
        let mut children = Vec::new();
        for element in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            let name = element.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix("_input") {
                let value = read_sys_f64(&element.path());
                let (label, unit, scale) = if stem.starts_with("temp") {
                    ("temperature", "C", 0.001)
                } else if stem.starts_with("fan") {
                    ("fan", "RPM", 1.0)
                } else if stem.starts_with("power") {
                    ("power", "W", 0.000001)
                } else if stem.starts_with("in") {
                    ("voltage", "V", 0.001)
                } else if stem.starts_with("curr") {
                    ("current", "A", 0.001)
                } else {
                    continue;
                };
                let record_name = format!("{chip}/{stem}");
                if let Some(value) = value {
                    sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                        name: record_name.clone(),
                        value: FieldState::Value(value * scale),
                        unit: unit.to_string(),
                        source: "hwmon".to_string(),
                        min: None,
                        max: None,
                        acquired_at: Some(Instant::now()),
                    });
                    children.push(record_name);
                    count += 1;
                } else {
                    sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                        name: record_name,
                        value: FieldState::Unavailable("sysfs value is unreadable".to_string()),
                        unit: unit.to_string(),
                        source: "hwmon".to_string(),
                        min: None,
                        max: None,
                        acquired_at: Some(Instant::now()),
                    });
                }
                let _ = label;
            }
        }
        hardware.push(HardwareNode {
            name: chip,
            detail: FieldState::Value(entry.file_name().to_string_lossy().into_owned()),
            children: children
                .into_iter()
                .map(|name| HardwareNode {
                    name,
                    detail: FieldState::Unavailable("sensor node".to_string()),
                    children: Vec::new(),
                })
                .collect(),
        });
    }
    sources.push(SourceStatus {
        id: "hwmon".to_string(),
        label: "hwmon".to_string(),
        state: if count > 0 { SourceState::Available } else { SourceState::Unsupported },
        detail: format!("{count} hwmon inputs"),
    });
}

fn read_thermal(sensors: &mut Vec<SensorRecord>, sources: &mut Vec<SourceStatus>) {
    let Ok(entries) = std::fs::read_dir("/sys/class/thermal") else {
        sources.push(SourceStatus {
            id: "thermal".to_string(),
            label: "thermal".to_string(),
            state: SourceState::Unsupported,
            detail: "/sys/class/thermal is not available".to_string(),
        });
        return;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("thermal_zone") {
            continue;
        }
        let base = entry.path();
        let zone = std::fs::read_to_string(base.join("type"))
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|_| name.clone());
        match read_sys_f64(&base.join("temp")) {
            Some(value) => {
                sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                    name: format!("thermal/{zone}"),
                    value: FieldState::Value(value / 1000.0),
                    unit: "C".to_string(),
                    source: "thermal".to_string(),
                    min: None,
                    max: None,
                    acquired_at: Some(Instant::now()),
                });
                count += 1;
            }
            None => sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                name: format!("thermal/{zone}"),
                value: FieldState::Unavailable("thermal temp is unreadable".to_string()),
                unit: "C".to_string(),
                source: "thermal".to_string(),
                min: None,
                max: None,
                acquired_at: Some(Instant::now()),
            }),
        }
    }
    sources.push(SourceStatus {
        id: "thermal".to_string(),
        label: "thermal zones".to_string(),
        state: if count > 0 { SourceState::Available } else { SourceState::Unsupported },
        detail: format!("{count} thermal zones"),
    });
}

fn read_cpufreq(sensors: &mut Vec<SensorRecord>, sources: &mut Vec<SourceStatus>) {
    let Ok(entries) = std::fs::read_dir("/sys/devices/system/cpu/cpufreq") else {
        sources.push(SourceStatus {
            id: "cpufreq".to_string(),
            label: "cpufreq".to_string(),
            state: SourceState::Unsupported,
            detail: "/sys/devices/system/cpu/cpufreq is not available".to_string(),
        });
        return;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let base = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(freq) = read_sys_f64(&base.join("scaling_cur_freq")) {
            sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                name: format!("cpufreq/{name}"),
                value: FieldState::Value(freq / 1000.0),
                unit: "MHz".to_string(),
                source: "cpufreq".to_string(),
                min: None,
                max: None,
                acquired_at: Some(Instant::now()),
            });
            count += 1;
        }
        if let Some(freq) = read_sys_f64(&base.join("scaling_max_freq")) {
            sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                name: format!("cpufreq/{name}/max"),
                value: FieldState::Value(freq / 1000.0),
                unit: "MHz".to_string(),
                source: "cpufreq".to_string(),
                min: None,
                max: None,
                acquired_at: Some(Instant::now()),
            });
        }
    }
    sources.push(SourceStatus {
        id: "cpufreq".to_string(),
        label: "cpufreq".to_string(),
        state: if count > 0 { SourceState::Available } else { SourceState::Unsupported },
        detail: format!("{count} cpufreq policies"),
    });
}

fn read_pressure(sensors: &mut Vec<SensorRecord>, sources: &mut Vec<SourceStatus>) {
    let mut count = 0;
    for (name, path) in [
        ("cpu", "/proc/pressure/cpu"),
        ("memory", "/proc/pressure/memory"),
        ("io", "/proc/pressure/io"),
    ] {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let kind = parts.next().unwrap_or("");
            let avg10 = parts
                .find_map(|part| part.strip_prefix("avg10="))
                .and_then(|v| v.parse::<f64>().ok());
            if let Some(value) = avg10 {
                sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                    name: format!("psi/{name}/{kind}"),
                    value: FieldState::Value(value),
                    unit: "%".to_string(),
                    source: "psi".to_string(),
                    min: None,
                    max: None,
                    acquired_at: Some(Instant::now()),
                });
                count += 1;
            }
        }
    }
    sources.push(SourceStatus {
        id: "psi".to_string(),
        label: "pressure stall information".to_string(),
        state: if count > 0 { SourceState::Available } else { SourceState::Unsupported },
        detail: if count > 0 {
            format!("{count} PSI readings")
        } else {
            "/proc/pressure is unavailable".to_string()
        },
    });
}

fn read_vmstat(raw: &mut Vec<SourceKeyValue>) {
    let Ok(text) = std::fs::read_to_string("/proc/vmstat") else {
        return;
    };
    for line in text.lines().take(256) {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(value) = parts.next() else { continue };
        raw.push(SourceKeyValue {
            source: "vmstat".to_string(),
            key: key.to_string(),
            value: value.to_string(),
        });
    }
}

fn read_powercap(
    sensors: &mut Vec<SensorRecord>,
    raw: &mut Vec<SourceKeyValue>,
    sources: &mut Vec<SourceStatus>,
) {
    let Ok(entries) = std::fs::read_dir("/sys/class/powercap") else {
        sources.push(SourceStatus {
            id: "powercap".to_string(),
            label: "powercap".to_string(),
            state: SourceState::Unsupported,
            detail: "/sys/class/powercap is unavailable".to_string(),
        });
        return;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let base = entry.path();
        for (file, unit) in [("energy_uj", "uJ"), ("power_uw", "uW"), ("constraint_0_power_limit_uw", "uW")] {
            if let Some(value) = read_sys_f64(&base.join(file)) {
                sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                    name: format!("powercap/{name}/{file}"),
                    value: FieldState::Value(value),
                    unit: unit.to_string(),
                    source: "powercap".to_string(),
                    min: None,
                    max: None,
                    acquired_at: Some(Instant::now()),
                });
                raw.push(SourceKeyValue {
                    source: "powercap".to_string(),
                    key: format!("{name}/{file}"),
                    value: value.to_string(),
                });
                count += 1;
            }
        }
    }
    sources.push(SourceStatus {
        id: "powercap".to_string(),
        label: "powercap".to_string(),
        state: if count > 0 { SourceState::Available } else { SourceState::Unsupported },
        detail: format!("{count} powercap values"),
    });
}

fn read_power_supply(sensors: &mut Vec<SensorRecord>, sources: &mut Vec<SourceStatus>) {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        sources.push(SourceStatus {
            id: "power_supply".to_string(),
            label: "power supply".to_string(),
            state: SourceState::Unsupported,
            detail: "/sys/class/power_supply is unavailable".to_string(),
        });
        return;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let base = entry.path();
        for (file, unit, scale) in [
            ("capacity", "%", 1.0),
            ("voltage_now", "V", 0.000001),
            ("power_now", "W", 0.000001),
            ("current_now", "A", 0.000001),
            ("temp", "C", 0.1),
        ] {
            if let Some(value) = read_sys_f64(&base.join(file)) {
                sensors.push(SensorRecord {
            key: None,
            category: "sensor".to_string(),
                    name: format!("power_supply/{name}/{file}"),
                    value: FieldState::Value(value * scale),
                    unit: unit.to_string(),
                    source: "power_supply".to_string(),
                    min: None,
                    max: None,
                    acquired_at: Some(Instant::now()),
                });
                count += 1;
            }
        }
    }
    sources.push(SourceStatus {
        id: "power_supply".to_string(),
        label: "power supply".to_string(),
        state: if count > 0 { SourceState::Available } else { SourceState::Unsupported },
        detail: format!("{count} power supply values"),
    });
}

fn read_sys_f64(path: &Path) -> Option<f64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

// ── Details / actions ──────────────────────────────────────────────────────

fn collect_details(key: ProcessKey) -> ProcessDetails {
    let base = PathBuf::from(format!("/proc/{}", key.pid));
    let stat_text = std::fs::read_to_string(base.join("stat")).unwrap_or_default();
    let Some(stat) = parse_stat(&stat_text) else {
        return unavailable_details(key, "process stat is unreadable or process exited");
    };
    if !crate::parsers::same_process(key.start, stat.starttime) {
        return unavailable_details(key, "PID was reused (start time mismatch)");
    }
    let status = parse_status(&std::fs::read_to_string(base.join("status")).unwrap_or_default());
    let threads = collect_threads(&base);
    let maps = parse_maps(&std::fs::read_to_string(base.join("maps")).unwrap_or_default());
    let modules = modules_from_maps(&maps);
    let memory = maps
        .iter()
        .map(|entry| MemoryRegion {
            start: entry.start,
            end: entry.end,
            protection: entry.perms.clone(),
            path: entry
                .path
                .clone()
                .map(FieldState::Value)
                .unwrap_or_else(|| FieldState::Unavailable("anonymous mapping".to_string())),
            resident_pages: 0,
            dirty_pages: 0,
            shared_pages: 0,
        })
        .collect::<Vec<_>>();
    let handles = collect_handles(&base);
    let environment = match std::fs::read(base.join("environ")) {
        Ok(bytes) => FieldState::Value(
            parse_environ(&bytes)
                .into_iter()
                .map(|(key, value)| EnvVar {
                    key,
                    value: FieldState::Value(value),
                })
                .collect(),
        ),
        Err(err) => FieldState::Unavailable(format!("environ is not readable: {err}")),
    };
    let (flows, _) = collect_flows();
    let network = FieldState::Value(
        flows
            .into_iter()
            .filter(|flow| flow.pid == key.pid)
            .collect(),
    );
    let cmdline = match std::fs::read(base.join("cmdline")) {
        Ok(bytes) if !bytes.is_empty() => FieldState::Value(parse_cmdline(&bytes)),
        Ok(_) => FieldState::Unavailable("cmdline is empty".to_string()),
        Err(err) => FieldState::Unavailable(format!("cmdline unavailable: {err}")),
    };
    let cwd = std::fs::read_link(base.join("cwd"))
        .map(|path| FieldState::Value(path.to_string_lossy().into_owned()))
        .unwrap_or_else(|err| FieldState::Unavailable(format!("cwd unavailable: {err}")));
    let security = SignatureInfo {
        signed: false,
        cdhash: None,
        identifier: Some(format!(
            "uid={} gid={} CapEff={:?} Seccomp={:?} SELinux={:?}",
            status.uid, status.gid, status.cap_eff, status.seccomp, status.selinux_label
        )),
        team: None,
    };
    ProcessDetails {
        key,
        generation: 0,
        sampled_at: Instant::now(),
        threads: FieldState::Value(threads),
        modules: FieldState::Value(modules),
        handles: FieldState::Value(handles),
        memory: FieldState::Value(memory),
        environment,
        network,
        security: FieldState::Value(security),
        cmdline,
        cwd,
        bundle_id: FieldState::Unavailable("Linux has no application bundle identifier".to_string()),
        launchd_label: FieldState::Unavailable("launchd is macOS-only".to_string()),
    }
}

fn unavailable_details(key: ProcessKey, reason: &str) -> ProcessDetails {
    ProcessDetails {
        key,
        generation: 0,
        sampled_at: Instant::now(),
        threads: FieldState::Unavailable(reason.to_string()),
        modules: FieldState::Unavailable(reason.to_string()),
        handles: FieldState::Unavailable(reason.to_string()),
        memory: FieldState::Unavailable(reason.to_string()),
        environment: FieldState::Unavailable(reason.to_string()),
        network: FieldState::Unavailable(reason.to_string()),
        security: FieldState::Unavailable(reason.to_string()),
        cmdline: FieldState::Unavailable(reason.to_string()),
        cwd: FieldState::Unavailable(reason.to_string()),
        bundle_id: FieldState::Unavailable("Linux has no application bundle identifier".to_string()),
        launchd_label: FieldState::Unavailable("launchd is macOS-only".to_string()),
    }
}

fn collect_threads(base: &Path) -> Vec<ThreadRecord> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(base.join("task")) else {
        return out;
    };
    for entry in entries.flatten() {
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(stat) = parse_stat(&stat) else {
            continue;
        };
        let name = std::fs::read_to_string(entry.path().join("comm"))
            .map(|v| v.trim().to_string())
            .ok();
        out.push(ThreadRecord {
            id: stat.pid as u64,
            name: name.map(FieldState::Value).unwrap_or_else(|| FieldState::Unavailable("comm unreadable".to_string())),
            state: linux_state(stat.state),
            user_time_ns: ticks_to_ns(stat.utime, clock_ticks()),
            system_time_ns: ticks_to_ns(stat.stime, clock_ticks()),
            cpu_percent: 0.0,
            priority: stat.priority,
        });
    }
    out
}

fn clock_ticks() -> u64 {
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64
}

fn modules_from_maps(maps: &[MapEntry]) -> Vec<ModuleRecord> {
    let mut seen = HashSet::new();
    let mut modules = Vec::new();
    for entry in maps {
        let Some(path) = &entry.path else { continue };
        if !path.starts_with('/') || !entry.perms.contains('x') {
            continue;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        let arch = read_elf(Path::new(path))
            .map(|elf| {
                FieldState::Value(ArchInfo {
                    label: crate::parsers::machine_label(elf.machine).to_string(),
                    translated: false,
                    detail: elf.interpreter,
                })
            })
            .unwrap_or_else(|| {
                FieldState::Unavailable("shared object ELF header is not readable".to_string())
            });
        modules.push(ModuleRecord {
            path: path.clone(),
            base: entry.start,
            size: entry.end.saturating_sub(entry.start),
            arch,
            signature: FieldState::Unavailable(no_codesign_reason()),
        });
    }
    modules
}

fn collect_handles(base: &Path) -> Vec<HandleRecord> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(base.join("fd")) else {
        return out;
    };
    let mut records: Vec<_> = entries.flatten().collect();
    records.sort_by_key(|entry| entry.file_name());
    for entry in records {
        let Ok(fd) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let target = std::fs::read_link(entry.path()).ok();
        let (kind, path) = match &target {
            Some(target) => {
                let text = target.to_string_lossy();
                let kind = if text.starts_with("socket:") {
                    "socket"
                } else if text.starts_with("pipe:") {
                    "pipe"
                } else if text.starts_with("anon_inode:") {
                    "anon"
                } else if text.starts_with("/dev/") {
                    "device"
                } else {
                    "file"
                };
                (kind.to_string(), target.to_string_lossy().into_owned())
            }
            None => ("unknown".to_string(), String::new()),
        };
        let fdinfo = std::fs::read_to_string(base.join("fdinfo").join(fd.to_string()))
            .map(|text| {
                text.lines()
                    .filter(|line| line.starts_with("pos:") || line.starts_with("flags:") || line.starts_with("mnt_id:"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        out.push(HandleRecord {
            fd,
            kind,
            path: if path.is_empty() {
                FieldState::Unavailable("fd target is unreadable".to_string())
            } else {
                FieldState::Value(path.clone())
            },
            detail: if fdinfo.is_empty() {
                FieldState::Unavailable("fdinfo is unreadable".to_string())
            } else {
                FieldState::Value(format!("{path} {fdinfo}"))
            },
        });
    }
    out
}

fn process_action(key: ProcessKey, action: ProcessAction) -> Result<(), String> {
    let stat_text = std::fs::read_to_string(format!("/proc/{}/stat", key.pid))
        .map_err(|err| format!("cannot read process stat: {err}"))?;
    let stat = parse_stat(&stat_text).ok_or_else(|| "cannot parse process stat".to_string())?;
    if !crate::parsers::same_process(key.start, stat.starttime) {
        return Err(format!(
            "PID {} was reused (start {} != {})",
            key.pid, key.start, stat.starttime
        ));
    }
    let pid = key.pid as i32;
    match action.id.as_str() {
        ACTION_KILL => {
            let signal = action
                .value
                .as_deref()
                .map(parse_signal)
                .transpose()?
                .unwrap_or(libc::SIGTERM);
            if unsafe { libc::kill(pid, signal) } != 0 {
                return Err(format!("kill({pid}, {signal}) failed: {}", std::io::Error::last_os_error()));
            }
            Ok(())
        }
        ACTION_SUSPEND => {
            if unsafe { libc::kill(pid, libc::SIGSTOP) } != 0 {
                return Err(format!("SIGSTOP failed: {}", std::io::Error::last_os_error()));
            }
            Ok(())
        }
        ACTION_RESUME => {
            if unsafe { libc::kill(pid, libc::SIGCONT) } != 0 {
                return Err(format!("SIGCONT failed: {}", std::io::Error::last_os_error()));
            }
            Ok(())
        }
        ACTION_PRIORITY => {
            let value = action
                .value
                .as_deref()
                .ok_or_else(|| "priority action requires a value".to_string())?
                .parse::<i32>()
                .map_err(|_| "priority must be an integer".to_string())?;
            if unsafe { libc::setpriority(libc::PRIO_PROCESS, key.pid, value) } != 0 {
                return Err(format!("setpriority failed: {}", std::io::Error::last_os_error()));
            }
            Ok(())
        }
        other => Err(format!("action {other} is not supported on Linux")),
    }
}

fn parse_signal(value: &str) -> Result<i32, String> {
    if let Ok(number) = value.parse::<i32>() {
        return Ok(number);
    }
    let signal = match value.trim_start_matches("SIG").to_ascii_uppercase().as_str() {
        "TERM" => libc::SIGTERM,
        "KILL" => libc::SIGKILL,
        "INT" => libc::SIGINT,
        "HUP" => libc::SIGHUP,
        "STOP" => libc::SIGSTOP,
        "CONT" => libc::SIGCONT,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        _ => return Err(format!("unknown signal: {value}")),
    };
    Ok(signal)
}
