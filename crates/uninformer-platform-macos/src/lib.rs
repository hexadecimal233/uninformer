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
    ArchInfo, CapabilitySet, DiskRecord, DiskSnapshot, EnvVar, FieldState, GpuRecord, GpuSnapshot,
    HandleRecord, HardwareNode, MemoryRegion, ModuleRecord, NetworkFlow, NetworkInterface,
    NetworkSnapshot, ProcessAction, ProcessDetails, ProcessKey, ProcessRecord, ProcessState,
    SensorRecord, SensorSnapshot, ServiceRecord, ServiceSnapshot, SignatureInfo,
    SourceKeyValue, SourceState, SourceStatus, SystemSample, ThreadRecord, ACTION_KILL,
    ACTION_PRIORITY, ACTION_QOS, ACTION_RESUME, ACTION_SUSPEND,
};
use uninformer_platform::{
    DiskSource, GpuSource, NetworkSource, Platform, ProcessSource, SensorSource, ServiceSource,
    SystemSource,
};

const PROC_ALL_PIDS: i32 = 1;
const PROC_PIDTBSDINFO: i32 = 3;
const PROC_PIDTASKINFO: i32 = 4;
const PROC_PIDARCHINFO: i32 = 19;
const PROC_PIDLISTTHREADS: i32 = 6;
const PROC_PIDTHREADINFO: i32 = 5;
const PROC_PIDREGIONPATHINFO: i32 = 8;
const PROC_PIDVNODEPATHINFO: i32 = 9;
const PROC_PIDLISTFDS: i32 = 1;
const PROC_PIDFDVNODEPATHINFO: i32 = 2;
const PROC_PIDFDSOCKETINFO: i32 = 3;
const PROC_PIDFDPIPEINFO: i32 = 6;
const RUSAGE_INFO_V6: i32 = 6;
const KERN_PROCARGS2: i32 = 49;
const MAXPATHLEN: usize = 1024;
const PROC_FDTYPE_VNODE: u32 = 1;
const PROC_FDTYPE_SOCKET: u32 = 2;
const PROC_FDTYPE_PIPE: u32 = 6;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 30;
const SOCKINFO_TCP: i32 = 2;
const SOCKINFO_IN: i32 = 1;

const HOST_VM_INFO64: i32 = 4;
const PROCESSOR_CPU_LOAD_INFO: i32 = 2;

