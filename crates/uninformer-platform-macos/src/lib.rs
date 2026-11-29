#![deny(clippy::disallowed_types, clippy::disallowed_methods)]
//! macOS native sampling. No subprocesses, no shell, no invented values.
//!
//! Everything here is called from the dedicated sampler threads. The UI never
//! touches this crate directly except through the immutable snapshots it
//! produces.

#![cfg(target_os = "macos")]

use std::collections::{HashMap, HashSet};
use std::ffi::CStr;
use std::ptr;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Instant;

use core_foundation_sys::base::{CFGetTypeID, CFRelease, CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::{
    CFDictionaryGetTypeID, CFDictionaryGetValue, CFDictionaryRef, CFMutableDictionaryRef,
};
use core_foundation_sys::number::{
    CFBooleanGetTypeID, CFBooleanGetValue, CFBooleanRef, CFNumberGetTypeID, CFNumberGetValue,
    CFNumberRef, kCFNumberSInt64Type,
};
use core_foundation_sys::string::{
    CFStringCreateWithCString, CFStringGetCString, CFStringRef, kCFStringEncodingUTF8,
};
use core_foundation_sys::url::{CFURLCreateFromFileSystemRepresentation, CFURLRef};
use uninformer_model::{
    ArchInfo, CapabilitySet, FieldState, ProcessKey, ProcessRecord, ProcessState, SignatureInfo,
    SystemSample,
};
use uninformer_platform::{Platform, ProcessSource, SystemSource};

const PROC_ALL_PIDS: i32 = 1;
const PROC_PIDTBSDINFO: i32 = 3;
const PROC_PIDTASKINFO: i32 = 4;
const PROC_PIDARCHINFO: i32 = 19;
const RUSAGE_INFO_V6: i32 = 6;

const HOST_VM_INFO64: i32 = 4;
const PROCESSOR_CPU_LOAD_INFO: i32 = 2;

const AF_LINK: u8 = 18;
const IFF_LOOPBACK: u32 = 0x8;
const IFF_UP: u32 = 0x1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcBsdInfo {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: u32,
    pbi_gid: u32,
    pbi_ruid: u32,
    pbi_rgid: u32,
    pbi_svuid: u32,
    pbi_svgid: u32,
    rfu_1: u32,
    pbi_comm: [u8; 16],
    pbi_name: [u8; 32],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    pbi_start_tvsec: u64,
    pbi_start_tvusec: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcTaskInfo {
    pti_virtual_size: u64,
    pti_resident_size: u64,
    pti_total_user: u64,
    pti_total_system: u64,
    pti_threads_user: u64,
    pti_threads_system: u64,
    pti_policy: i32,
    pti_faults: i32,
    pti_pageins: i32,
    pti_cow_faults: i32,
    pti_messages_sent: i32,
    pti_messages_received: i32,
    pti_syscalls_mach: i32,
    pti_syscalls_unix: i32,
    pti_csw: i32,
    pti_threadnum: i32,
    pti_numrunning: i32,
    pti_priority: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcArchInfo {
    p_cputype: i32,
    p_cpusubtype: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RusageInfoV6 {
    uuid: [u8; 16],
    values: [u64; 51],
}

impl Default for RusageInfoV6 {
    fn default() -> Self {
        Self {
            uuid: [0; 16],
            values: [0; 51],
        }
    }
}

#[repr(C)]
struct XswUsage {
    total: u64,
    avail: u64,
    used: u64,
    pagesize: u32,
    encrypted: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IfData {
    ifi_type: u8,
    ifi_typelen: u8,
    ifi_physical: u8,
    ifi_addrlen: u8,
    ifi_hdrlen: u8,
    ifi_recvquota: u8,
    ifi_xmitquota: u8,
    ifi_unused1: u8,
    ifi_mtu: u32,
    ifi_metric: u32,
    ifi_baudrate: u32,
    ifi_ipackets: u32,
    ifi_ierrors: u32,
    ifi_opackets: u32,
    ifi_oerrors: u32,
    ifi_collisions: u32,
    ifi_ibytes: u32,
    ifi_obytes: u32,
    ifi_imcasts: u32,
    ifi_omcasts: u32,
    ifi_iqdrops: u32,
    ifi_noproto: u32,
    ifi_recvtiming: u32,
    ifi_xmittiming: u32,
    ifi_lastchange: [i32; 2],
    ifi_unused2: u32,
    ifi_hwassist: u32,
    ifi_reserved1: u32,
    ifi_reserved2: u32,
}

#[link(name = "System")]
unsafe extern "C" {
    fn proc_listpids(type_: u32, typeinfo: u32, buffer: *mut libc::c_void, buffersize: i32) -> i32;
    fn proc_pidinfo(
        pid: i32,
        flavor: i32,
        arg: u64,
        buffer: *mut libc::c_void,
        buffersize: i32,
    ) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut libc::c_void, buffersize: u32) -> i32;
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut libc::c_void) -> i32;
}

#[link(name = "System")]
unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn mach_task_self() -> u32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    fn host_processor_info(
        host: u32,
        flavor: i32,
        processor_count: *mut u32,
        processor_info: *mut *mut i32,
        info_count: *mut u32,
    ) -> i32;
    fn vm_deallocate(target_task: u32, address: usize, size: usize) -> i32;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const libc::c_char) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingServices(
        port: u32,
        matching: CFMutableDictionaryRef,
        existing: *mut u32,
    ) -> i32;
    fn IOServiceGetMatchingService(port: u32, matching: CFMutableDictionaryRef) -> u32;
    fn IOIteratorNext(iterator: u32) -> u32;
    fn IOObjectRelease(object: u32) -> i32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: CFStringRef,
        allocator: *const libc::c_void,
        options: u32,
    ) -> CFTypeRef;
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecStaticCodeCreateWithPath(
        path: CFURLRef,
        flags: u32,
        code: *mut *const libc::c_void,
    ) -> i32;
    fn SecCodeCopySigningInformation(
        code: *const libc::c_void,
        flags: u32,
        information: *mut CFDictionaryRef,
    ) -> i32;
    static kSecCodeInfoIdentifier: CFStringRef;
    static kSecCodeInfoTeamIdentifier: CFStringRef;
}

