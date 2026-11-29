#![deny(clippy::disallowed_types, clippy::disallowed_methods)]
//! Linux platform implementation.
//!
//! The development host is macOS, so this crate is compiled and checked only
//! when building for Linux. The translation classifier is fully implemented:
//! it inspects the ELF interpreter and binfmt-style interpreter paths rather
//! than guessing from an architecture column.

#[cfg(target_os = "linux")]
mod linux_impl {
    use std::collections::HashMap;
    use std::ffi::CStr;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::time::Instant;

    use uninformer_model::{
        ArchInfo, CapabilitySet, FieldState, ProcessKey, ProcessRecord, ProcessState,
        SignatureInfo, SystemSample,
    };
    use uninformer_platform::{Platform, ProcessSource, SystemSource};

    pub struct LinuxPlatform;

    impl LinuxPlatform {
        pub fn new() -> Self {
            Self
        }
    }

    impl Default for LinuxPlatform {
        fn default() -> Self {
            Self
        }
    }

    impl Platform for LinuxPlatform {
        fn name(&self) -> &'static str {
            "Linux"
        }

        fn capabilities(&self) -> CapabilitySet {
            CapabilitySet {
                helper_installed: false,
                helper_detail: "Privileged helper not installed; unprivileged procfs/sysfs only"
                    .to_string(),
                gpu: Path::new("/sys/class/drm").exists(),
                battery: Path::new("/sys/class/power_supply").exists(),
                translation_detection: true,
                notes: vec!["No runtime CLI is used".to_string()],
            }
        }

        fn process_source(&self) -> Box<dyn ProcessSource> {
            Box::new(LinuxProcessSource::new())
        }