const AF_LINK: u8 = 18;
const IFF_LOOPBACK: u32 = 0x8;
const IFF_UP: u32 = 0x1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VinfoStat {
    vst_dev: u32,
    vst_mode: u16,
    vst_nlink: u16,
    vst_ino: u64,
    vst_uid: u32,
    vst_gid: u32,
    vst_atime: i64,
    vst_atimensec: i64,
    vst_mtime: i64,
    vst_mtimensec: i64,
    vst_ctime: i64,
    vst_ctimensec: i64,
    vst_birthtime: i64,
    vst_birthtimensec: i64,
    vst_size: i64,
    vst_blocks: i64,
    vst_blksize: i32,
    vst_flags: u32,
    vst_gen: u32,
    vst_rdev: u32,
    vst_qspare: [i64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VnodeInfo {
    vi_stat: VinfoStat,
    vi_type: i32,
    vi_pad: i32,
    vi_fsid: [i32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VnodeInfoPath {
    vip_vi: VnodeInfo,
    vip_path: [u8; MAXPATHLEN],
}

impl Default for VnodeInfoPath {
    fn default() -> Self {
        Self {
            vip_vi: VnodeInfo::default(),
            vip_path: [0; MAXPATHLEN],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcVnodePathInfo {
    pvi_cdir: VnodeInfoPath,
    pvi_rdir: VnodeInfoPath,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcThreadInfo {
    pth_user_time: u64,
    pth_system_time: u64,
    pth_cpu_usage: i32,
    pth_policy: i32,
    pth_run_state: i32,
    pth_flags: i32,
    pth_sleep_time: i32,
    pth_curpri: i32,
    pth_priority: i32,
    pth_maxpriority: i32,
    pth_name: [u8; 64],
}

impl Default for ProcThreadInfo {
    fn default() -> Self {
        Self {
            pth_user_time: 0,
            pth_system_time: 0,
            pth_cpu_usage: 0,
            pth_policy: 0,
            pth_run_state: 0,
            pth_flags: 0,
            pth_sleep_time: 0,
            pth_curpri: 0,
            pth_priority: 0,
            pth_maxpriority: 0,
            pth_name: [0; 64],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcRegionInfo {
    pri_protection: u32,
    pri_max_protection: u32,
    pri_inheritance: u32,
    pri_flags: u32,
    pri_offset: u64,
    pri_behavior: u32,
    pri_user_wired_count: u32,
    pri_user_tag: u32,
    pri_pages_resident: u32,
    pri_pages_shared_now_private: u32,
    pri_pages_swapped_out: u32,
    pri_pages_dirtied: u32,
    pri_ref_count: u32,
    pri_shadow_depth: u32,
    pri_share_mode: u32,
    pri_private_pages_resident: u32,
    pri_shared_pages_resident: u32,
    pri_obj_id: u32,
    pri_depth: u32,
    pri_address: u64,
    pri_size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcRegionWithPathInfo {
    prp_prinfo: ProcRegionInfo,
    prp_vip: VnodeInfoPath,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcFileInfo {
    fi_openflags: u32,
    fi_status: u32,
    fi_offset: i64,
    fi_type: i32,
    fi_guardflags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcFdInfo {
    proc_fd: i32,
    proc_fdtype: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VnodeFdInfoWithPath {
    pfi: ProcFileInfo,
    pvip: VnodeInfoPath,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SockbufInfo {
    sbi_cc: u32,
    sbi_hiwat: u32,
    sbi_mbcnt: u32,
    sbi_mbmax: u32,
    sbi_lowat: u32,
    sbi_flags: i16,
    sbi_timeo: i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SocketInfo {
    soi_stat: VinfoStat,
    soi_so: u64,
    soi_pcb: u64,
    soi_type: i32,
    soi_protocol: i32,
    soi_family: i32,
    soi_options: i16,
    soi_linger: i16,
    soi_state: i16,
    soi_qlen: i16,
    soi_incqlen: i16,
    soi_qlimit: i16,
    soi_timeo: i16,
    soi_error: u16,
    soi_oobmark: u32,
    soi_rcv: SockbufInfo,
    soi_snd: SockbufInfo,
    soi_kind: i32,
    rfu_1: u32,
    soi_proto: [u8; 528],
}

impl Default for SocketInfo {
    fn default() -> Self {
        Self {
            soi_stat: VinfoStat::default(),
            soi_so: 0,
            soi_pcb: 0,
            soi_type: 0,
            soi_protocol: 0,
            soi_family: 0,
            soi_options: 0,
            soi_linger: 0,
            soi_state: 0,
            soi_qlen: 0,
            soi_incqlen: 0,
            soi_qlimit: 0,
            soi_timeo: 0,
            soi_error: 0,
            soi_oobmark: 0,
            soi_rcv: SockbufInfo::default(),
            soi_snd: SockbufInfo::default(),
            soi_kind: 0,
            rfu_1: 0,
            soi_proto: [0; 528],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SocketFdInfo {
    pfi: ProcFileInfo,
    psi: SocketInfo,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PipeInfo {
    pipe_stat: VinfoStat,
    pipe_handle: u64,
    pipe_peerhandle: u64,
    pipe_status: i32,
    rfu_1: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PipeFdInfo {
    pfi: ProcFileInfo,
    pipeinfo: PipeInfo,
}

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

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBundleCreate(
        allocator: *const libc::c_void,
        bundle_url: CFURLRef,
    ) -> *const libc::c_void;
    fn CFBundleGetIdentifier(bundle: *const libc::c_void) -> CFStringRef;
}

type LaunchData = *mut libc::c_void;
type LaunchIterator = extern "C" fn(LaunchData, *const libc::c_char, *mut libc::c_void);

#[link(name = "System")]
unsafe extern "C" {
    fn launch_msg(request: LaunchData) -> LaunchData;
    fn launch_data_new_string(value: *const libc::c_char) -> LaunchData;
    fn launch_data_get_type(value: LaunchData) -> i32;
    fn launch_data_dict_iterate(
        dictionary: LaunchData,
        iterator: LaunchIterator,
        context: *mut libc::c_void,
    );
    fn launch_data_dict_lookup(dictionary: LaunchData, key: *const libc::c_char) -> LaunchData;
    fn launch_data_get_integer(value: LaunchData) -> i64;
    fn launch_data_get_string(value: LaunchData) -> *const libc::c_char;
    fn launch_data_free(value: LaunchData);
}

#[derive(Clone, Debug)]
struct LaunchJob {
    label: String,
    pid: Option<u32>,
    program: Option<String>,
    session: Option<String>,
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
            helper_detail: "Privileged helper not installed"
                .to_string(),
            gpu,
            battery,
            translation_detection: true,
            smart: false,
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

    fn process_details(&self, key: ProcessKey) -> ProcessDetails {
        process_details_impl(key)
    }

    fn process_action(&self, key: ProcessKey, action: ProcessAction) -> Result<(), String> {
        process_action_impl(key, action)
    }

    fn network_source(&self) -> Box<dyn NetworkSource> {
        Box::new(MacNetworkSource::new())
    }

    fn service_source(&self) -> Box<dyn ServiceSource> {
        Box::new(MacServiceSource)
    }

    fn disk_source(&self) -> Box<dyn DiskSource> {
        Box::new(MacDiskSource::new())
    }

    fn gpu_source(&self) -> Box<dyn GpuSource> {
        Box::new(MacGpuSource)
    }

    fn sensor_source(&self) -> Box<dyn SensorSource> {
        Box::new(MacSensorSource)
    }
}

pub struct MacProcessSource {
    previous: HashMap<ProcessKey, PrevProc>,
    signature_cache: Arc<Mutex<HashMap<String, FieldState<SignatureInfo>>>>,
    signature_tx: mpsc::Sender<String>,
    signature_pending: HashSet<String>,
    users: HashMap<u32, String>,
    host_cpu_type: i32,
    launchd_labels: HashMap<u32, String>,
    launchd_refresh: Instant,
    bundle_cache: HashMap<String, FieldState<String>>,
    cmdline_cache: HashMap<ProcessKey, FieldState<Vec<String>>>,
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
            launchd_labels: HashMap::new(),
            launchd_refresh: Instant::now() - std::time::Duration::from_secs(60),
            bundle_cache: HashMap::new(),
            cmdline_cache: HashMap::new(),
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
        if now.duration_since(self.launchd_refresh) >= std::time::Duration::from_secs(10) {
            self.launchd_refresh = now;
            if let Ok(labels) = launchd_pid_labels() {
                self.launchd_labels = labels;
            }
        }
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

            let cmdline = if let Some(cached) = self.cmdline_cache.get(&key) {
                cached.clone()
            } else {
                let value = process_cmdline(pid);
                self.cmdline_cache.insert(key, value.clone());
                value
            };
            let cwd = process_cwd(pid);
            let bundle_id = match &exe {
                FieldState::Value(path) => {
                    if let Some(cached) = self.bundle_cache.get(path) {
                        cached.clone()
                    } else {
                        let value = bundle_id_for_path(path);
                        self.bundle_cache.insert(path.clone(), value.clone());
                        value
                    }
                }
                FieldState::Unavailable(reason) => FieldState::Unavailable(reason.clone()),
            };
            let launchd_label = match self.launchd_labels.get(&(pid as u32)) {
                Some(label) => FieldState::Value(label.clone()),
                None => FieldState::Unavailable(
                    "No launchd job currently owns this PID".to_string(),
                ),
            };
            let (handles, ports) = match process_fd_counts(pid) {
                Ok((handles, ports)) => (FieldState::Value(handles), FieldState::Value(ports)),
                Err(reason) => (
                    FieldState::Unavailable(reason.clone()),
                    FieldState::Unavailable(reason),
                ),
            };

            rows.push(ProcessRecord {
                key,
                ppid: bsd.pbi_ppid,
                ppid_valid: false,
                name,
                exe,
                cmdline,
                cwd,
                bundle_id,
                launchd_label,
                systemd_unit: FieldState::Unavailable("systemd is not used on macOS".to_string()),
                user: self.user_name(bsd.pbi_uid),
                uid: bsd.pbi_uid,
                state: process_state(bsd.pbi_status),
                cpu_percent,
                cpu_time_ns: cpu_ns,
                memory_bytes,
                threads,
                disk_read_bps,
                disk_write_bps,
                io_read_bytes: disk_read,
                io_write_bytes: disk_write,
                net_rx_bps: FieldState::Unavailable(
                    "Per-process network counters are unavailable; use the Network tab for socket flows"
                        .to_string(),
                ),
                net_tx_bps: FieldState::Unavailable(
                    "Per-process network counters are unavailable; use the Network tab for socket flows"
                        .to_string(),
                ),
                handles,
                ports,
                energy_nj: rusage
                    .map(|r| FieldState::Value(r.values[40]))
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("Energy usage is not readable for this process".into())
                    }),
                gpu_percent: FieldState::Unavailable(
                    "Per-process GPU time is not exposed by macOS".to_string(),
                ),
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
        let (cpu_percent, cpu_user_percent, cpu_system_percent, per_core) = self.cpu();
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
            cpu_user_percent,
            cpu_system_percent,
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
    fn cpu(&mut self) -> (f32, f32, f32, Vec<f32>) {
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
            return (0.0, 0.0, 0.0, Vec::new());
        }

        let mut cores = Vec::with_capacity(processor_count as usize);
        let mut current = Vec::with_capacity(processor_count as usize);
        let mut total_user = 0u64;
        let mut total_system = 0u64;
        let mut total_idle = 0u64;
        let mut total_nice = 0u64;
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
                total_user = total_user.saturating_add(user);
                total_system = total_system.saturating_add(system);
                total_idle = total_idle.saturating_add(idle);
                total_nice = total_nice.saturating_add(nice);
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
        let total = total_user
            .saturating_add(total_system)
            .saturating_add(total_idle)
            .saturating_add(total_nice);
        let (user_percent, system_percent) = if total > 0 {
            (
                (total_user as f64 / total as f64 * 100.0) as f32,
                ((total_system.saturating_add(total_nice)) as f64 / total as f64 * 100.0) as f32,
            )
        } else {
            (0.0, 0.0)
        };
        (average, user_percent, system_percent, cores)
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


fn proc_bsd(pid: i32) -> Option<ProcBsdInfo> {
    let mut bsd = ProcBsdInfo::default();
    let size = std::mem::size_of::<ProcBsdInfo>() as i32;
    let result = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDTBSDINFO,
            0,
            &mut bsd as *mut _ as *mut libc::c_void,
            size,
        )
    };
    (result == size).then_some(bsd)
}

fn proc_typed<T: Default + Copy>(pid: i32, flavor: i32, arg: u64) -> Option<T> {
    let mut value = T::default();
    let size = std::mem::size_of::<T>() as i32;
    let result = unsafe {
        proc_pidinfo(
            pid,
            flavor,
            arg,
            &mut value as *mut _ as *mut libc::c_void,
            size,
        )
    };
    (result == size).then_some(value)
}

fn sysctl_procargs(pid: i32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, KERN_PROCARGS2, pid];
    let mut size = 0usize;
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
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
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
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

fn next_cstr(buffer: &[u8], position: &mut usize) -> Option<String> {
    while *position < buffer.len() && buffer[*position] == 0 {
        *position += 1;
    }
    if *position >= buffer.len() {
        return None;
    }
    let start = *position;
    while *position < buffer.len() && buffer[*position] != 0 {
        *position += 1;
    }
    if *position >= buffer.len() {
        return None;
    }
    let value = String::from_utf8_lossy(&buffer[start..*position]).into_owned();
    *position += 1;
    Some(value)
}

fn parse_procargs(buffer: &[u8]) -> (Vec<String>, Vec<EnvVar>) {
    if buffer.len() < 4 {
        return (Vec::new(), Vec::new());
    }
    let argc = i32::from_ne_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]).max(0) as usize;
    let mut position = 4;
    let _exec_path = next_cstr(buffer, &mut position);
    let mut args = Vec::with_capacity(argc);
    for _ in 0..argc {
        match next_cstr(buffer, &mut position) {
            Some(value) => args.push(value),
            None => break,
        }
    }
    let mut environment = Vec::new();
    while let Some(entry) = next_cstr(buffer, &mut position) {
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        environment.push(EnvVar {
            key: key.to_string(),
            value: FieldState::Value(value.to_string()),
        });
    }
    (args, environment)
}

fn process_cmdline(pid: i32) -> FieldState<Vec<String>> {
    match sysctl_procargs(pid) {
        Some(buffer) => {
            let (args, _) = parse_procargs(&buffer);
            if args.is_empty() {
                FieldState::Unavailable("Command line is empty or not readable".to_string())
            } else {
                FieldState::Value(args)
            }
        }
        None => FieldState::Unavailable(
            "Command line is not readable (other user or protected process)".to_string(),
        ),
    }
}

fn process_environment(pid: i32) -> FieldState<Vec<EnvVar>> {
    match sysctl_procargs(pid) {
        Some(buffer) => {
            let (_, environment) = parse_procargs(&buffer);
            if environment.is_empty() {
                FieldState::Unavailable("Environment is empty or not readable".to_string())
            } else {
                FieldState::Value(environment)
            }
        }
        None => FieldState::Unavailable(
            "Environment is not readable (other user or protected process)".to_string(),
        ),
    }
}

fn vnode_path(value: &VnodeInfoPath) -> Option<String> {
    let end = value
        .vip_path
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(value.vip_path.len());
    if end == 0 {
        None
    } else {
        Some(String::from_utf8_lossy(&value.vip_path[..end]).into_owned())
    }
}

fn process_cwd(pid: i32) -> FieldState<String> {
    match proc_typed::<ProcVnodePathInfo>(pid, PROC_PIDVNODEPATHINFO, 0) {
        Some(info) => match vnode_path(&info.pvi_cdir) {
            Some(path) if !path.is_empty() => FieldState::Value(path),
            _ => FieldState::Unavailable("Working directory is empty or not readable".to_string()),
        },
        None => FieldState::Unavailable(
            "Working directory is not readable (other user or protected process)".to_string(),
        ),
    }
}

fn bundle_id_for_path(path: &str) -> FieldState<String> {
    let Some(app_index) = path.find(".app/") else {
        return FieldState::Unavailable("Executable is not inside an application bundle".to_string());
    };
    let bundle_path = &path[..app_index + 4];
    let bytes = bundle_path.as_bytes();
    let url = unsafe {
        CFURLCreateFromFileSystemRepresentation(
            kCFAllocatorDefault,
            bytes.as_ptr(),
            bytes.len() as isize,
            1,
        )
    };
    if url.is_null() {
        return FieldState::Unavailable("Unable to create a bundle URL".to_string());
    }
    let bundle = unsafe { CFBundleCreate(kCFAllocatorDefault, url) };
    unsafe { CFRelease(url as CFTypeRef) };
    if bundle.is_null() {
        return FieldState::Unavailable("Bundle metadata is not readable".to_string());
    }
    let identifier = unsafe { CFBundleGetIdentifier(bundle) };
    let value = if identifier.is_null() {
        None
    } else {
        cf_string_from_ref(identifier as CFTypeRef)
    };
    unsafe { CFRelease(bundle as CFTypeRef) };
    match value {
        Some(identifier) if !identifier.is_empty() => FieldState::Value(identifier),
        _ => FieldState::Unavailable("Bundle has no CFBundleIdentifier".to_string()),
    }
}

fn list_fds(pid: i32) -> Result<Vec<ProcFdInfo>, String> {
    let mut buffer = vec![ProcFdInfo::default(); 4096];
    let bytes = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDLISTFDS,
            0,
            buffer.as_mut_ptr() as *mut libc::c_void,
            (buffer.len() * std::mem::size_of::<ProcFdInfo>()) as i32,
        )
    };
    if bytes <= 0 {
        return Err("File descriptors are not readable for this process".to_string());
    }
    let count = (bytes as usize / std::mem::size_of::<ProcFdInfo>()).min(buffer.len());
    buffer.truncate(count);
    Ok(buffer)
}

fn process_fd_counts(pid: i32) -> Result<(u32, u32), String> {
    let fds = list_fds(pid)?;
    let sockets = fds
        .iter()
        .filter(|fd| fd.proc_fdtype == PROC_FDTYPE_SOCKET)
        .count();
    Ok((fds.len() as u32, sockets as u32))
}

fn fd_kind(fd_type: u32) -> &'static str {
    match fd_type {
        PROC_FDTYPE_VNODE => "File",
        PROC_FDTYPE_SOCKET => "Socket",
        PROC_FDTYPE_PIPE => "Pipe",
        3 => "POSIX shared memory",
        4 => "POSIX semaphore",
        5 => "Kqueue",
        7 => "FSEvents",
        9 => "Network policy",
        10 => "Channel",
        11 => "Nexus",
        _ => "Other",
    }
}

fn fd_record(pid: i32, fd: &ProcFdInfo) -> HandleRecord {
    let kind = fd_kind(fd.proc_fdtype).to_string();
    match fd.proc_fdtype {
        PROC_FDTYPE_VNODE => {
            if let Some(info) = proc_typed::<VnodeFdInfoWithPath>(
                pid,
                PROC_PIDFDVNODEPATHINFO,
                fd.proc_fd as u64,
            ) {
                let path = vnode_path(&info.pvip);
                return HandleRecord {
                    fd: fd.proc_fd,
                    kind,
                    path: path
                        .map(FieldState::Value)
                        .unwrap_or_else(|| FieldState::Unavailable("Vnode has no path".into())),
                    detail: FieldState::Unavailable("Vnode descriptor".to_string()),
                };
            }
        }
        PROC_FDTYPE_SOCKET => {
            if let Some(info) =
                proc_typed::<SocketFdInfo>(pid, PROC_PIDFDSOCKETINFO, fd.proc_fd as u64)
            {
                let (local, remote, state) = socket_endpoints(&info.psi);
                return HandleRecord {
                    fd: fd.proc_fd,
                    kind,
                    path: FieldState::Unavailable("Socket has no filesystem path".to_string()),
                    detail: FieldState::Value(format!(
                        "{local} -> {remote} ({state})"
                    )),
                };
            }
        }
        PROC_FDTYPE_PIPE => {
            if let Some(info) =
                proc_typed::<PipeFdInfo>(pid, PROC_PIDFDPIPEINFO, fd.proc_fd as u64)
            {
                return HandleRecord {
                    fd: fd.proc_fd,
                    kind,
                    path: FieldState::Unavailable("Pipe has no filesystem path".to_string()),
                    detail: FieldState::Value(format!(
                        "pipe {:#x} peer {:#x}",
                        info.pipeinfo.pipe_handle, info.pipeinfo.pipe_peerhandle
                    )),
                };
            }
        }
        _ => {}
    }
    HandleRecord {
        fd: fd.proc_fd,
        kind,
        path: FieldState::Unavailable("Path is not exposed for this descriptor type".to_string()),
        detail: FieldState::Unavailable("Descriptor details are not readable".to_string()),
    }
}

fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(i32::from_ne_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn socket_endpoints(info: &SocketInfo) -> (String, String, String) {
    let family = info.soi_family;
    let proto = info.soi_protocol;
    let local_port = read_i32(&info.soi_proto, 4).unwrap_or(0);
    let remote_port = read_i32(&info.soi_proto, 0).unwrap_or(0);
    let local = if family == AF_INET as i32 {
        let Some(bytes) = info.soi_proto.get(48..64) else {
            return ("Unavailable".into(), "Unavailable".into(), "Unavailable".into());
        };
        let ip = std::net::Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]);
        format!("{ip}:{local_port}")
    } else if family == AF_INET6 as i32 {
        let Some(bytes) = info.soi_proto.get(48..64) else {
            return ("Unavailable".into(), "Unavailable".into(), "Unavailable".into());
        };
        let mut octets = [0u8; 16];
        octets.copy_from_slice(bytes);
        format!("[{}]:{}", std::net::Ipv6Addr::from(octets), local_port)
    } else {
        format!("family {family} port {local_port}")
    };
    let remote = if family == AF_INET as i32 {
        let Some(bytes) = info.soi_proto.get(32..48) else {
            return ("Unavailable".into(), "Unavailable".into(), "Unavailable".into());
        };
        let ip = std::net::Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]);
        format!("{ip}:{remote_port}")
    } else if family == AF_INET6 as i32 {
        let Some(bytes) = info.soi_proto.get(32..48) else {
            return ("Unavailable".into(), "Unavailable".into(), "Unavailable".into());
        };
        let mut octets = [0u8; 16];
        octets.copy_from_slice(bytes);
        format!("[{}]:{}", std::net::Ipv6Addr::from(octets), remote_port)
    } else {
        format!("family {family} port {remote_port}")
    };
    let state_code = read_i32(&info.soi_proto, 80).unwrap_or(info.soi_state as i32);
    let state = if info.soi_kind == SOCKINFO_TCP {
        match state_code {
            0 => "Closed",
            1 => "Listen",
            2 => "SYN sent",
            3 => "SYN received",
            4 => "Established",
            5 => "Close wait",
            6 => "FIN wait 1",
            7 => "Closing",
            8 => "Last ACK",
            9 => "FIN wait 2",
            10 => "Time wait",
            _ => "TCP",
        }
    } else if proto == 17 {
        "UDP"
    } else if info.soi_kind == SOCKINFO_IN {
        "IP"
    } else {
        "Socket"
    };
    (local, remote, state.to_string())
}

fn socket_flows(pid: i32, name: &str) -> Vec<NetworkFlow> {
    let Ok(fds) = list_fds(pid) else {
        return Vec::new();
    };
    let mut flows = Vec::new();
    for fd in fds {
        if fd.proc_fdtype != PROC_FDTYPE_SOCKET {
            continue;
        }
        let Some(info) = proc_typed::<SocketFdInfo>(pid, PROC_PIDFDSOCKETINFO, fd.proc_fd as u64)
        else {
            flows.push(NetworkFlow {
                pid: pid as u32,
                process: FieldState::Value(name.to_string()),
                proto: "Socket".to_string(),
                family: "local".to_string(),
                local: format!("fd {}", fd.proc_fd),
                remote: "—".to_string(),
                state: "details require privileged helper".to_string(),
                fd: Some(fd.proc_fd),
                rx_bytes: FieldState::Unavailable(
                    "Per-socket byte counters require the privileged helper".to_string(),
                ),
                tx_bytes: FieldState::Unavailable(
                    "Per-socket byte counters require the privileged helper".to_string(),
                ),
                rx_bps: FieldState::Unavailable(
                    "Per-socket rates require the privileged helper".to_string(),
                ),
                tx_bps: FieldState::Unavailable(
                    "Per-socket rates require the privileged helper".to_string(),
                ),
            });
            continue;
        };
        let kind = info.psi.soi_kind;
        let family = match info.psi.soi_family {
            family if family == AF_INET as i32 => "IPv4",
            family if family == AF_INET6 as i32 => "IPv6",
            1 => "UNIX",
            _ => "local",
        };
        let (proto, local, remote, state) = if kind == 3 {
            let local = unix_endpoint(&info.psi, 16);
            let remote = unix_endpoint(&info.psi, 271);
            ("UNIX".to_string(), local, remote, "unix".to_string())
        } else {
            let (local, remote, state) = socket_endpoints(&info.psi);
            let proto = match info.psi.soi_protocol {
                6 => "TCP",
                17 => "UDP",
                _ => "IP",
            };
            (proto.to_string(), local, remote, state)
        };
        flows.push(NetworkFlow {
            pid: pid as u32,
            process: FieldState::Value(name.to_string()),
            proto,
            family: family.to_string(),
            local,
            remote,
            state,
            fd: Some(fd.proc_fd),
            rx_bytes: FieldState::Unavailable(
                "Per-socket byte counters require the privileged helper".to_string(),
            ),
            tx_bytes: FieldState::Unavailable(
                "Per-socket byte counters require the privileged helper".to_string(),
            ),
            rx_bps: FieldState::Unavailable(
                "Per-socket rates require the privileged helper".to_string(),
            ),
            tx_bps: FieldState::Unavailable(
                "Per-socket rates require the privileged helper".to_string(),
            ),
        });
    }
    flows
}

fn unix_endpoint(info: &SocketInfo, offset: usize) -> String {
    let Some(bytes) = info.soi_proto.get(offset..offset.saturating_add(106)) else {
        return "—".to_string();
    };
    let path = &bytes[2..];
    let end = path.iter().position(|byte| *byte == 0).unwrap_or(path.len());
    if end == 0 {
        "unbound".to_string()
    } else {
        format!("unix:{}", String::from_utf8_lossy(&path[..end]))
    }
}


extern "C" fn collect_launch_job(
    value: LaunchData,
    key: *const libc::c_char,
    context: *mut libc::c_void,
) {
    if value.is_null() || key.is_null() || context.is_null() {
        return;
    }
    unsafe {
        if launch_data_get_type(value) != 1 {
            return;
        }
        let label = CStr::from_ptr(key).to_string_lossy().into_owned();
        let pid_value = launch_data_dict_lookup(value, b"PID\0".as_ptr() as *const libc::c_char);
        let pid = if pid_value.is_null() {
            None
        } else {
            Some(launch_data_get_integer(pid_value).max(0) as u32)
        };
        let program_value =
            launch_data_dict_lookup(value, b"Program\0".as_ptr() as *const libc::c_char);
        let program = if program_value.is_null() {
            None
        } else {
            let pointer = launch_data_get_string(program_value);
            (!pointer.is_null()).then(|| CStr::from_ptr(pointer).to_string_lossy().into_owned())
        };
        let session_value = launch_data_dict_lookup(
            value,
            b"LimitLoadToSessionType\0".as_ptr() as *const libc::c_char,
        );
        let session = if session_value.is_null() {
            None
        } else {
            let pointer = launch_data_get_string(session_value);
            (!pointer.is_null()).then(|| CStr::from_ptr(pointer).to_string_lossy().into_owned())
        };
        let jobs = &mut *(context as *mut Vec<LaunchJob>);
        jobs.push(LaunchJob {
            label,
            pid,
            program,
            session,
        });
    }
}

fn launchd_jobs() -> Result<Vec<LaunchJob>, String> {
    let request = unsafe { launch_data_new_string(b"GetJobs\0".as_ptr() as *const libc::c_char) };
    if request.is_null() {
        return Err("launchd request allocation failed".to_string());
    }
    let response = unsafe { launch_msg(request) };
    unsafe { launch_data_free(request) };
    if response.is_null() {
        return Err("launchd job list is not readable without the user session".to_string());
    }
    let mut jobs = Vec::new();
    unsafe {
        if launch_data_get_type(response) == 1 {
            launch_data_dict_iterate(
                response,
                collect_launch_job,
                &mut jobs as *mut _ as *mut libc::c_void,
            );
        }
        launch_data_free(response);
    }
    if jobs.is_empty() {
        return Err("launchd returned no jobs".to_string());
    }
    Ok(jobs)
}

fn launchd_pid_labels() -> Result<HashMap<u32, String>, String> {
    let jobs = launchd_jobs()?;
    let mut labels = HashMap::new();
    for job in jobs {
        if let Some(pid) = job.pid {
            labels.insert(pid, job.label);
        }
    }
    Ok(labels)
}

fn thread_state(state: i32) -> ProcessState {
    match state {
        1 => ProcessState::Running,
        2 => ProcessState::Stopped,
        3 => ProcessState::Sleeping,
        4 => ProcessState::Sleeping,
        5 => ProcessState::Stopped,
        _ => ProcessState::Unknown,
    }
}

fn process_threads(pid: i32) -> Result<Vec<ThreadRecord>, String> {
    let mut buffer = vec![0u64; 4096];
    let bytes = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDLISTTHREADS,
            0,
            buffer.as_mut_ptr() as *mut libc::c_void,
            (buffer.len() * std::mem::size_of::<u64>()) as i32,
        )
    };
    if bytes <= 0 {
        return Err("Thread IDs are not readable for this process".to_string());
    }
    let count = (bytes as usize / std::mem::size_of::<u64>()).min(buffer.len());
    buffer.truncate(count);
    let mut threads = Vec::with_capacity(count);
    for id in buffer {
        if id == 0 {
            continue;
        }
        let Some(info) = proc_typed::<ProcThreadInfo>(pid, PROC_PIDTHREADINFO, id) else {
            continue;
        };
        threads.push(ThreadRecord {
            id,
            name: c_array_to_string(&info.pth_name).into(),
            state: thread_state(info.pth_run_state),
            user_time_ns: info.pth_user_time,
            system_time_ns: info.pth_system_time,
            cpu_percent: info.pth_cpu_usage as f32,
            priority: info.pth_priority,
        });
    }
    Ok(threads)
}

fn protection_label(value: u32) -> String {
    let mut labels = Vec::new();
    if value & 1 != 0 {
        labels.push("r");
    }
    if value & 2 != 0 {
        labels.push("w");
    }
    if value & 4 != 0 {
        labels.push("x");
    }
    if labels.is_empty() {
        "none".to_string()
    } else {
        labels.join("")
    }
}

fn process_regions(pid: i32) -> Result<(Vec<MemoryRegion>, Vec<ModuleRecord>), String> {
    let mut address = 0u64;
    let mut regions = Vec::new();
    let mut modules = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..100_000 {
        let Some(info) =
            proc_typed::<ProcRegionWithPathInfo>(pid, PROC_PIDREGIONPATHINFO, address)
        else {
            break;
        };
        let start = info.prp_prinfo.pri_address;
        let size = info.prp_prinfo.pri_size;
        if size == 0 {
            break;
        }
        let path = vnode_path(&info.prp_vip);
        let path_state = match &path {
            Some(path) if !path.is_empty() => FieldState::Value(path.clone()),
            _ => FieldState::Unavailable("Anonymous mapping".to_string()),
        };
        if let Some(path) = path.filter(|path| path.starts_with('/')) {
            if seen.insert(path.clone()) {
                modules.push(ModuleRecord {
                    path,
                    base: start,
                    size,
                    arch: FieldState::Unavailable(
                        "Module architecture is collected with the process architecture".to_string(),
                    ),
                    signature: FieldState::Unavailable(
                        "Module signature is collected in Security".to_string(),
                    ),
                });
            }
        }
        regions.push(MemoryRegion {
            start,
            end: start.saturating_add(size),
            protection: protection_label(info.prp_prinfo.pri_protection),
            path: path_state,
            resident_pages: info.prp_prinfo.pri_pages_resident as u64,
            dirty_pages: info.prp_prinfo.pri_pages_dirtied as u64,
            shared_pages: info.prp_prinfo.pri_shared_pages_resident as u64,
        });
        let next = start.saturating_add(size);
        if next <= address {
            break;
        }
        address = next;
    }
    if regions.is_empty() {
        return Err(
            "Memory map is not readable (other user, protected process, or no regions)".to_string(),
        );
    }
    Ok((regions, modules))
}

fn process_handles(pid: i32) -> Result<Vec<HandleRecord>, String> {
    let fds = list_fds(pid)?;
    Ok(fds.iter().map(|fd| fd_record(pid, fd)).collect())
}

fn signature_for_pid(pid: i32) -> FieldState<SignatureInfo> {
    match pid_path(pid) {
        Some(path) => signature_for_path(&path),
        None => FieldState::Unavailable(
            "Executable path is not readable; signature cannot be checked".to_string(),
        ),
    }
}

fn process_details_impl(key: ProcessKey) -> ProcessDetails {
    let mut details = ProcessDetails {
        key,
        ..ProcessDetails::default()
    };
    let Some(bsd) = proc_bsd(key.pid as i32) else {
        let reason = "Process no longer exists".to_string();
        details.threads = FieldState::Unavailable(reason.clone());
        details.modules = FieldState::Unavailable(reason.clone());
        details.handles = FieldState::Unavailable(reason.clone());
        details.memory = FieldState::Unavailable(reason.clone());
        details.environment = FieldState::Unavailable(reason.clone());
        details.network = FieldState::Unavailable(reason.clone());
        details.security = FieldState::Unavailable(reason);
        return details;
    };
    if bsd.pbi_start_tvsec != key.start {
        let reason = "Process start time changed; PID was reused".to_string();
        details.threads = FieldState::Unavailable(reason.clone());
        details.modules = FieldState::Unavailable(reason.clone());
        details.handles = FieldState::Unavailable(reason.clone());
        details.memory = FieldState::Unavailable(reason.clone());
        details.environment = FieldState::Unavailable(reason.clone());
        details.network = FieldState::Unavailable(reason.clone());
        details.security = FieldState::Unavailable(reason);
        return details;
    }
    let pid = key.pid as i32;
    let name = c_array_to_string(&bsd.pbi_name)
        .or_else(|| c_array_to_string(&bsd.pbi_comm))
        .unwrap_or_else(|| format!("pid {pid}"));

    details.cmdline = process_cmdline(pid);
    details.cwd = process_cwd(pid);
    details.environment = process_environment(pid);
    details.security = signature_for_pid(pid);
    details.threads = match process_threads(pid) {
        Ok(threads) => FieldState::Value(threads),
        Err(reason) => FieldState::Unavailable(reason),
    };
    match process_regions(pid) {
        Ok((regions, modules)) => {
            details.memory = FieldState::Value(regions);
            details.modules = FieldState::Value(modules);
        }
        Err(reason) => {
            details.memory = FieldState::Unavailable(reason.clone());
            details.modules = FieldState::Unavailable(reason);
        }
    }
    details.handles = match process_handles(pid) {
        Ok(handles) => FieldState::Value(handles),
        Err(reason) => FieldState::Unavailable(reason),
    };
    let flows = socket_flows(pid, &name);
    details.network = if flows.is_empty() {
        match list_fds(pid) {
            Ok(_) => FieldState::Value(flows),
            Err(reason) => FieldState::Unavailable(reason),
        }
    } else {
        FieldState::Value(flows)
    };
    details.bundle_id = match pid_path(pid) {
        Some(path) => bundle_id_for_path(&path),
        None => FieldState::Unavailable("Executable path is not readable".to_string()),
    };
    details.launchd_label = match launchd_pid_labels() {
        Ok(labels) => labels
            .get(&key.pid)
            .map(|label| FieldState::Value(label.clone()))
            .unwrap_or_else(|| {
                FieldState::Unavailable("No launchd job currently owns this PID".to_string())
            }),
        Err(reason) => FieldState::Unavailable(reason),
    };
    details
}

fn process_action_impl(key: ProcessKey, action: ProcessAction) -> Result<(), String> {
    let pid = key.pid as i32;
    let bsd = proc_bsd(pid).ok_or_else(|| "Process no longer exists".to_string())?;
    if bsd.pbi_start_tvsec != key.start {
        return Err("Process start time changed; PID was reused".to_string());
    }
    let caller = unsafe { libc::geteuid() };
    if caller != 0 && bsd.pbi_uid != caller {
        return Err(format!(
            "Target belongs to uid {}; actions require the same user or root",
            bsd.pbi_uid
        ));
    }
    match action.id.as_str() {
        ACTION_KILL => {
            reap_check(key)?;
            let result = unsafe { libc::kill(pid, libc::SIGKILL) };
            if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) }
        }
        ACTION_SUSPEND => {
            reap_check(key)?;
            let result = unsafe { libc::kill(pid, libc::SIGSTOP) };
            if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) }
        }
        ACTION_RESUME => {
            reap_check(key)?;
            let result = unsafe { libc::kill(pid, libc::SIGCONT) };
            if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) }
        }
        ACTION_PRIORITY => {
            let priority = action
                .value
                .as_deref()
                .and_then(|value| value.parse::<i32>().ok())
                .ok_or_else(|| "Priority action requires an integer value".to_string())?;
            if !(-20..=19).contains(&priority) {
                return Err("Priority must be between -20 and 19".to_string());
            }
            reap_check(key)?;
            let result = unsafe { libc::setpriority(libc::PRIO_PROCESS, key.pid, priority) };
            if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) }
        }
        ACTION_QOS => Err(
            "QoS changes require a task port; install the privileged helper to enable them"
                .to_string(),
        ),
        other => Err(format!("Unsupported process action: {other}")),
    }
}

fn reap_check(key: ProcessKey) -> Result<(), String> {
    let bsd = proc_bsd(key.pid as i32).ok_or_else(|| "Process exited before the action".to_string())?;
    if bsd.pbi_start_tvsec != key.start {
        return Err("Process start time changed; PID was reused".to_string());
    }
    Ok(())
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


struct MacNetworkSource {
    previous: HashMap<String, (u64, u64, Instant)>,
}

impl MacNetworkSource {
    fn new() -> Self {
        Self {
            previous: HashMap::new(),
        }
    }
}

impl NetworkSource for MacNetworkSource {
    fn sample(&mut self) -> NetworkSnapshot {
        let now = Instant::now();
        let mut flows = Vec::new();
        for pid in list_pids() {
            let Some(bsd) = proc_bsd(pid) else {
                continue;
            };
            let name = c_array_to_string(&bsd.pbi_name)
                .or_else(|| c_array_to_string(&bsd.pbi_comm))
                .unwrap_or_else(|| format!("pid {pid}"));
            flows.extend(socket_flows(pid, &name));
        }
        let mut interfaces = network_interfaces();
        for interface in &mut interfaces {
            let key = interface.name.clone();
            let (rx, tx) = match self.previous.get(&key) {
                Some((old_rx, old_tx, at)) => {
                    let elapsed = now.duration_since(*at).as_secs_f64();
                    if elapsed > 0.0 {
                        (
                            interface.rx_bytes.saturating_sub(*old_rx) as f64 / elapsed,
                            interface.tx_bytes.saturating_sub(*old_tx) as f64 / elapsed,
                        )
                    } else {
                        (0.0, 0.0)
                    }
                }
                None => (0.0, 0.0),
            };
            interface.rx_bps = rx;
            interface.tx_bps = tx;
            self.previous.insert(
                key,
                (interface.rx_bytes, interface.tx_bytes, now),
            );
        }
        NetworkSnapshot {
            generation: 0,
            sampled_at: Some(now),
            flows,
            interfaces,
            sources: vec![
                source_status("socket-fds", "Socket handles", SourceState::Available, "File descriptor scan"),
                source_status("socket-endpoints", "Socket endpoints", SourceState::Denied, "Privileged helper required"),
                source_status("ifaddrs", "getifaddrs interfaces", SourceState::Available, "64-bit counters are not exposed by ifaddrs"),
                source_status("pcblist", "System-wide PCB list", SourceState::Unsupported, "Kernel PCB walking is not wired in this build"),
            ],
            unavailable: None,
        }
    }
}

fn network_interfaces() -> Vec<NetworkInterface> {
    let mut interfaces = Vec::new();
    let mut current: *mut libc::ifaddrs = ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut current) } != 0 {
        return interfaces;
    }
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut cursor = current;
    while !cursor.is_null() {
        unsafe {
            let interface = &*cursor;
            let name = CStr::from_ptr(interface.ifa_name).to_string_lossy().into_owned();
            let position = *index.entry(name.clone()).or_insert_with(|| {
                let position = interfaces.len();
                interfaces.push(NetworkInterface {
                    name,
                    addresses: Vec::new(),
                    up: interface.ifa_flags & IFF_UP as u32 != 0,
                    loopback: interface.ifa_flags & IFF_LOOPBACK as u32 != 0,
                    rx_bytes: 0,
                    tx_bytes: 0,
                    rx_bps: 0.0,
                    tx_bps: 0.0,
                });
                position
            });
            let entry = &mut interfaces[position];
            entry.up = interface.ifa_flags & IFF_UP as u32 != 0;
            entry.loopback = interface.ifa_flags & IFF_LOOPBACK as u32 != 0;
            if !interface.ifa_addr.is_null() {
                let family = (*interface.ifa_addr).sa_family as u8;
                if family == AF_LINK && !interface.ifa_data.is_null() {
                    let data = &*(interface.ifa_data as *const IfData);
                    entry.rx_bytes = data.ifi_ibytes as u64;
                    entry.tx_bytes = data.ifi_obytes as u64;
                } else if family == AF_INET || family == AF_INET6 {
                    if let Some(address) = sockaddr_host(interface.ifa_addr) {
                        if !entry.addresses.contains(&address) {
                            entry.addresses.push(address);
                        }
                    }
                }
            }
            cursor = interface.ifa_next;
        }
    }
    unsafe { libc::freeifaddrs(current) };
    interfaces
}

fn sockaddr_host(address: *const libc::sockaddr) -> Option<String> {
    if address.is_null() {
        return None;
    }
    let mut buffer = [0i8; 128];
    let length = unsafe { libc::socklen_t::from((*address).sa_len) };
    let result = unsafe {
        libc::getnameinfo(
            address,
            length,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            ptr::null_mut(),
            0,
            libc::NI_NUMERICHOST,
        )
    };
    (result == 0).then(|| unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy().into_owned())
}

struct MacServiceSource;

impl ServiceSource for MacServiceSource {
    fn sample(&mut self) -> ServiceSnapshot {
        match launchd_jobs() {
            Ok(jobs) => {
                let services = jobs
                    .into_iter()
                    .map(|job| {
                        let session = job.session.unwrap_or_else(|| "Unknown".to_string());
                        ServiceRecord {
                            label: job.label,
                            pid: job.pid,
                            state: if job.pid.is_some() { "running" } else { "loaded" }.to_string(),
                            domain: if session.eq_ignore_ascii_case("system") {
                                "system".to_string()
                            } else {
                                "user".to_string()
                            },
                            service_type: if session.eq_ignore_ascii_case("system") {
                                "LaunchDaemon".to_string()
                            } else {
                                "LaunchAgent".to_string()
                            },
                            path: job
                                .program
                                .map(FieldState::Value)
                                .unwrap_or_else(|| {
                                    FieldState::Unavailable(
                                        "launchd did not expose a program path".to_string(),
                                    )
                                }),
                            description: FieldState::Unavailable(
                                "launchd does not expose a job description through this API"
                                    .to_string(),
                            ),
                        }
                    })
                    .collect();
                ServiceSnapshot {
                    generation: 0,
                    sampled_at: Some(Instant::now()),
                    services,
                    sources: vec![source_status(
                        "launchd",
                        "launchd jobs",
                        SourceState::Available,
                        "launch_msg GetJobs",
                    )],
                    unavailable: None,
                }
            }
            Err(reason) => ServiceSnapshot {
                generation: 0,
                sampled_at: Some(Instant::now()),
                services: Vec::new(),
                sources: vec![source_status(
                    "launchd",
                    "launchd jobs",
                    SourceState::Denied,
                    &reason,
                )],
                unavailable: Some(reason),
            },
        }
    }
}

struct MacDiskSource {
    previous: Option<(u64, u64, Instant)>,
}

impl MacDiskSource {
    fn new() -> Self {
        Self { previous: None }
    }
}

impl DiskSource for MacDiskSource {
    fn sample(&mut self) -> DiskSnapshot {
        let now = Instant::now();
        let (global_read, global_write) = iokit::disk_bytes().unwrap_or((0, 0));
        let (read_bps, write_bps) = rate_pair(&mut self.previous, global_read, global_write, now);
        let mut mounts: *mut libc::statfs = ptr::null_mut();
        let count = unsafe { libc::getmntinfo(&mut mounts, 2) };
        if count <= 0 || mounts.is_null() {
            return DiskSnapshot {
                generation: 0,
                sampled_at: Some(now),
                disks: Vec::new(),
                sources: vec![source_status(
                    "getmntinfo",
                    "Mounted filesystems",
                    SourceState::Error,
                    "getmntinfo returned no mounts",
                )],
                unavailable: Some("Mounted filesystems are not readable".to_string()),
            };
        }
        let mut disks = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            let stat = unsafe { &*mounts.add(index) };
            let device = c_char_array(&stat.f_mntfromname);
            let mount = c_char_array(&stat.f_mntonname);
            let filesystem = c_char_array(&stat.f_fstypename);
            let total = stat.f_blocks.saturating_mul(stat.f_bsize as u64);
            let free = stat.f_bavail.saturating_mul(stat.f_bsize as u64);
            let used = total.saturating_sub(free);
            let boot_volume = mount == "/";
            disks.push(DiskRecord {
                device: device.clone(),
                mount: FieldState::Value(mount),
                filesystem: FieldState::Value(filesystem),
                total_bytes: FieldState::Value(total),
                used_bytes: FieldState::Value(used),
                free_bytes: FieldState::Value(free),
                read_bps: if boot_volume {
                    FieldState::Value(read_bps)
                } else {
                    FieldState::Unavailable(
                        "Per-volume block counters require privileged IOKit media matching"
                            .to_string(),
                    )
                },
                write_bps: if boot_volume {
                    FieldState::Value(write_bps)
                } else {
                    FieldState::Unavailable(
                        "Per-volume block counters require privileged IOKit media matching"
                            .to_string(),
                    )
                },
                model: FieldState::Unavailable("Device model is not exposed per mount".to_string()),
                smart: FieldState::Unavailable(
                    "SMART requires the privileged helper on macOS".to_string(),
                ),
            });
        }
        DiskSnapshot {
            generation: 0,
            sampled_at: Some(now),
            disks,
            sources: vec![
                source_status("getmntinfo", "Mounted filesystems", SourceState::Available, "statfs"),
                source_status("iokit", "IOBlockStorageDriver counters", SourceState::Available, "Global block-device byte counters"),
                source_status("smart", "SMART health", SourceState::Denied, "Requires the privileged helper"),
            ],
            unavailable: None,
        }
    }
}