#[derive(Clone, Copy)]
struct PrevProc {
    cpu_ns: u64,
    disk_read: u64,
    disk_write: u64,
    at: Instant,
}

pub struct MacPlatform;

impl MacPlatform {
    pub fn new() -> Self {
        Self
    }
}

impl Default for MacPlatform {
    fn default() -> Self {
        Self
    }
}

impl Platform for MacPlatform {
    fn name(&self) -> &'static str {
        "macOS"
    }

    fn capabilities(&self) -> CapabilitySet {
        let gpu = iokit::gpu_stats().is_some();
        let battery = iokit::battery_stats().is_some();
        CapabilitySet {
            helper_installed: false,
            helper_detail: "Privileged helper not installed; process details are user-level only"
                .to_string(),
            gpu,
            battery,
            translation_detection: true,
            notes: vec![
                "No runtime CLI is used".to_string(),
                "Rosetta detection uses PROC_PIDARCHINFO and a Mach-O header fallback".to_string(),
            ],
        }
    }

    fn process_source(&self) -> Box<dyn ProcessSource> {
        Box::new(MacProcessSource::new())
    }

    fn system_source(&self) -> Box<dyn SystemSource> {
        Box::new(MacSystemSource::new())
    }
}

pub struct MacProcessSource {
    previous: HashMap<ProcessKey, PrevProc>,
    signature_cache: Arc<Mutex<HashMap<String, FieldState<SignatureInfo>>>>,
    signature_tx: mpsc::Sender<String>,
    signature_pending: HashSet<String>,
    users: HashMap<u32, String>,
    host_cpu_type: i32,
}

impl MacProcessSource {
    pub fn new() -> Self {
        let signature_cache: Arc<Mutex<HashMap<String, FieldState<SignatureInfo>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (signature_tx, signature_rx) = mpsc::channel::<String>();
        let worker_cache = signature_cache.clone();
        thread::Builder::new()
            .name("uninformer-signature-checker".into())
            .spawn(move || {
                for path in signature_rx {
                    let value = signature_for_path(&path);
                    worker_cache.lock().unwrap().insert(path, value);
                }
            })
            .expect("spawn signature checker");
        Self {
            previous: HashMap::new(),
            signature_cache,
            signature_tx,
            signature_pending: HashSet::new(),
            users: HashMap::new(),
            host_cpu_type: sysctl_i32(b"hw.cputype").unwrap_or(0),
        }
    }

    fn user_name(&mut self, uid: u32) -> String {
        if let Some(name) = self.users.get(&uid) {
            return name.clone();
        }
        let name = user_name_for_uid(uid).unwrap_or_else(|| format!("uid {uid}"));
        self.users.insert(uid, name.clone());
        name
    }