        fn system_source(&self) -> Box<dyn SystemSource> {
            Box::new(LinuxSystemSource::new())
        }
    }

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
        clock_ticks: u64,
    }

    impl LinuxProcessSource {
        fn new() -> Self {
            let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
            Self {
                previous: HashMap::new(),
                users: HashMap::new(),
                clock_ticks: ticks,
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
    }

    impl ProcessSource for LinuxProcessSource {
        fn sample(&mut self, now: Instant) -> Vec<ProcessRecord> {
            let mut rows = Vec::new();
            let mut next_previous = HashMap::new();
            let entries = match std::fs::read_dir("/proc") {
                Ok(entries) => entries,
                Err(_) => return rows,
            };
            for entry in entries.flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|s| s.parse::<i32>().ok())
                else {
                    continue;
                };
                let base = entry.path();
                let stat = match std::fs::read_to_string(base.join("stat")) {
                    Ok(stat) => stat,
                    Err(_) => continue,
                };
                let Some((name, rest)) = parse_stat(&stat) else {
                    continue;
                };
                let fields: Vec<&str> = rest.split_whitespace().collect();
                if fields.len() < 22 {
                    continue;
                }
                let state = fields[0];
                let ppid = fields[1].parse::<u32>().unwrap_or(0);
                let utime = fields[11].parse::<u64>().unwrap_or(0);
                let stime = fields[12].parse::<u64>().unwrap_or(0);
                let threads = fields[17].parse::<u32>().unwrap_or(0);
                let start_ticks = fields[19].parse::<u64>().unwrap_or(0);
                let cpu_ticks = utime.saturating_add(stime);
                let status = std::fs::read_to_string(base.join("status")).unwrap_or_default();
                let uid = status_value(&status, "Uid:")
                    .and_then(|value| value.split_whitespace().next())
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(0);
                let memory = status_value(&status, "VmRSS:")
                    .and_then(|value| value.split_whitespace().next())
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0)
                    .saturating_mul(1024);
                let exe_path = std::fs::read_link(base.join("exe")).ok();
                let exe = match &exe_path {
                    Some(path) => FieldState::Value(path.to_string_lossy().into_owned()),
                    None => FieldState::Unavailable(
                        "Executable link is not readable (hidepid or permission)".to_string(),
                    ),
                };
                let key = ProcessKey {
                    pid: pid as u32,
                    start: start_ticks,
                };
                let (read_bytes, write_bytes) = proc_io(&base);
                let (cpu_percent, read_bps, write_bps) =
                    if let Some(previous) = self.previous.get(&key) {
                        let elapsed = now.duration_since(previous.at).as_secs_f64();
                        if elapsed > 0.0 {
                            let cpu_delta = cpu_ticks.saturating_sub(previous.cpu_ticks) as f64
                                / self.clock_ticks as f64;
                            (
                                (cpu_delta / elapsed * 100.0) as f32,
                                (read_bytes.saturating_sub(previous.read_bytes) as f64 / elapsed)
                                    as f32,
                                (write_bytes.saturating_sub(previous.write_bytes) as f64 / elapsed)
                                    as f32,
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
                let arch = match &exe_path {
                    Some(path) => translation_for(pid, path),
                    None => FieldState::Unavailable(
                        "Architecture cannot be inspected without /proc/<pid>/exe".to_string(),
                    ),
                };
                rows.push(ProcessRecord {
                    key,
                    ppid,
                    name,
                    exe,
                    user: self.user(uid),
                    uid,
                    state: linux_state(state),
                    cpu_percent,
                    cpu_time_ns: cpu_ticks.saturating_mul(1_000_000_000 / self.clock_ticks.max(1)),
                    memory_bytes: memory,
                    threads,
                    disk_read_bps: read_bps,
                    disk_write_bps: write_bps,
                    signature: FieldState::Unavailable(
                        "Linux has no system-wide code-signing database".to_string(),
                    ),
                    arch,
                    start_time_secs: start_ticks / self.clock_ticks.max(1),
                });
            }
            self.previous = next_previous;
            rows
        }
    }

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
            let (cpu_percent, per_core, brand) = read_cpu(&mut self.previous_cores);
            let (mem_total, mem_used, swap_total, swap_used) = read_memory();
            let (load1, load5, load15) = read_load();
            let uptime_secs = read_uptime();
            let (disk_read, disk_write) = read_disk();
            let (disk_read_bps, disk_write_bps) =
                rate_pair(&mut self.previous_disk, disk_read, disk_write, now);
            let (net_rx, net_tx) = read_net();
            let (net_rx_bps, net_tx_bps) = rate_pair(&mut self.previous_net, net_rx, net_tx, now);
            let (gpu_name, gpu_percent) = read_gpu();
            let battery = read_battery();
            SystemSample {
                cpu_percent,
                per_core,
                cpu_brand: brand,
                mem_total,
                mem_used,
                swap_total,
                swap_used,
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
                gpu_mem_used: None,
                gpu_mem_total: None,
                battery_percent: battery.map(|b| b.0),
                battery_charging: battery.map(|b| b.1),
            }
        }
    }

    fn parse_stat(stat: &str) -> Option<(String, &str)> {
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        if close <= open {
            return None;
        }
        let name = stat[open + 1..close].to_string();
        Some((name, stat[close + 1..].trim_start()))
    }

    fn status_value<'a>(status: &'a str, key: &str) -> Option<&'a str> {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key).map(str::trim))
    }

    fn proc_io(base: &Path) -> (u64, u64) {
        let text = std::fs::read_to_string(base.join("io")).unwrap_or_default();
        let read = status_value(&text, "read_bytes:")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let write = status_value(&text, "write_bytes:")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        (read, write)
    }

    fn linux_state(state: &str) -> ProcessState {
        match state {
            "R" => ProcessState::Running,
            "S" | "D" => ProcessState::Sleeping,
            "T" | "t" => ProcessState::Stopped,
            "Z" => ProcessState::Zombie,
            "I" => ProcessState::Idle,
            _ => ProcessState::Unknown,
        }
    }

    fn user_name(uid: u32) -> Option<String> {
        unsafe {
            let mut pwd: libc::passwd = std::mem::zeroed();
            let mut buffer = vec![0i8; 4096];
            let mut result: *mut libc::passwd = ptr::null_mut();
            if libc::getpwuid_r(
                uid,
                &mut pwd,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            ) != 0
                || result.is_null()
            {
                return None;
            }
            let name = CStr::from_ptr(pwd.pw_name).to_string_lossy().into_owned();
            (!name.is_empty()).then_some(name)
        }
    }

    /// Classify native, 32-bit compat, and emulated processes using the ELF
    /// interpreter. binfmt_misc handlers (qemu-user, box64/box86, FEX-Emu) are
    /// visible as the PT_INTERP path, so no guessing from the CPU name is
    /// needed.
    fn translation_for(pid: i32, exe: &Path) -> FieldState<ArchInfo> {
        let (machine, class, interp) = match elf_header(exe) {
            Some(value) => value,
            None => {
                return FieldState::Unavailable(
                    "ELF interpreter/header is not readable for this process".to_string(),
                );
            }
        };
        let label = machine_label(machine);
        let interpreter = interp.unwrap_or_default();
        let lower = interpreter.to_ascii_lowercase();
        let emulated = ["qemu", "box64", "box86", "fex", "rosetta"]
            .iter()
            .any(|needle| lower.contains(needle));
        let compat32 = class == 1 && (cfg!(target_pointer_width = "64"));
        let personality = std::fs::read_to_string(format!("/proc/{pid}/personality"))
            .ok()
            .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
            .unwrap_or(0);
        let personality_32 = personality & 0x0008 != 0;
        let detail = if emulated {
            Some(interpreter.clone())
        } else if compat32 || personality_32 {
            Some("32-bit compat".to_string())
        } else {
            None
        };
        FieldState::Value(ArchInfo {
            label: label.to_string(),
            translated: emulated,
            detail,
        })
    }

    fn machine_label(machine: u16) -> &'static str {
        match machine {
            62 => "x86_64",
            183 => "aarch64",
            3 => "i386",
            40 => "arm",
            243 => "riscv64",
            21 => "ppc64",
            8 => "mips",
            _ => "unknown",
        }
    }

    fn elf_header(path: &Path) -> Option<(u16, u8, Option<String>)> {
        let data = std::fs::read(path).ok()?;
        if data.len() < 64 || &data[..4] != b"\x7fELF" {
            return None;
        }
        let class = data[4];
        let little = data[5] == 1;
        let read_u16 = |offset: usize| -> u16 {
            let bytes = [data[offset], data[offset + 1]];
            if little {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            }
        };
        let read_u32 = |offset: usize| -> u32 {
            let bytes = [
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ];
            if little {
                u32::from_le_bytes(bytes)
            } else {
                u32::from_be_bytes(bytes)
            }
        };
        let read_u64 = |offset: usize| -> u64 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&data[offset..offset + 8]);
            if little {
                u64::from_le_bytes(bytes)
            } else {
                u64::from_be_bytes(bytes)
            }
        };
        let machine = read_u16(18);
        let (phoff, phentsize, phnum) = if class == 2 {
            (
                read_u64(32) as usize,
                read_u16(54) as usize,
                read_u16(56) as usize,
            )
        } else {
            (
                read_u32(28) as usize,
                read_u16(42) as usize,
                read_u16(44) as usize,
            )
        };
        for index in 0..phnum {
            let offset = phoff.checked_add(index.checked_mul(phentsize)?)?;
            if offset + phentsize > data.len() {
                break;
            }
            let p_type = read_u32(offset);
            if p_type != 2 {
                continue;
            }
            let (p_offset, p_filesz) = if class == 2 {
                (
                    read_u64(offset + 8) as usize,
                    read_u64(offset + 32) as usize,
                )
            } else {
                (
                    read_u32(offset + 4) as usize,
                    read_u32(offset + 16) as usize,
                )
            };
            let end = p_offset.checked_add(p_filesz)?;
            if end <= data.len() {
                let bytes = &data[p_offset..end];
                let text = bytes.split(|b| *b == 0).next().unwrap_or(bytes);
                return Some((
                    machine,
                    class,
                    Some(String::from_utf8_lossy(text).into_owned()),
                ));
            }
        }
        Some((machine, class, None))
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

    fn read_cpu(previous: &mut Vec<[u64; 4]>) -> (f32, Vec<f32>, String) {
        let text = std::fs::read_to_string("/proc/stat").unwrap_or_default();
        let mut per_core = Vec::new();
        let mut current = Vec::new();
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
                let user = ticks[0].saturating_sub(old[0]);
                let nice = ticks[1].saturating_sub(old[1]);
                let system = ticks[2].saturating_sub(old[2]);
                let idle = ticks[3].saturating_sub(old[3]);
                let total = user + nice + system + idle;
                if total > 0 {
                    ((total - idle) as f64 / total as f64 * 100.0) as f32
                } else {
                    0.0
                }
            } else {
                0.0
            };
            per_core.push(percent);
            current.push(ticks);
        }
        *previous = current;
        let average = if per_core.is_empty() {
            0.0
        } else {
            per_core.iter().sum::<f32>() / per_core.len() as f32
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
        (average, per_core, brand)
    }

    fn read_memory() -> (u64, u64, u64, u64) {
        let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let value = |key: &str| -> u64 {
            text.lines()
                .find(|line| line.starts_with(key))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_mul(1024)
        };
        let total = value("MemTotal:");
        let available = value("MemAvailable:");
        let swap_total = value("SwapTotal:");
        let swap_used = swap_total.saturating_sub(value("SwapFree:"));
        (
            total,
            total.saturating_sub(available),
            swap_total,
            swap_used,
        )
    }

    fn read_load() -> (f64, f64, f64) {
        std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|text| {
                let mut values = text
                    .split_whitespace()
                    .take(3)
                    .map(|v| v.parse::<f64>().ok());
                Some((values.next()??, values.next()??, values.next()??))
            })
            .unwrap_or((0.0, 0.0, 0.0))
    }

    fn read_uptime() -> u64 {
        std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|value| value.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(0.0) as u64
    }

    fn read_disk() -> (u64, u64) {
        let text = std::fs::read_to_string("/proc/diskstats").unwrap_or_default();
        let mut read = 0u64;
        let mut write = 0u64;
        for line in text.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 13 {
                continue;
            }
            let name = fields[2];
            if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("dm-") {
                continue;
            }
            // sector reads/writes are in 512-byte sectors on Linux.
            read = read.saturating_add(fields[5].parse::<u64>().unwrap_or(0) * 512);
            write = write.saturating_add(fields[9].parse::<u64>().unwrap_or(0) * 512);
        }
        (read, write)
    }

    fn read_net() -> (u64, u64) {
        let text = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
        let mut rx = 0u64;
        let mut tx = 0u64;
        for line in text.lines().skip(2) {
            let Some((name, rest)) = line.split_once(':') else {
                continue;
            };
            if name.trim() == "lo" {
                continue;
            }
            let fields: Vec<&str> = rest.split_whitespace().collect();
            if fields.len() > 8 {
                rx = rx.saturating_add(fields[0].parse::<u64>().unwrap_or(0));
                tx = tx.saturating_add(fields[8].parse::<u64>().unwrap_or(0));
            }
        }
        (rx, tx)
    }

    fn read_gpu() -> (Option<String>, Option<f32>) {
        let path = Path::new("/sys/class/drm/card0/device/gpu_busy_percent");
        let percent = std::fs::read_to_string(path)
            .ok()
            .and_then(|value| value.trim().parse::<f32>().ok());
        let name = std::fs::read_to_string("/sys/class/drm/card0/device/product_name")
            .ok()
            .map(|value| value.trim().to_string());
        (name, percent)
    }

    fn read_battery() -> Option<(u8, bool)> {
        let power_supply = Path::new("/sys/class/power_supply");
        for entry in std::fs::read_dir(power_supply).ok()?.flatten() {
            let base = entry.path();
            let capacity = std::fs::read_to_string(base.join("capacity"))
                .ok()
                .and_then(|v| v.trim().parse::<u8>().ok())?;
            let status = std::fs::read_to_string(base.join("status")).unwrap_or_default();
            return Some((capacity, status.trim() == "Charging"));
        }
        None
    }
}

#[cfg(target_os = "linux")]
pub use linux_impl::LinuxPlatform;

/// The crate is built on macOS as part of the workspace smoke check; it has no
/// platform object there. The application selects `uninformer-platform-macos`
/// on macOS and `uninformer-platform-linux` on Linux.
#[cfg(not(target_os = "linux"))]
pub struct LinuxPlatform;