fn c_char_array<const N: usize>(value: &[libc::c_char; N]) -> String {
    let bytes: Vec<u8> = value.iter().map(|byte| *byte as u8).collect();
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

struct MacGpuSource;

impl GpuSource for MacGpuSource {
    fn sample(&mut self) -> GpuSnapshot {
        match iokit::gpu_stats() {
            Some((name, percent, used, total)) => GpuSnapshot {
                generation: 0,
                sampled_at: Some(Instant::now()),
                adapters: vec![GpuRecord {
                    name: name.unwrap_or_else(|| "GPU".to_string()),
                    adapter: "0".to_string(),
                    utilization_percent: FieldState::Value(percent),
                    memory_used: used.map(FieldState::Value).unwrap_or_else(|| {
                        FieldState::Unavailable("GPU memory usage is not exposed".to_string())
                    }),
                    memory_total: total.map(FieldState::Value).unwrap_or_else(|| {
                        FieldState::Unavailable("GPU memory total is not exposed".to_string())
                    }),
                }],
                sources: vec![source_status(
                    "ioaccelerator",
                    "IOAccelerator",
                    SourceState::Available,
                    "PerformanceStatistics",
                )],
                unavailable: None,
            },
            None => GpuSnapshot {
                generation: 0,
                sampled_at: Some(Instant::now()),
                adapters: Vec::new(),
                sources: vec![source_status(
                    "ioaccelerator",
                    "IOAccelerator",
                    SourceState::Denied,
                    "No IOAccelerator service is readable",
                )],
                unavailable: Some("No IOAccelerator service is readable".to_string()),
            },
        }
    }
}

struct MacSensorSource;

impl SensorSource for MacSensorSource {
    fn sample(&mut self) -> SensorSnapshot {
        let mut sensors = Vec::new();
        if let Some((percent, charging)) = iokit::battery_stats() {
            sensors.push(SensorRecord {
                name: "Battery charge".to_string(),
                value: FieldState::Value(percent as f64),
                unit: "%".to_string(),
                source: "AppleSmartBattery".to_string(),
            });
            sensors.push(SensorRecord {
                name: "Battery charging".to_string(),
                value: FieldState::Value(if charging { 1.0 } else { 0.0 }),
                unit: "bool".to_string(),
                source: "AppleSmartBattery".to_string(),
            });
        } else {
            sensors.push(SensorRecord {
                name: "Battery".to_string(),
                value: FieldState::Unavailable(
                    "No AppleSmartBattery service is present on this host".to_string(),
                ),
                unit: "%".to_string(),
                source: "IOKit".to_string(),
            });
        }
        if let Some((_, percent, _, _)) = iokit::gpu_stats() {
            sensors.push(SensorRecord {
                name: "GPU utilization".to_string(),
                value: FieldState::Value(percent as f64),
                unit: "%".to_string(),
                source: "IOAccelerator".to_string(),
            });
        }
        for (name, reason) in [
            (
                "CPU temperature",
                "IOHID temperature sensors require entitlement or the privileged helper",
            ),
            (
                "Fan speed",
                "SMC fan sensors require the privileged helper",
            ),
            (
                "Power draw",
                "IOReport power channels require entitlement or the privileged helper",
            ),
        ] {
            sensors.push(SensorRecord {
                name: name.to_string(),
                value: FieldState::Unavailable(reason.to_string()),
                unit: "—".to_string(),
                source: "blocked".to_string(),
            });
        }
        let cpu = sysctl_string(b"machdep.cpu.brand_string").unwrap_or_else(|| "CPU".to_string());
        let model = sysctl_string(b"hw.model").unwrap_or_else(|| "Mac".to_string());
        let gpu = iokit::gpu_stats()
            .and_then(|value| value.0)
            .unwrap_or_else(|| "GPU".to_string());
        let hardware = vec![
            HardwareNode {
                name: cpu,
                detail: FieldState::Value(model),
                children: Vec::new(),
            },
            HardwareNode {
                name: gpu,
                detail: FieldState::Unavailable("Adapter identity is read from IOAccelerator".to_string()),
                children: Vec::new(),
            },
        ];
        let raw = vec![
            SourceKeyValue {
                source: "IOKit".to_string(),
                key: "battery.present".to_string(),
                value: iokit::battery_stats().is_some().to_string(),
            },
            SourceKeyValue {
                source: "IOKit".to_string(),
                key: "gpu.present".to_string(),
                value: iokit::gpu_stats().is_some().to_string(),
            },
        ];
        SensorSnapshot {
            generation: 0,
            sampled_at: Some(Instant::now()),
            sensors,
            hardware,
            sources: vec![
                source_status("iokit-battery", "IOKit battery", SourceState::Available, "AppleSmartBattery"),
                source_status("ioaccelerator", "IOAccelerator", SourceState::Available, "GPU utilization"),
                source_status("iohid", "IOHID sensors", SourceState::Denied, "Requires entitlement or helper"),
                source_status("smc", "SMC", SourceState::Denied, "Requires privileged helper"),
                source_status("ioreport", "IOReport power", SourceState::Denied, "Requires entitlement or helper"),
            ],
            raw,
            unavailable: None,
        }
    }
}

fn source_status(id: &str, label: &str, state: SourceState, detail: &str) -> SourceStatus {
    SourceStatus {
        id: id.to_string(),
        label: label.to_string(),
        state,
        detail: detail.to_string(),
    }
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
    fn procargs_fixture_parses_arguments_and_environment() {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&3i32.to_ne_bytes());
        buffer.extend_from_slice(b"/bin/demo\0");
        buffer.extend_from_slice(b"\0\0\0");
        buffer.extend_from_slice(b"demo\0--flag\0value\0HOME=/tmp\0PATH=/usr/bin\0");
        let (args, environment) = parse_procargs(&buffer);
        assert_eq!(args, vec!["demo", "--flag", "value"]);
        assert_eq!(environment.len(), 2);
        assert_eq!(environment[0].key, "HOME");
        assert_eq!(environment[1].value.value().map(String::as_str), Some("/usr/bin"));
    }

    #[test]
    fn action_guard_rejects_pid_reuse() {
        let pid = unsafe { libc::getpid() };
        let bsd = proc_bsd(pid).expect("self process info");
        let stale = ProcessKey {
            pid: pid as u32,
            start: bsd.pbi_start_tvsec.saturating_add(1),
        };
        let error = process_action_impl(stale, ProcessAction::new(ACTION_SUSPEND))
            .expect_err("stale start time must be rejected");
        assert!(error.contains("start time changed"), "{error}");
    }

    #[test]
    fn network_sample_contains_sockets_or_interfaces() {
        let mut source = MacNetworkSource::new();
        let snapshot = source.sample();
        assert!(!snapshot.interfaces.is_empty());
        assert!(
            !snapshot.flows.is_empty(),
            "expected at least one readable socket row; interfaces={} sources={:?}",
            snapshot.interfaces.len(),
            snapshot.sources
        );
    }

    #[test]
    fn libproc_struct_sizes_match_the_sdk() {
        assert_eq!(std::mem::size_of::<SocketFdInfo>(), 792);
        assert_eq!(std::mem::size_of::<SocketInfo>(), 768);
        assert_eq!(std::mem::size_of::<ProcRegionWithPathInfo>(), 1272);
        assert_eq!(std::mem::size_of::<ProcThreadInfo>(), 112);
        assert_eq!(std::mem::size_of::<VnodeFdInfoWithPath>(), 1200);
        assert_eq!(std::mem::size_of::<PipeFdInfo>(), 184);
    }

    #[test]
    fn system_sample_has_kernel_backed_values() {
        let mut source = MacSystemSource::new();
        let _ = source.sample();
        std::thread::sleep(Duration::from_millis(1100));
        let sample = source.sample();
        eprintln!(
            "cpu deltas: user={:.2}% kernel={:.2}% total={:.2}% cores={:?}",
            sample.cpu_user_percent,
            sample.cpu_system_percent,
            sample.cpu_percent,
            sample.per_core
        );
        assert!(
            sample.cpu_user_percent >= 0.0
                && sample.cpu_system_percent >= 0.0
                && sample.cpu_user_percent + sample.cpu_system_percent <= 100.5,
            "user and kernel percentages must be normalized"
        );
        assert!(sample.mem_total > 0, "physical memory must be readable");
        assert!(sample.mem_used > 0, "used memory must be readable");
        assert!(!sample.per_core.is_empty(), "per-core CPU stats must exist");
        assert!(!sample.cpu_brand.is_empty(), "CPU brand must be readable");
        assert!(sample.uptime_secs > 0, "uptime must be readable");
    }
}