    fn signature(&mut self, path: &str) -> FieldState<SignatureInfo> {
        if let Some(cached) = self.signature_cache.lock().unwrap().get(path) {
            return cached.clone();
        }
        if self.signature_pending.insert(path.to_string()) {
            let _ = self.signature_tx.send(path.to_string());
        }
        FieldState::Unavailable("Signature check in progress".to_string())
    }

    fn arch(&self, pid: i32, exe: &FieldState<String>) -> FieldState<ArchInfo> {
        let mut info = ProcArchInfo::default();
        let size = std::mem::size_of::<ProcArchInfo>() as i32;
        let result = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDARCHINFO,
                0,
                &mut info as *mut _ as *mut libc::c_void,
                size,
            )
        };
        if result == size {
            return FieldState::Value(arch_info(info.p_cputype, self.host_cpu_type, None));
        }
        if let FieldState::Value(path) = exe {
            if let Some(cputype) = macho_cputype(path) {
                return FieldState::Value(arch_info(
                    cputype,
                    self.host_cpu_type,
                    Some(path.clone()),
                ));
            }
        }
        FieldState::Unavailable("Architecture information is not readable for this process".into())
    }
}

impl Default for MacProcessSource {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessSource for MacProcessSource {
    fn sample(&mut self, now: Instant) -> Vec<ProcessRecord> {
        let pids = list_pids();
        let mut rows = Vec::with_capacity(pids.len());
        let mut next_previous = HashMap::with_capacity(pids.len());

        for pid in pids {
            let mut bsd = ProcBsdInfo::default();
            let bsd_size = std::mem::size_of::<ProcBsdInfo>() as i32;
            let bsd_result = unsafe {
                proc_pidinfo(
                    pid,
                    PROC_PIDTBSDINFO,
                    0,
                    &mut bsd as *mut _ as *mut libc::c_void,
                    bsd_size,
                )
            };
            if bsd_result != bsd_size {
                continue;
            }

            let mut task = ProcTaskInfo::default();
            let task_size = std::mem::size_of::<ProcTaskInfo>() as i32;
            let task_result = unsafe {
                proc_pidinfo(
                    pid,
                    PROC_PIDTASKINFO,
                    0,
                    &mut task as *mut _ as *mut libc::c_void,
                    task_size,
                )
            };
            let task = if task_result == task_size {
                Some(task)
            } else {
                None
            };

            let mut rusage = RusageInfoV6::default();
            let rusage_result = unsafe {
                proc_pid_rusage(
                    pid,
                    RUSAGE_INFO_V6,
                    &mut rusage as *mut _ as *mut libc::c_void,
                )
            };
            let rusage = if rusage_result == 0 {
                Some(rusage)
            } else {
                None
            };

            let key = ProcessKey {
                pid: pid as u32,
                start: bsd.pbi_start_tvsec,
            };
            let name = c_array_to_string(&bsd.pbi_name)
                .or_else(|| c_array_to_string(&bsd.pbi_comm))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("pid {pid}"));

            let exe = match pid_path(pid) {
                Some(path) => FieldState::Value(path),
                None => FieldState::Unavailable(
                    "Executable path is not readable (other user or protected process)".into(),
                ),
            };

            let cpu_ns = rusage
                .map(|r| r.values[0].saturating_add(r.values[1]))
                .filter(|value| *value > 0)
                .unwrap_or_else(|| {
                    task.map(|t| t.pti_total_user.saturating_add(t.pti_total_system))
                        .unwrap_or(0)
                });
            let memory_bytes = rusage
                .map(|r| r.values[7])
                .filter(|value| *value > 0)
                .or_else(|| task.map(|t| t.pti_resident_size))
                .unwrap_or(0);
            let disk_read = rusage.map(|r| r.values[16]).unwrap_or(0);
            let disk_write = rusage.map(|r| r.values[17]).unwrap_or(0);
            let threads = task.map(|t| t.pti_threadnum.max(0) as u32).unwrap_or(0);

            let (cpu_percent, disk_read_bps, disk_write_bps) =
                if let Some(previous) = self.previous.get(&key) {
                    let elapsed = now.duration_since(previous.at).as_secs_f64();
                    if elapsed > 0.0 {
                        let cpu_delta = cpu_ns.saturating_sub(previous.cpu_ns);
                        let read_delta = disk_read.saturating_sub(previous.disk_read);
                        let write_delta = disk_write.saturating_sub(previous.disk_write);
                        (
                            (cpu_delta as f64 / 1_000_000_000.0 / elapsed * 100.0) as f32,
                            (read_delta as f64 / elapsed) as f32,
                            (write_delta as f64 / elapsed) as f32,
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
                    cpu_ns,
                    disk_read,
                    disk_write,
                    at: now,
                },
            );

            let signature = match &exe {
                FieldState::Value(path) => self.signature(path),
                FieldState::Unavailable(reason) => FieldState::Unavailable(reason.clone()),
            };
            let arch = self.arch(pid, &exe);

            rows.push(ProcessRecord {
                key,
                ppid: bsd.pbi_ppid,
                name,
                exe,
                user: self.user_name(bsd.pbi_uid),
                uid: bsd.pbi_uid,
                state: process_state(bsd.pbi_status),
                cpu_percent,
                cpu_time_ns: cpu_ns,
                memory_bytes,
                threads,
                disk_read_bps,
                disk_write_bps,
                signature,
                arch,
                start_time_secs: bsd.pbi_start_tvsec,
            });
        }

        self.previous = next_previous;
        rows
    }
}

pub struct MacSystemSource {
    previous_cores: Vec<[u64; 4]>,
    previous_disk: Option<(u64, u64, Instant)>,
    previous_net: Option<(u64, u64, Instant)>,
}

impl MacSystemSource {
    pub fn new() -> Self {
        Self {
            previous_cores: Vec::new(),
            previous_disk: None,
            previous_net: None,
        }
    }
}

impl Default for MacSystemSource {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemSource for MacSystemSource {
    fn sample(&mut self) -> SystemSample {
        let now = Instant::now();
        let (cpu_percent, per_core) = self.cpu();
        let (mem_total, mem_used, swap_total, swap_used) = memory();
        let (load1, load5, load15) = load_average();
        let uptime_secs = uptime_secs();
        let cpu_brand = sysctl_string(b"machdep.cpu.brand_string")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| sysctl_string(b"hw.model").unwrap_or_default());

        let (disk_read, disk_write) = iokit::disk_bytes().unwrap_or((0, 0));
        let (disk_read_bps, disk_write_bps) =
            rate_pair(&mut self.previous_disk, disk_read, disk_write, now);
        let (net_rx, net_tx) = network_bytes();
        let (net_rx_bps, net_tx_bps) = rate_pair(&mut self.previous_net, net_rx, net_tx, now);

        let gpu = iokit::gpu_stats();
        let battery = iokit::battery_stats();

        SystemSample {
            cpu_percent,
            per_core,
            cpu_brand,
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
            gpu_name: gpu.as_ref().and_then(|gpu| gpu.0.clone()),
            gpu_percent: gpu.as_ref().map(|gpu| gpu.1),
            gpu_mem_used: gpu.as_ref().and_then(|gpu| gpu.2),
            gpu_mem_total: gpu.as_ref().and_then(|gpu| gpu.3),
            battery_percent: battery.map(|battery| battery.0),
            battery_charging: battery.map(|battery| battery.1),
        }
    }
}

impl MacSystemSource {
    fn cpu(&mut self) -> (f32, Vec<f32>) {
        let mut processor_count = 0u32;
        let mut info: *mut i32 = ptr::null_mut();
        let mut info_count = 0u32;
        let result = unsafe {
            host_processor_info(
                mach_host_self(),
                PROCESSOR_CPU_LOAD_INFO,
                &mut processor_count,
                &mut info,
                &mut info_count,
            )
        };
        if result != 0 || info.is_null() {
            return (0.0, Vec::new());
        }

        let mut cores = Vec::with_capacity(processor_count as usize);
        let mut current = Vec::with_capacity(processor_count as usize);
        for index in 0..processor_count as usize {
            let base = index * 4;
            let ticks = unsafe {
                [
                    *info.add(base) as u64,
                    *info.add(base + 1) as u64,
                    *info.add(base + 2) as u64,
                    *info.add(base + 3) as u64,
                ]
            };
            let percent = if let Some(previous) = self.previous_cores.get(index) {
                let user = ticks[0].saturating_sub(previous[0]);
                let system = ticks[1].saturating_sub(previous[1]);
                let idle = ticks[2].saturating_sub(previous[2]);
                let nice = ticks[3].saturating_sub(previous[3]);
                let total = user + system + idle + nice;
                if total > 0 {
                    ((total.saturating_sub(idle)) as f64 / total as f64 * 100.0) as f32
                } else {
                    0.0
                }
            } else {
                0.0
            };
            cores.push(percent);
            current.push(ticks);
        }
        unsafe {
            vm_deallocate(
                mach_task_self(),
                info as usize,
                info_count as usize * std::mem::size_of::<i32>(),
            );
        }
        self.previous_cores = current;
        let average = if cores.is_empty() {
            0.0
        } else {
            cores.iter().sum::<f32>() / cores.len() as f32
        };
        (average, cores)
    }
}

fn rate_pair(
    previous: &mut Option<(u64, u64, Instant)>,
    first: u64,
    second: u64,
    now: Instant,
) -> (f64, f64) {
    let rates = if let Some((old_first, old_second, at)) = previous {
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
    rates
}

fn list_pids() -> Vec<i32> {
    let mut buffer = vec![0i32; 8192];
    let bytes = unsafe {
        proc_listpids(
            PROC_ALL_PIDS as u32,
            0,
            buffer.as_mut_ptr() as *mut libc::c_void,
            (buffer.len() * std::mem::size_of::<i32>()) as i32,
        )
    };
    if bytes <= 0 {
        return Vec::new();
    }
    let count = (bytes as usize / std::mem::size_of::<i32>()).min(buffer.len());
    buffer.truncate(count);
    buffer.into_iter().filter(|pid| *pid > 0).collect()
}

fn pid_path(pid: i32) -> Option<String> {
    let mut buffer = vec![0u8; 4096];
    let result = unsafe {
        proc_pidpath(
            pid,
            buffer.as_mut_ptr() as *mut libc::c_void,
            buffer.len() as u32,
        )
    };
    if result <= 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(result as usize);
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned())
}

fn c_array_to_string(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    if end == 0 {
        None
    } else {
        Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
    }
}

fn process_state(status: u32) -> ProcessState {
    match status {
        1 => ProcessState::Idle,
        2 => ProcessState::Running,
        3 => ProcessState::Sleeping,
        4 => ProcessState::Stopped,
        5 => ProcessState::Zombie,
        _ => ProcessState::Unknown,
    }
}

fn user_name_for_uid(uid: u32) -> Option<String> {
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut buffer = vec![0i8; 4096];
        let mut result: *mut libc::passwd = ptr::null_mut();
        let status = libc::getpwuid_r(
            uid,
            &mut pwd,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        );
        if status != 0 || result.is_null() {
            return None;
        }
        let name = CStr::from_ptr(pwd.pw_name).to_string_lossy().into_owned();
        (!name.is_empty()).then_some(name)
    }
}

fn sysctl_raw(name: &[u8]) -> Option<Vec<u8>> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut size = 0usize;
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            ptr::null_mut(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if result != 0 || size == 0 {
        return None;
    }
    let mut buffer = vec![0u8; size];
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    buffer.truncate(size);
    Some(buffer)
}

fn sysctl_i32(name: &[u8]) -> Option<i32> {
    let buffer = sysctl_raw(name)?;
    if buffer.len() < 4 {
        return None;
    }
    Some(i32::from_ne_bytes([
        buffer[0], buffer[1], buffer[2], buffer[3],
    ]))
}

fn sysctl_u64(name: &[u8]) -> Option<u64> {
    let buffer = sysctl_raw(name)?;
    if buffer.len() < 8 {
        return None;
    }
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buffer[..8]);
    Some(u64::from_ne_bytes(bytes))
}

fn sysctl_string(name: &[u8]) -> Option<String> {
    let buffer = sysctl_raw(name)?;
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned())
}

fn memory() -> (u64, u64, u64, u64) {
    let total = sysctl_u64(b"hw.memsize").unwrap_or(0);
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    let mut statistics: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count =
        (std::mem::size_of::<libc::vm_statistics64>() / std::mem::size_of::<i32>()) as u32;
    let result = unsafe {
        host_statistics64(
            mach_host_self(),
            HOST_VM_INFO64,
            &mut statistics as *mut _ as *mut i32,
            &mut count,
        )
    };
    let used = if result == 0 {
        let free = (statistics.free_count as u64)
            .saturating_add(statistics.speculative_count as u64)
            .saturating_mul(page_size);
        total.saturating_sub(free)
    } else {
        0
    };

    let mut swap = XswUsage {
        total: 0,
        avail: 0,
        used: 0,
        pagesize: 0,
        encrypted: 0,
    };
    let mut size = std::mem::size_of::<XswUsage>();
    let swap_name = std::ffi::CString::new("vm.swapusage").unwrap();
    let swap_result = unsafe {
        libc::sysctlbyname(
            swap_name.as_ptr(),
            &mut swap as *mut _ as *mut libc::c_void,
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    let (swap_total, swap_used) = if swap_result == 0 {
        (swap.total, swap.used)
    } else {
        (0, 0)
    };
    (total, used, swap_total, swap_used)
}

fn load_average() -> (f64, f64, f64) {
    let mut values = [0.0f64; 3];
    let count = unsafe { libc::getloadavg(values.as_mut_ptr(), 3) };
    if count < 3 {
        (0.0, 0.0, 0.0)
    } else {
        (values[0], values[1], values[2])
    }
}

fn uptime_secs() -> u64 {
    let mut boot = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of::<libc::timeval>();
    let boot_name = std::ffi::CString::new("kern.boottime").unwrap();
    let result = unsafe {
        libc::sysctlbyname(
            boot_name.as_ptr(),
            &mut boot as *mut _ as *mut libc::c_void,
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return 0;
    }
    let now = unsafe { libc::time(ptr::null_mut()) };
    (now - boot.tv_sec).max(0) as u64
}

fn network_bytes() -> (u64, u64) {
    let mut interfaces: *mut libc::ifaddrs = ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut interfaces) } != 0 {
        return (0, 0);
    }
    let mut rx = 0u64;
    let mut tx = 0u64;
    let mut current = interfaces;
    while !current.is_null() {
        unsafe {
            let interface = &*current;
            let flags = interface.ifa_flags as u32;
            if interface.ifa_addr.is_null()
                || (*interface.ifa_addr).sa_family as u8 != AF_LINK
                || flags & IFF_LOOPBACK != 0
                || flags & IFF_UP == 0
                || interface.ifa_data.is_null()
            {
                current = interface.ifa_next;
                continue;
            }
            let data = &*(interface.ifa_data as *const IfData);
            rx = rx.saturating_add(data.ifi_ibytes as u64);
            tx = tx.saturating_add(data.ifi_obytes as u64);
            current = interface.ifa_next;
        }
    }
    unsafe { libc::freeifaddrs(interfaces) };
    (rx, tx)
}

fn arch_info(cputype: i32, host_cpu: i32, detail: Option<String>) -> ArchInfo {
    let label = match cputype as u32 {
        0x0100_000c => "arm64",
        0x0100_0007 => "x86_64",
        7 => "i386",
        12 => "arm",
        0x0100_0012 => "ppc64",
        18 => "ppc",
        _ => "unknown",
    };
    let translated = host_cpu as u32 == 0x0100_000c && cputype as u32 == 0x0100_0007;
    ArchInfo {
        label: label.to_string(),
        translated,
        detail: if translated {
            Some(detail.unwrap_or_else(|| "Rosetta".to_string()))
        } else {
            detail
        },
    }
}

fn macho_cputype(path: &str) -> Option<i32> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 8 {
        return None;
    }
    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    match magic {
        0xfeedfacf | 0xfeedface => {
            let cputype = i32::from_le_bytes([data[4], data[5], data[6], data[7]]);
            Some(cputype)
        }
        // Fat binary: inspect the first architecture, which is what the
        // kernel would normally select for this process.
        0xcafebabe | 0xbebafeca => {
            if data.len() < 12 {
                return None;
            }
            let cputype = i32::from_be_bytes([data[8], data[9], data[10], data[11]]);
            Some(cputype)
        }
        _ => None,
    }
}

fn signature_for_path(path: &str) -> FieldState<SignatureInfo> {
    if path.is_empty() {
        return FieldState::Unavailable("No executable path".to_string());
    }
    let bytes = path.as_bytes();
    let url = unsafe {
        CFURLCreateFromFileSystemRepresentation(
            kCFAllocatorDefault,
            bytes.as_ptr(),
            bytes.len() as isize,
            0,
        )
    };
    if url.is_null() {
        return FieldState::Unavailable("Unable to create a code URL".to_string());
    }
    let mut code: *const libc::c_void = ptr::null();
    let create = unsafe { SecStaticCodeCreateWithPath(url, 0, &mut code) };
    unsafe { CFRelease(url as CFTypeRef) };
    if create != 0 || code.is_null() {
        return FieldState::Unavailable("Code signature is not readable".to_string());
    }

    let mut info: CFDictionaryRef = ptr::null();
    let info_result = unsafe { SecCodeCopySigningInformation(code, 0, &mut info) };
    let mut identifier = None;
    let mut team = None;
    if info_result == 0 && !info.is_null() {
        identifier = cf_string_value(info, unsafe { kSecCodeInfoIdentifier });
        team = cf_string_value(info, unsafe { kSecCodeInfoTeamIdentifier });
        unsafe { CFRelease(info as CFTypeRef) };
    }
    unsafe { CFRelease(code as CFTypeRef) };

    FieldState::Value(SignatureInfo {
        signed: identifier.is_some(),
        identifier,
        team,
    })
}

fn cf_string_value(dictionary: CFDictionaryRef, key: CFStringRef) -> Option<String> {
    if dictionary.is_null() || key.is_null() {
        return None;
    }
    let value = unsafe { CFDictionaryGetValue(dictionary, key as *const libc::c_void) };
    if value.is_null()
        || unsafe { CFGetTypeID(value as CFTypeRef) }
            != unsafe { core_foundation_sys::string::CFStringGetTypeID() }
    {
        return None;
    }
    let mut buffer = [0i8; 512];
    let ok = unsafe {
        CFStringGetCString(
            value as CFStringRef,
            buffer.as_mut_ptr(),
            buffer.len() as isize,
            kCFStringEncodingUTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}

mod iokit {
    use super::*;

    pub fn disk_bytes() -> Option<(u64, u64)> {
        let mut iterator = 0u32;
        let matching =
            unsafe { IOServiceMatching(b"IOBlockStorageDriver\0".as_ptr() as *const libc::c_char) };
        if matching.is_null() {
            return None;
        }
        let result = unsafe { IOServiceGetMatchingServices(0, matching, &mut iterator) };
        if result != 0 {
            return None;
        }
        let mut read = 0u64;
        let mut write = 0u64;
        loop {
            let entry = unsafe { IOIteratorNext(iterator) };
            if entry == 0 {
                break;
            }
            if let Some(statistics) = property(entry, "Statistics") {
                if cf_is_dictionary(statistics) {
                    read = read.saturating_add(
                        cf_number(statistics as CFDictionaryRef, "Bytes (Read)").unwrap_or(0)
                            as u64,
                    );
                    write = write.saturating_add(
                        cf_number(statistics as CFDictionaryRef, "Bytes (Write)").unwrap_or(0)
                            as u64,
                    );
                }
                unsafe { CFRelease(statistics) };
            }
            unsafe { IOObjectRelease(entry) };
        }
        unsafe { IOObjectRelease(iterator) };
        Some((read, write))
    }

    pub fn gpu_stats() -> Option<(Option<String>, f32, Option<u64>, Option<u64>)> {
        let mut iterator = 0u32;
        let matching =
            unsafe { IOServiceMatching(b"IOAccelerator\0".as_ptr() as *const libc::c_char) };
        if matching.is_null() {
            return None;
        }
        if unsafe { IOServiceGetMatchingServices(0, matching, &mut iterator) } != 0 {
            return None;
        }
        let mut found = None;
        loop {
            let entry = unsafe { IOIteratorNext(iterator) };
            if entry == 0 {
                break;
            }
            if found.is_none() {
                if let Some(statistics) = property(entry, "PerformanceStatistics") {
                    if cf_is_dictionary(statistics) {
                        let percent =
                            cf_number(statistics as CFDictionaryRef, "Device Utilization %")
                                .or_else(|| {
                                    cf_number(
                                        statistics as CFDictionaryRef,
                                        "Renderer Utilization %",
                                    )
                                })
                                .map(|value| value as f32)
                                .unwrap_or(0.0);
                        let used = cf_number(statistics as CFDictionaryRef, "In use system memory")
                            .map(|value| value as u64);
                        let total = cf_number(statistics as CFDictionaryRef, "Alloc system memory")
                            .map(|value| value as u64);
                        let name = property_string(entry, "model");
                        found = Some((name, percent, used, total));
                    }
                    unsafe { CFRelease(statistics) };
                }
            }
            unsafe { IOObjectRelease(entry) };
        }
        unsafe { IOObjectRelease(iterator) };
        found
    }

    pub fn battery_stats() -> Option<(u8, bool)> {
        let service = unsafe {
            IOServiceGetMatchingService(
                0,
                IOServiceMatching(b"AppleSmartBattery\0".as_ptr() as *const libc::c_char),
            )
        };
        if service == 0 {
            return None;
        }
        let current = property(service, "CurrentCapacity").and_then(|value| {
            let result = cf_number_value(value);
            unsafe { CFRelease(value) };
            result
        });
        let maximum = property(service, "MaxCapacity").and_then(|value| {
            let result = cf_number_value(value);
            unsafe { CFRelease(value) };
            result
        });
        let charging = property(service, "IsCharging").and_then(|value| {
            let result =
                if unsafe { CFGetTypeID(value as CFTypeRef) } == unsafe { CFBooleanGetTypeID() } {
                    Some(unsafe { CFBooleanGetValue(value as CFBooleanRef) })
                } else {
                    None
                };
            unsafe { CFRelease(value) };
            result
        });
        unsafe { IOObjectRelease(service) };
        let maximum = maximum.filter(|value| *value > 0)?;
        let percent =
            ((current.unwrap_or(0) as f64 / maximum as f64) * 100.0).clamp(0.0, 100.0) as u8;
        Some((percent, charging.unwrap_or(false)))
    }
}

fn cf_key(key: &str) -> CFStringRef {
    unsafe {
        CFStringCreateWithCString(
            kCFAllocatorDefault,
            key.as_ptr() as *const libc::c_char,
            kCFStringEncodingUTF8 as u32,
        )
    }
}

fn property(entry: u32, key: &str) -> Option<CFTypeRef> {
    let key = cf_key(&format!("{key}\0"));
    if key.is_null() {
        return None;
    }
    let value = unsafe { IORegistryEntryCreateCFProperty(entry, key, ptr::null(), 0) };
    unsafe { CFRelease(key as CFTypeRef) };
    (!value.is_null()).then_some(value)
}

fn property_string(entry: u32, key: &str) -> Option<String> {
    let value = property(entry, key)?;
    let result = cf_string_from_ref(value);
    unsafe { CFRelease(value) };
    result
}

fn cf_string_from_ref(value: CFTypeRef) -> Option<String> {
    if value.is_null()
        || unsafe { CFGetTypeID(value) }
            != unsafe { core_foundation_sys::string::CFStringGetTypeID() }
    {
        return None;
    }
    let mut buffer = [0i8; 512];
    let ok = unsafe {
        CFStringGetCString(
            value as CFStringRef,
            buffer.as_mut_ptr(),
            buffer.len() as isize,
            kCFStringEncodingUTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn cf_is_dictionary(value: CFTypeRef) -> bool {
    !value.is_null() && unsafe { CFGetTypeID(value) } == unsafe { CFDictionaryGetTypeID() }
}

fn cf_number(dictionary: CFDictionaryRef, key: &str) -> Option<i64> {
    let key = cf_key(&format!("{key}\0"));
    if key.is_null() {
        return None;
    }
    let value = unsafe { CFDictionaryGetValue(dictionary, key as *const libc::c_void) };
    unsafe { CFRelease(key as CFTypeRef) };
    if value.is_null()
        || unsafe { CFGetTypeID(value as CFTypeRef) } != unsafe { CFNumberGetTypeID() }
    {
        return None;
    }
    Some(cf_number_value(value as CFTypeRef).unwrap_or(0))
}

fn cf_number_value(value: CFTypeRef) -> Option<i64> {
    let mut number = 0i64;
    let ok = unsafe {
        CFNumberGetValue(
            value as CFNumberRef,
            kCFNumberSInt64Type,
            &mut number as *mut _ as *mut libc::c_void,
        )
    };
    ok.then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn process_sample_contains_self_with_real_values() {
        let mut source = MacProcessSource::new();
        let _ = source.sample(Instant::now());
        std::thread::sleep(Duration::from_millis(50));
        let rows = source.sample(Instant::now());
        assert!(!rows.is_empty(), "process list must not be empty");
        let self_pid = unsafe { libc::getpid() } as u32;
        let current = rows
            .iter()
            .find(|row| row.key.pid == self_pid)
            .expect("current process must be in its own process list");
        assert!(current.memory_bytes > 0, "resident memory must be readable");
        assert!(current.threads > 0, "thread count must be readable");
        assert!(
            current.arch.value().is_some(),
            "architecture must be readable for the current process"
        );
    }

    #[test]
    fn system_sample_has_kernel_backed_values() {
        let mut source = MacSystemSource::new();
        std::thread::sleep(Duration::from_millis(50));
        let sample = source.sample();
        assert!(sample.mem_total > 0, "physical memory must be readable");
        assert!(sample.mem_used > 0, "used memory must be readable");
        assert!(!sample.per_core.is_empty(), "per-core CPU stats must exist");
        assert!(!sample.cpu_brand.is_empty(), "CPU brand must be readable");
        assert!(sample.uptime_secs > 0, "uptime must be readable");
    }
}
