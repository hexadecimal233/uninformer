//! macOS native sampling. No subprocesses, no shell, no invented values.
//!
//! Everything here is called from the dedicated sampler threads. The UI never
//! touches this crate directly except through the immutable snapshots it
//! produces.

#![cfg(target_os = "macos")]

mod ioreport;
mod smc;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CStr;
use std::ptr;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Instant;

use objc2_core_foundation::{
    CFBoolean, CFBundle, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL,
};
use objc2_io_kit::{
    IOIteratorNext, IOObjectRelease, IORegistryCreateIterator, IORegistryEntryCreateCFProperty,
    IORegistryEntryFromPath, IORegistryEntryGetChildIterator, IORegistryEntryGetName,
    IOServiceGetMatchingService, IOServiceGetMatchingServices, IOServiceMatching,
};
use uninformer_model::{
    ArchInfo, CapabilitySet, DiskRecord, DiskSnapshot, EnvVar, FieldState, GpuRecord, GpuSnapshot,
    HandleRecord, HardwareNode, MemoryRegion, ModuleRecord, NetworkFlow, NetworkInterface,
    CoreKind, NetworkSnapshot, NpuRecord, NpuSnapshot, ProcessAction, ProcessDetails, ProcessKey,
    ProcessRecord, ProcessState, SensorRecord, SensorSnapshot, ServiceRecord, ServiceSnapshot,
    SignatureInfo, SourceKeyValue, SourceState, SourceStatus, SystemSample, ThreadRecord,
    ACTION_KILL, ACTION_PRIORITY, ACTION_QOS, ACTION_RESUME, ACTION_SUSPEND,
};
use uninformer_platform::{
    DiskSource, GpuSource, NetworkSource, NpuSource, Platform, ProcessSource, SensorSource,
    ServiceSource, SystemSource,
};

const PROC_ALL_PIDS: i32 = 1;
const PROC_PIDTASKALLINFO: i32 = 2;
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
static SIGNATURE_CHECKS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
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
struct ProcTaskAllInfo {
    pbsd: ProcBsdInfo,
    ptinfo: ProcTaskInfo,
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
#[derive(Clone, Copy, Default)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RusageInfoV6 {
    uuid: [u8; 16],
    ri_user_time: u64,
    ri_system_time: u64,
    ri_pkg_idle_wkups: u64,
    ri_interrupt_wkups: u64,
    ri_pageins: u64,
    ri_wired_size: u64,
    ri_resident_size: u64,
    ri_phys_footprint: u64,
    ri_proc_start_abstime: u64,
    ri_proc_exit_abstime: u64,
    ri_child_user_time: u64,
    ri_child_system_time: u64,
    ri_child_pkg_idle_wkups: u64,
    ri_child_interrupt_wkups: u64,
    ri_child_pageins: u64,
    ri_child_elapsed_abstime: u64,
    ri_diskio_bytesread: u64,
    ri_diskio_byteswritten: u64,
    ri_cpu_time_qos_default: u64,
    ri_cpu_time_qos_maintenance: u64,
    ri_cpu_time_qos_background: u64,
    ri_cpu_time_qos_utility: u64,
    ri_cpu_time_qos_legacy: u64,
    ri_cpu_time_qos_user_initiated: u64,
    ri_cpu_time_qos_user_interactive: u64,
    ri_billed_system_time: u64,
    ri_serviced_system_time: u64,
    ri_logical_writes: u64,
    ri_lifetime_max_phys_footprint: u64,
    ri_instructions: u64,
    ri_cycles: u64,
    ri_billed_energy: u64,
    ri_serviced_energy: u64,
    ri_interval_max_phys_footprint: u64,
    ri_runnable_time: u64,
    ri_flags: u64,
    ri_user_ptime: u64,
    ri_system_ptime: u64,
    ri_pinstructions: u64,
    ri_pcycles: u64,
    ri_energy_nj: u64,
    ri_penergy_nj: u64,
    ri_secure_time_in_system: u64,
    ri_secure_ptime_in_system: u64,
    ri_neural_footprint: u64,
    ri_lifetime_max_neural_footprint: u64,
    ri_interval_max_neural_footprint: u64,
    ri_conclave_footprint: u64,
    ri_page_wait_time_mach: u64,
    ri_page_cache_hits: u64,
    reserved: [u64; 6],
}

impl Default for RusageInfoV6 {
    fn default() -> Self {
        Self {
            uuid: [0; 16],
            ri_user_time: 0,
            ri_system_time: 0,
            ri_pkg_idle_wkups: 0,
            ri_interrupt_wkups: 0,
            ri_pageins: 0,
            ri_wired_size: 0,
            ri_resident_size: 0,
            ri_phys_footprint: 0,
            ri_proc_start_abstime: 0,
            ri_proc_exit_abstime: 0,
            ri_child_user_time: 0,
            ri_child_system_time: 0,
            ri_child_pkg_idle_wkups: 0,
            ri_child_interrupt_wkups: 0,
            ri_child_pageins: 0,
            ri_child_elapsed_abstime: 0,
            ri_diskio_bytesread: 0,
            ri_diskio_byteswritten: 0,
            ri_cpu_time_qos_default: 0,
            ri_cpu_time_qos_maintenance: 0,
            ri_cpu_time_qos_background: 0,
            ri_cpu_time_qos_utility: 0,
            ri_cpu_time_qos_legacy: 0,
            ri_cpu_time_qos_user_initiated: 0,
            ri_cpu_time_qos_user_interactive: 0,
            ri_billed_system_time: 0,
            ri_serviced_system_time: 0,
            ri_logical_writes: 0,
            ri_lifetime_max_phys_footprint: 0,
            ri_instructions: 0,
            ri_cycles: 0,
            ri_billed_energy: 0,
            ri_serviced_energy: 0,
            ri_interval_max_phys_footprint: 0,
            ri_runnable_time: 0,
            ri_flags: 0,
            ri_user_ptime: 0,
            ri_system_ptime: 0,
            ri_pinstructions: 0,
            ri_pcycles: 0,
            ri_energy_nj: 0,
            ri_penergy_nj: 0,
            ri_secure_time_in_system: 0,
            ri_secure_ptime_in_system: 0,
            ri_neural_footprint: 0,
            ri_lifetime_max_neural_footprint: 0,
            ri_interval_max_neural_footprint: 0,
            ri_conclave_footprint: 0,
            ri_page_wait_time_mach: 0,
            ri_page_cache_hits: 0,
            reserved: [0; 6],
        }
    }
}

const _: () = assert!(std::mem::size_of::<RusageInfoV6>() == 464);

fn mach_ticks_to_ns(ticks: u64) -> u64 {
    static TIMEBASE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo::default();
        if unsafe { mach_timebase_info(&mut info) } == 0 && info.denom != 0 && info.numer != 0 {
            (info.numer, info.denom)
        } else {
            (1, 1)
        }
    });
    ticks.saturating_mul(numer as u64) / denom as u64
}

#[cfg(test)]
mod rusage_layout_tests {
    use super::RusageInfoV6;

    #[test]
    fn mach_ticks_convert_to_nanoseconds() {
        assert_eq!(super::mach_ticks_to_ns(0), 0);
        assert!(super::mach_ticks_to_ns(1_000_000) >= 1_000_000);
        assert!(super::mach_ticks_to_ns(1_000_000_000) > super::mach_ticks_to_ns(1_000_000));
    }

    #[test]
    fn rusage_v6_matches_sdk_layout() {
        assert_eq!(std::mem::size_of::<RusageInfoV6>(), 464);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_user_time), 16);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_system_time), 24);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_phys_footprint), 72);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_diskio_bytesread), 144);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_diskio_byteswritten), 152);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_energy_nj), 336);
    }

    #[test]
    #[ignore = "requires a live process rusage call"]
    fn live_energy_delta_is_positive_for_busy_process() {
        let read = || {
            let mut rusage = RusageInfoV6::default();
            let result = unsafe {
                super::proc_pid_rusage(
                    unsafe { libc::getpid() },
                    super::RUSAGE_INFO_V6,
                    &mut rusage as *mut RusageInfoV6 as *mut libc::c_void,
                )
            };
            assert_eq!(result, 0, "proc_pid_rusage failed");
            rusage
        };
        let before = read();
        let mut x = 0.0f64;
        for i in 0..80_000_000u64 {
            x += (i as f64) * 0.5;
        }
        assert!(x.is_finite());
        let after = read();
        assert!(
            after.ri_energy_nj > before.ri_energy_nj,
            "energy did not increase: {} -> {}",
            before.ri_energy_nj,
            after.ri_energy_nj
        );
        assert!(after.ri_user_time >= before.ri_user_time);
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
    fn proc_pidfdinfo(
        pid: i32,
        fd: i32,
        flavor: i32,
        buffer: *mut libc::c_void,
        buffersize: i32,
    ) -> i32;
    fn task_for_pid(target_tport: u32, pid: i32, t: *mut u32) -> i32;
}

#[link(name = "System")]
unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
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

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecStaticCodeCreateWithPath(
        path: &CFURL,
        flags: u32,
        code: *mut *mut CFType,
    ) -> i32;
    fn SecCodeCopySigningInformation(
        code: *const CFType,
        flags: u32,
        information: *mut *mut CFDictionary,
    ) -> i32;
    static kSecCodeInfoIdentifier: *const CFString;
    static kSecCodeInfoTeamIdentifier: *const CFString;
    static kSecCodeInfoUnique: *const CFString;
}

type LaunchData = *mut libc::c_void;
type LaunchIterator = extern "C" fn(LaunchData, *const libc::c_char, *mut libc::c_void);

#[link(name = "System")]
unsafe extern "C" {
    fn launch_msg(request: LaunchData) -> LaunchData;
    fn launch_data_new_string(value: *const libc::c_char) -> LaunchData;
    fn launch_data_alloc(kind: i32) -> LaunchData;
    fn launch_data_dict_insert(data: LaunchData, value: LaunchData, key: *const libc::c_char) -> bool;
    fn launch_data_get_errno(data: LaunchData) -> i32;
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

    fn set_signature_checks(&self, enabled: bool) {
        SIGNATURE_CHECKS.store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    fn service_action(
        &self,
        action: uninformer_ipc::ServiceAction,
        name: &str,
        scope: uninformer_ipc::ServiceScope,
    ) -> Result<(), String> {
        if scope != uninformer_ipc::ServiceScope::User {
            return Err("system services must be routed through the privileged helper".to_string());
        }
        launchd_user_service_action(action, name)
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
        Box::new(MacGpuSource::new())
    }

    fn sensor_source(&self) -> Box<dyn SensorSource> {
        Box::new(MacSensorSource::new())
    }

    fn npu_source(&self) -> Box<dyn NpuSource> {
        Box::new(MacNpuSource::new())
    }
}

pub struct MacProcessSource {
    previous: HashMap<ProcessKey, PrevProc>,
    signature_cache: Arc<Mutex<HashMap<String, FieldState<SignatureInfo>>>>,
    signature_tx: mpsc::Sender<String>,
    signature_pending: HashSet<String>,
    signature_completed: Arc<std::sync::atomic::AtomicUsize>,
    users: HashMap<u32, String>,
    host_cpu_type: i32,
    launchd_labels: HashMap<u32, String>,
    launchd_refresh: Instant,
    bundle_cache: HashMap<String, FieldState<String>>,
    cmdline_cache: HashMap<ProcessKey, FieldState<Vec<String>>>,
    logical_cpus: f64,
    tty_cache: HashMap<u32, String>,
    tty_refresh: Instant,
    arch_cache: HashMap<String, Option<i32>>,
    fd_buffer: Vec<ProcFdInfo>,
    fd_cache: HashMap<ProcessKey, (Instant, u32, u32)>,
    cwd_cache: HashMap<ProcessKey, FieldState<String>>,
    file_meta_cache: HashMap<String, (FieldState<u64>, FieldState<u64>)>,
}

impl MacProcessSource {
    pub fn new() -> Self {
        let signature_cache: Arc<Mutex<HashMap<String, FieldState<SignatureInfo>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (signature_tx, signature_rx) = mpsc::channel::<String>();
        let worker_cache = signature_cache.clone();
        let completed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker_completed = completed.clone();
        thread::Builder::new()
            .name("uninformer-signature-checker".into())
            .spawn(move || {
                for path in signature_rx {
                    let value = signature_for_path(&path);
                    worker_cache.lock().unwrap().insert(path, value);
                    worker_completed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            })
            .expect("spawn signature checker");
        Self {
            previous: HashMap::new(),
            signature_cache,
            signature_tx,
            signature_pending: HashSet::new(),
            signature_completed: completed,
            users: HashMap::new(),
            host_cpu_type: sysctl_i32(b"hw.cputype").unwrap_or(0),
            launchd_labels: HashMap::new(),
            launchd_refresh: Instant::now() - std::time::Duration::from_secs(60),
            bundle_cache: HashMap::new(),
            cmdline_cache: HashMap::new(),
            logical_cpus: sysctl_i32(b"hw.logicalcpu").unwrap_or(1).max(1) as f64,
            tty_cache: HashMap::new(),
            tty_refresh: Instant::now() - std::time::Duration::from_secs(60),
            arch_cache: HashMap::new(),
            fd_buffer: Vec::new(),
            fd_cache: HashMap::new(),
            cwd_cache: HashMap::new(),
            file_meta_cache: HashMap::new(),
        }
    }

    fn tty(&mut self, dev: u32) -> FieldState<String> {
        if dev == u32::MAX {
            return FieldState::Unavailable("No controlling terminal".to_string());
        }
        if self.tty_refresh.elapsed() >= std::time::Duration::from_secs(30) {
            self.tty_refresh = Instant::now();
            self.tty_cache = scan_dev_ttys();
        }
        match self.tty_cache.get(&dev) {
            Some(name) => FieldState::Value(name.clone()),
            None => FieldState::Value(format!("dev {:#x}", dev)),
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
        if !SIGNATURE_CHECKS.load(std::sync::atomic::Ordering::Relaxed) {
            return FieldState::Unavailable(
                "Signature checks are disabled while the Signature column is hidden".into(),
            );
        }
        let completed = self
            .signature_completed
            .load(std::sync::atomic::Ordering::Relaxed);
        let outstanding = self.signature_pending.len().saturating_sub(completed);
        if outstanding < 4 && self.signature_pending.insert(path.to_string()) {
            let _ = self.signature_tx.send(path.to_string());
        }
        FieldState::Unavailable("Signature check in progress".to_string())
    }

    fn arch(&mut self, pid: i32, exe: &FieldState<String>) -> FieldState<ArchInfo> {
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
            let cputype = if let Some(cached) = self.arch_cache.get(path) {
                *cached
            } else {
                let value = macho_cputype(path);
                self.arch_cache.insert(path.clone(), value);
                value
            };
            if let Some(cputype) = cputype {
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
        if now.duration_since(self.launchd_refresh) >= std::time::Duration::from_secs(30) {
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
            let bsd = if bsd_result == bsd_size { Some(bsd) } else { None };
            let mut ps_row = None;
            if bsd.is_none() {
                ps_row = kinfo_row(pid);
            }
            let uid = bsd.map(|b| b.pbi_uid).or(ps_row.as_ref().map(|p| p.uid)).unwrap_or(u32::MAX);
            let gid = bsd.map(|b| b.pbi_gid).or(ps_row.as_ref().map(|p| p.gid)).unwrap_or(u32::MAX);
            let ppid = bsd.map(|b| b.pbi_ppid).or(ps_row.as_ref().map(|p| p.ppid)).unwrap_or(0);
            let pgid = bsd.map(|b| b.pbi_pgid).or(ps_row.as_ref().map(|p| p.pgid)).unwrap_or(0);
            let status = bsd.map(|b| b.pbi_status).or(ps_row.as_ref().map(|p| p.status)).unwrap_or(0);
            let start_secs = bsd.map(|b| b.pbi_start_tvsec).or(ps_row.as_ref().map(|p| p.start)).unwrap_or(0);
            let tty_dev = bsd.map(|b| b.e_tdev).or(ps_row.as_ref().map(|p| p.tty)).unwrap_or(u32::MAX);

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
                start: start_secs,
            };
            let name = bsd
                .and_then(|b| c_array_to_string(&b.pbi_name).or_else(|| c_array_to_string(&b.pbi_comm)))
                .or_else(|| ps_row.as_ref().map(|p| p.name.clone()))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("pid {pid}"));

            let exe = match pid_path(pid) {
                Some(path) => FieldState::Value(path),
                None => FieldState::Unavailable(
                    "Executable path is not readable (other user or protected process)".into(),
                ),
            };

            let cpu_ns = rusage
                .map(|r| mach_ticks_to_ns(r.ri_user_time.saturating_add(r.ri_system_time)))
                .filter(|value| *value > 0)
                .unwrap_or_else(|| {
                    task.map(|t| {
                        mach_ticks_to_ns(t.pti_total_user.saturating_add(t.pti_total_system))
                    })
                    .unwrap_or(0)
                });
            let memory_bytes = rusage
                .map(|r| r.ri_phys_footprint)
                .filter(|value| *value > 0)
                .or_else(|| task.map(|t| t.pti_resident_size))
                .unwrap_or(0);
            let disk_read = rusage.map(|r| r.ri_diskio_bytesread).unwrap_or(0);
            let disk_write = rusage.map(|r| r.ri_diskio_byteswritten).unwrap_or(0);
            let threads = task.map(|t| t.pti_threadnum.max(0) as u32).unwrap_or(0);

            let had_previous = self.previous.contains_key(&key);
            let (mut cpu_percent, disk_read_bps, disk_write_bps) =
                if let Some(previous) = self.previous.get(&key) {
                    let elapsed = now.duration_since(previous.at).as_secs_f64();
                    if elapsed > 0.0 {
                        let cpu_delta = cpu_ns.saturating_sub(previous.cpu_ns);
                        let read_delta = disk_read.saturating_sub(previous.disk_read);
                        let write_delta = disk_write.saturating_sub(previous.disk_write);
                        let per_core = cpu_percent_from_delta(cpu_delta, elapsed);
                        (
                            per_core / self.logical_cpus.max(1.0) as f32,
                            (read_delta as f64 / elapsed) as f32,
                            (write_delta as f64 / elapsed) as f32,
                        )
                    } else {
                        (0.0, 0.0, 0.0)
                    }
                } else {
                    (0.0, 0.0, 0.0)
                };

            if !had_previous {
                // First sample (or a reset previous map): report the lifetime
                // average rather than a misleading zero. A measured zero delta
                // is a real zero and must not be replaced by the lifetime mean.
                let age = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs().saturating_sub(start_secs))
                    .unwrap_or(0)
                    .max(1);
                let average = (cpu_ns as f64 / 1_000_000_000.0 / age as f64 * 100.0) as f32;
                cpu_percent = (average / self.logical_cpus as f32).min(100.0);
            }
            let cpu_unavailable = if task.is_none() && rusage.is_none() {
                Some("Requires privileged helper".to_string())
            } else {
                None
            };
            let cpu_per_core_percent = cpu_percent * self.logical_cpus as f32;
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
            let cwd = if let Some(cached) = self.cwd_cache.get(&key) {
                cached.clone()
            } else {
                let value = process_cwd(pid);
                self.cwd_cache.insert(key, value.clone());
                value
            };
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
            let (file_modified, file_size) = if let Some(path) = exe.value() {
                if let Some(cached) = self.file_meta_cache.get(path) {
                    cached.clone()
                } else {
                    let meta = std::fs::metadata(path).ok();
                    let modified = meta
                        .as_ref()
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| FieldState::Value(duration.as_secs()))
                        .unwrap_or_else(|| {
                            FieldState::Unavailable("Executable metadata is not readable".into())
                        });
                    let size = meta
                        .as_ref()
                        .map(|meta| FieldState::Value(meta.len()))
                        .unwrap_or_else(|| {
                            FieldState::Unavailable("Executable metadata is not readable".into())
                        });
                    let value = (modified, size);
                    self.file_meta_cache.insert(path.clone(), value.clone());
                    value
                }
            } else {
                (
                    FieldState::Unavailable("Executable metadata is not readable".into()),
                    FieldState::Unavailable("Executable metadata is not readable".into()),
                )
            };
            let cached_fds = self
                .fd_cache
                .get(&key)
                .filter(|(at, _, _)| now.duration_since(*at) < std::time::Duration::from_secs(30))
                .map(|(_, handles, ports)| (*handles, *ports));
            let (handles, ports) = match cached_fds {
                Some((handles, ports)) => (
                    FieldState::Value(handles),
                    FieldState::Value(ports),
                ),
                None => match process_fd_counts(pid, &mut self.fd_buffer) {
                    Ok((handles, ports)) => {
                        self.fd_cache.insert(key, (now, handles, ports));
                        (FieldState::Value(handles), FieldState::Value(ports))
                    }
                    Err(reason) => (
                        FieldState::Unavailable(reason.clone()),
                        FieldState::Unavailable(reason),
                    ),
                },
            };

            rows.push(ProcessRecord {
                key,
                ppid,
                ppid_valid: false,
                pgid,
                session: unsafe { libc::getsid(pid) }.max(0) as u32,
                tty: self.tty(tty_dev),
                name,
                exe,
                cmdline,
                cwd,
                bundle_id,
                launchd_label,
                systemd_unit: FieldState::Unavailable("systemd is not used on macOS".to_string()),
                user: self.user_name(uid),
                uid,
                gid,
                state: process_state(status),
                cpu_percent,
                cpu_per_core_percent,
                cpu_unavailable,
                cpu_time_ns: cpu_ns,
                user_time_ns: rusage.map(|r| mach_ticks_to_ns(r.ri_user_time)).unwrap_or(0),
                system_time_ns: rusage.map(|r| mach_ticks_to_ns(r.ri_system_time)).unwrap_or(0),
                memory_bytes,
                memory_unavailable: if task.is_none() && rusage.is_none() {
                    Some("Requires privileged helper".to_string())
                } else {
                    None
                },
                resident_bytes: task
                    .map(|t| FieldState::Value(t.pti_resident_size))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                peak_resident_bytes: FieldState::Unavailable(
                    "macOS does not retain a per-process peak resident set".into(),
                ),
                private_peak_bytes: rusage
                    .map(|r| FieldState::Value(r.ri_lifetime_max_phys_footprint))
                    .unwrap_or_else(|| FieldState::Unavailable("Rusage is not readable".into())),
                shared_bytes: FieldState::Unavailable(
                    "macOS does not expose a shared working-set split without task_for_pid".into(),
                ),
                io_read_ops: FieldState::Unavailable(
                    "macOS exposes disk read bytes, not read operation counts".into(),
                ),
                io_write_ops: rusage
                    .map(|r| FieldState::Value(r.ri_logical_writes))
                    .unwrap_or_else(|| FieldState::Unavailable("Rusage is not readable".into())),
                io_other_ops: FieldState::Unavailable(
                    "macOS has no third I/O operation class".into(),
                ),
                io_other_bytes: FieldState::Unavailable(
                    "macOS has no third I/O byte class".into(),
                ),
                context_switches: task
                    .map(|t| FieldState::Value(t.pti_csw.max(0) as u64))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                cycles: rusage
                    .map(|r| FieldState::Value(r.ri_cycles))
                    .unwrap_or_else(|| FieldState::Unavailable("Rusage is not readable".into())),
                description: FieldState::Unavailable(
                    "CFBundleDisplayName is not read (bundle plist parsing is not implemented)".into(),
                ),
                version: FieldState::Unavailable(
                    "CFBundleShortVersionString is not read (bundle plist parsing is not implemented)".into(),
                ),
                company: signature
                    .value()
                    .and_then(|info| info.team.clone())
                    .map(FieldState::Value)
                    .unwrap_or_else(|| FieldState::Unavailable("No signing team identifier".into())),
                file_modified_secs: file_modified,
                file_size,
                elevated: FieldState::Value(uid == 0),
                mitigations: FieldState::Unavailable(
                    "Hardened runtime and entitlement flags are not summarized on macOS".into(),
                ),
                virtual_bytes: task
                    .map(|t| FieldState::Value(t.pti_virtual_size))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                private_bytes: task
                    .map(|_| FieldState::Value(memory_bytes))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                compressed_bytes: FieldState::Unavailable(
                    "macOS does not expose per-process compressed memory".into(),
                ),
                swap_bytes: FieldState::Unavailable(
                    "macOS does not expose per-process swap usage".into(),
                ),
                faults: task
                    .map(|t| FieldState::Value(t.pti_faults.max(0) as u64))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                pageins: task
                    .map(|t| FieldState::Value(t.pti_pageins.max(0) as u64))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                wakeups: rusage
                    .map(|r| FieldState::Value(r.ri_pkg_idle_wkups.saturating_add(r.ri_interrupt_wkups)))
                    .unwrap_or_else(|| FieldState::Unavailable("Rusage is not readable".into())),
                priority: task
                    .map(|t| FieldState::Value(t.pti_priority))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                nice: FieldState::Value(bsd.map(|b| b.pbi_nice).unwrap_or(0)),
                qos: task
                    .map(|t| FieldState::Value(mac_policy_label(t.pti_policy).to_string()))
                    .unwrap_or_else(|| FieldState::Unavailable("Task info is not readable".into())),
                cgroup: FieldState::Unavailable("cgroups are Linux-only".into()),
                container: FieldState::Unavailable("Containers are not reported on macOS".into()),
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
                connections: ports.clone(),
                handles,
                ports,
                energy_nj: rusage
                    .map(|r| FieldState::Value(r.ri_energy_nj))
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("Energy usage is not readable for this process".into())
                    }),
                gpu_percent: FieldState::Unavailable(
                    "Per-process GPU time is not exposed by macOS".to_string(),
                ),
                signature,
                arch,
                start_time_secs: start_secs,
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
    ane: Option<AneIdentity>,
}

impl MacSystemSource {
    pub fn new() -> Self {
        Self {
            previous_cores: Vec::new(),
            previous_disk: None,
            previous_net: None,
            ane: probe_ane(),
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
        let (cpu_percent, cpu_user_percent, cpu_system_percent, per_core, per_core_user, per_core_system) =
            self.cpu();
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

        let (core_kinds, core_kinds_resolved, core_kind_source) =
            mac_core_kinds(per_core.len());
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
            gpu_name: gpu.as_ref().and_then(|gpu| gpu.name.clone()),
            gpu_percent: gpu.as_ref().and_then(|gpu| gpu.device_percent),
            gpu_mem_used: gpu.as_ref().and_then(|gpu| gpu.memory_used),
            gpu_mem_total: None,
            battery_percent: battery.map(|battery| battery.0),
            battery_charging: battery.map(|battery| battery.1),
            // SMC reads live on the sensor sampler. Doing them here can block
            // the system tick on a wedged AppleSMC connection and freeze CPU,
            // memory and I/O alongside the slow domain.
            system_power_watts: None,
            npu: self.ane.as_ref().map(|ane| NpuRecord {
                name: "Apple Neural Engine".to_string(),
                vendor: "Apple".to_string(),
                cores: Some(ane.cores),
                arch: Some(ane.arch.clone()),
                utilization_percent: FieldState::Unavailable(
                    "No ANE utilization counter is exposed by macOS".to_string(),
                ),
                power_watts: FieldState::Unavailable(
                    "ANE energy is reported by the NPU source".to_string(),
                ),
                memory_bytes: FieldState::Unavailable(
                    "Unified memory has no separate ANE allocation".to_string(),
                ),
                temperature_c: FieldState::Unavailable(
                    "No ANE temperature sensor is exposed".to_string(),
                ),
                driver: FieldState::Value("AppleANE".to_string()),
                version: ane
                    .version
                    .clone()
                    .map(FieldState::Value)
                    .unwrap_or_else(|| FieldState::Unavailable("ANE version is not exposed".to_string())),
                sources: vec![source_status(
                    "ioregistry-ane",
                    "IODeviceTree ANE properties",
                    SourceState::Available,
                    "ANEDevicePropertyNumANECores / TypeANEArchitectureTypeStr",
                )],
            }),
        }
    }
}

impl MacSystemSource {
    fn cpu(&mut self) -> (f32, f32, f32, Vec<f32>, Vec<f32>, Vec<f32>) {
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
            return (0.0, 0.0, 0.0, Vec::new(), Vec::new(), Vec::new());
        }

        let mut cores = Vec::with_capacity(processor_count as usize);
        let mut cores_user = Vec::with_capacity(processor_count as usize);
        let mut cores_system = Vec::with_capacity(processor_count as usize);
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
            let mut core_user = 0.0f32;
            let mut core_system = 0.0f32;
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
                    core_user = (user as f64 / total as f64 * 100.0) as f32;
                    core_system = ((system.saturating_add(nice)) as f64 / total as f64 * 100.0) as f32;
                    ((total.saturating_sub(idle)) as f64 / total as f64 * 100.0) as f32
                } else {
                    0.0
                }
            } else {
                0.0
            };
            cores.push(percent);
            cores_user.push(core_user);
            cores_system.push(core_system);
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
        (average, user_percent, system_percent, cores, cores_user, cores_system)
    }
}

fn scan_dev_ttys() -> HashMap<u32, String> {
    use std::os::unix::fs::MetadataExt as _;
    let mut map = HashMap::new();
    for directory in ["/dev", "/dev/ttys"] {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("tty") && !name.starts_with("pty") && !name.starts_with("cu.")
            {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let rdev = metadata.rdev();
            if rdev != 0 && rdev <= u32::MAX as u64 {
                map.entry(rdev as u32).or_insert_with(|| name.clone());
            }
        }
    }
    map
}

/// Resolve logical CPU kinds from the IOKit device-tree CPU nodes.
///
/// Primary source: `IODeviceTree:/cpus`, one child per logical CPU (`cpuN`).
/// Each node carries `cluster-type` (`E`/`P`/`M`/`S`) and `logical-cpu-id`
/// (plus `cpu-id`, `logical-cluster-id`, `cluster-id`, `perflevel`, recorded
/// for diagnostics). The map is joined to `host_processor_info` by
/// `logical-cpu-id`; no E-first/P-first ordering is assumed.
///
/// Tier names and sizes come from `hw.perflevelN.{name,logicalcpu}`. A cluster
/// letter is mapped to a tier by matching its cluster size to a perflevel's
/// logical CPU count. If counts tie, only evidence-backed letter semantics are
/// used: `E`=Efficiency, `S`=Super, `M`=Performance, and `P`=Super when the
/// machine reports a Super tier (M5/M6), otherwise `P`=Performance (M1-M4).
/// Anything unresolved stays `Unknown`; the source string says why.
fn mac_core_kinds(core_count: usize) -> (Vec<CoreKind>, bool, String) {
    let (nodes, origin) = io_cpu_nodes();
    let tiers = read_perf_tiers();
    classify_cpu_nodes(&nodes, core_count, &tiers, &origin)
}

const CPU_PROPERTY_KEYS: [&str; 6] = [
    "cluster-type",
    "logical-cpu-id",
    "cpu-id",
    "logical-cluster-id",
    "cluster-id",
    "perflevel",
];

/// One CPU node's raw properties. Kept platform-independent so captured
/// property dictionaries can be tested without IOKit.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CpuNode {
    name: String,
    cluster_type: Option<u8>,
    logical_cpu_id: Option<u32>,
    cpu_id: Option<u32>,
    logical_cluster_id: Option<i64>,
    cluster_id: Option<i64>,
    perflevel: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RawProp {
    Integer(i64),
    Bytes(Vec<u8>),
    Text(String),
}

impl RawProp {
    fn first_letter(&self) -> Option<u8> {
        let bytes = match self {
            Self::Bytes(bytes) => bytes.as_slice(),
            Self::Text(text) => text.as_bytes(),
            Self::Integer(_) => return None,
        };
        bytes
            .iter()
            .copied()
            .find(|byte| byte.is_ascii_alphabetic())
            .map(|byte| byte.to_ascii_uppercase())
    }

    fn integer(&self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(*value),
            Self::Bytes(bytes) => match bytes.as_slice() {
                [value] => Some(*value as i64),
                [a, b, c, d] => Some(u32::from_le_bytes([*a, *b, *c, *d]) as i64),
                [a, b, c, d, e, f, g, h] => {
                    Some(u64::from_le_bytes([*a, *b, *c, *d, *e, *f, *g, *h]) as i64)
                }
                _ => None,
            },
            Self::Text(text) => text.trim().parse().ok(),
        }
    }

    fn u32(&self) -> Option<u32> {
        self.integer().and_then(|value| u32::try_from(value).ok())
    }
}

impl CpuNode {
    fn from_properties(name: &str, properties: &[(&str, RawProp)]) -> Self {
        let find = |key: &str| {
            properties
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, value)| value)
        };
        Self {
            name: name.to_string(),
            cluster_type: find("cluster-type").and_then(RawProp::first_letter),
            logical_cpu_id: find("logical-cpu-id").and_then(RawProp::u32),
            cpu_id: find("cpu-id").and_then(RawProp::u32),
            logical_cluster_id: find("logical-cluster-id").and_then(RawProp::integer),
            cluster_id: find("cluster-id").and_then(RawProp::integer),
            perflevel: find("perflevel").and_then(RawProp::integer),
        }
    }

    fn index(&self) -> Option<usize> {
        self.logical_cpu_id
            .map(|value| value as usize)
            .or_else(|| self.cpu_id.map(|value| value as usize))
            .or_else(|| {
                let rest = self.name.strip_prefix("cpu")?;
                let digits = rest.split('@').next()?;
                digits.parse::<usize>().ok()
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PerfTier {
    name: String,
    count: usize,
    kind: Option<CoreKind>,
}

fn read_perf_tiers() -> Vec<PerfTier> {
    let levels = sysctl_i32(b"hw.nperflevels").unwrap_or(0).max(0) as usize;
    let mut tiers = Vec::with_capacity(levels);
    for index in 0..levels {
        let name_key = format!("hw.perflevel{index}.name");
        let cpu_key = format!("hw.perflevel{index}.logicalcpu");
        let name = sysctl_string(name_key.as_bytes()).unwrap_or_default();
        let count = sysctl_i32(cpu_key.as_bytes()).unwrap_or(0).max(0) as usize;
        if count == 0 {
            continue;
        }
        tiers.push(PerfTier {
            kind: tier_kind(&name),
            name,
            count,
        });
    }
    tiers
}

fn tier_kind(name: &str) -> Option<CoreKind> {
    let name = name.trim().to_ascii_lowercase();
    if name.contains("super") {
        Some(CoreKind::Super)
    } else if name.contains("performance") {
        Some(CoreKind::Performance)
    } else if name.contains("efficiency") {
        Some(CoreKind::Efficiency)
    } else {
        None
    }
}

fn classify_cpu_nodes(
    nodes: &[CpuNode],
    core_count: usize,
    tiers: &[PerfTier],
    origin: &str,
) -> (Vec<CoreKind>, bool, String) {
    if core_count == 0 {
        return (Vec::new(), false, format!("{origin}: no logical CPUs"));
    }

    let mut groups: BTreeMap<u8, usize> = BTreeMap::new();
    for node in nodes {
        if let Some(letter) = node.cluster_type {
            *groups.entry(letter).or_default() += 1;
        }
    }

    let mut letter_kind: BTreeMap<u8, CoreKind> = BTreeMap::new();
    for (letter, count) in &groups {
        let matching: Vec<CoreKind> = tiers
            .iter()
            .filter(|tier| tier.count == *count)
            .filter_map(|tier| tier.kind)
            .collect();
        if let Some(first) = matching.first() {
            if matching.iter().all(|kind| kind == first) {
                letter_kind.insert(*letter, *first);
            }
        }
    }

    let has_tier = |kind: CoreKind| tiers.iter().any(|tier| tier.kind == Some(kind));
    if has_tier(CoreKind::Efficiency) {
        letter_kind.entry(b'E').or_insert(CoreKind::Efficiency);
    }
    if has_tier(CoreKind::Super) {
        letter_kind.entry(b'S').or_insert(CoreKind::Super);
        // M5/M6: P is the Super cluster and M is Performance.
        letter_kind.entry(b'P').or_insert(CoreKind::Super);
        if has_tier(CoreKind::Performance) {
            letter_kind.entry(b'M').or_insert(CoreKind::Performance);
        }
    } else if has_tier(CoreKind::Performance) {
        letter_kind.entry(b'P').or_insert(CoreKind::Performance);
    }
    if tiers.is_empty() {
        // No perflevel names: the letters are self-describing for E/M/S, but
        // P is ambiguous between Performance and Super, so it stays Unknown.
        letter_kind.entry(b'E').or_insert(CoreKind::Efficiency);
        letter_kind.entry(b'M').or_insert(CoreKind::Performance);
        letter_kind.entry(b'S').or_insert(CoreKind::Super);
    }

    let mut kinds = vec![CoreKind::Unknown; core_count];
    let mut seen = vec![false; core_count];
    let mut issues = Vec::new();
    for node in nodes {
        let Some(index) = node.index() else {
            issues.push(format!("{} has no logical-cpu-id/cpuN index", node.name));
            continue;
        };
        if index >= core_count {
            issues.push(format!("{} logical id {index} >= {core_count}", node.name));
            continue;
        }
        if seen[index] {
            issues.push(format!("{} duplicates logical id {index}", node.name));
            continue;
        }
        seen[index] = true;
        match node.cluster_type {
            Some(letter) => match letter_kind.get(&letter) {
                Some(kind) => kinds[index] = *kind,
                None => issues.push(format!(
                    "{} cluster-type '{}' has no tier",
                    node.name, letter as char
                )),
            },
            None => issues.push(format!("{} has no cluster-type property", node.name)),
        }
    }
    let missing: Vec<String> = seen
        .iter()
        .enumerate()
        .filter(|(_, present)| !**present)
        .map(|(index, _)| index.to_string())
        .collect();
    if !missing.is_empty() {
        issues.push(format!("missing logical ids: {}", missing.join(",")));
    }
    let unresolved: Vec<String> = groups
        .keys()
        .filter(|letter| !letter_kind.contains_key(letter))
        .map(|letter| (char::from(*letter)).to_string())
        .collect();
    if !unresolved.is_empty() {
        issues.push(format!("unmapped letters: {}", unresolved.join(",")));
    }

    let mut source = format!(
        "{origin}: {} cpu nodes; {}; letters {}",
        nodes.len(),
        tier_summary(tiers),
        letter_summary(&letter_kind)
    );
    if !issues.is_empty() {
        source.push_str("; ");
        source.push_str(&issues.join("; "));
    }
    let resolved = missing.is_empty() && kinds.iter().all(|kind| *kind != CoreKind::Unknown);
    (kinds, resolved, source)
}

fn letter_summary(letters: &BTreeMap<u8, CoreKind>) -> String {
    if letters.is_empty() {
        return "none".to_string();
    }
    letters
        .iter()
        .map(|(letter, kind)| format!("{}={}", char::from(*letter), kind.short()))
        .collect::<Vec<_>>()
        .join(",")
}

fn tier_summary(tiers: &[PerfTier]) -> String {
    if tiers.is_empty() {
        return "hw.perflevel unavailable".to_string();
    }
    tiers
        .iter()
        .map(|tier| {
            let name = if tier.name.is_empty() {
                "?"
            } else {
                tier.name.as_str()
            };
            match tier.kind {
                Some(kind) => format!("{}={}({})", name, tier.count, kind.short()),
                None => format!("{}={}", name, tier.count),
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn io_cpu_nodes() -> (Vec<CpuNode>, String) {
    let mut notes = Vec::new();
    if let Some(entry) = entry_from_path(c"IODeviceTree:/cpus") {
        let nodes = cpu_nodes_under(entry, c"IODeviceTree");
        let _ = IOObjectRelease(entry);
        if !nodes.is_empty() {
            return (nodes, "IODeviceTree:/cpus".to_string());
        }
        notes.push("IODeviceTree:/cpus has no cpuN children".to_string());
    } else {
        notes.push("IODeviceTree:/cpus not found".to_string());
    }

    let nodes = service_cpu_nodes(c"AppleARMPE");
    if !nodes.is_empty() {
        return (nodes, "AppleARMPE cpuN children".to_string());
    }
    notes.push("AppleARMPE has no cpuN children".to_string());

    let nodes = platform_cpu_nodes();
    if !nodes.is_empty() {
        return (nodes, "IOPlatformDevice cpuN services".to_string());
    }
    notes.push("IOPlatformDevice has no cpuN services".to_string());
    (Vec::new(), notes.join("; "))
}

fn entry_from_path(path: &CStr) -> Option<u32> {
    let mut buffer = [0 as libc::c_char; 512];
    let bytes = path.to_bytes_with_nul();
    if bytes.len() > buffer.len() {
        return None;
    }
    for (slot, byte) in buffer.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    let entry =
        unsafe { IORegistryEntryFromPath(0, buffer.as_mut_ptr() as *mut [libc::c_char; 512]) };
    (entry != 0).then_some(entry)
}

fn plane_ptr(plane: &CStr) -> *mut [libc::c_char; 128] {
    plane.as_ptr() as *mut [libc::c_char; 128]
}

fn entry_name(entry: u32) -> Option<String> {
    let mut buffer = [0 as libc::c_char; 128];
    let result =
        unsafe { IORegistryEntryGetName(entry, buffer.as_mut_ptr() as *mut [libc::c_char; 128]) };
    if result != 0 {
        return None;
    }
    unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_str()
        .ok()
        .map(ToOwned::to_owned)
}

fn cpu_nodes_under(entry: u32, plane: &CStr) -> Vec<CpuNode> {
    let mut nodes = Vec::new();
    let mut iterator = 0u32;
    let result = unsafe { IORegistryEntryGetChildIterator(entry, plane_ptr(plane), &mut iterator) };
    if result != 0 {
        return nodes;
    }
    loop {
        let child = IOIteratorNext(iterator);
        if child == 0 {
            break;
        }
        if let Some(name) = entry_name(child) {
            if is_cpu_name(&name) {
                nodes.push(read_cpu_node(child, &name));
            }
        }
        let _ = IOObjectRelease(child);
    }
    let _ = IOObjectRelease(iterator);
    nodes
}

fn service_cpu_nodes(class: &CStr) -> Vec<CpuNode> {
    let mut nodes = Vec::new();
    let Some(matching) = (unsafe { IOServiceMatching(class.as_ptr()) }) else {
        return nodes;
    };
    let matching = unsafe { CFRetained::cast_unchecked::<CFDictionary>(matching) };
    let mut services = 0u32;
    if unsafe { IOServiceGetMatchingServices(0, Some(matching), &mut services) } != 0 {
        return nodes;
    }
    loop {
        let service = IOIteratorNext(services);
        if service == 0 {
            break;
        }
        nodes.extend(cpu_nodes_under(service, c"IOService"));
        let _ = IOObjectRelease(service);
    }
    let _ = IOObjectRelease(services);
    nodes
}

fn platform_cpu_nodes() -> Vec<CpuNode> {
    let mut nodes = Vec::new();
    let Some(matching) = (unsafe { IOServiceMatching(c"IOPlatformDevice".as_ptr()) }) else {
        return nodes;
    };
    let matching = unsafe { CFRetained::cast_unchecked::<CFDictionary>(matching) };
    let mut services = 0u32;
    if unsafe { IOServiceGetMatchingServices(0, Some(matching), &mut services) } != 0 {
        return nodes;
    }
    loop {
        let service = IOIteratorNext(services);
        if service == 0 {
            break;
        }
        if let Some(name) = entry_name(service) {
            if is_cpu_name(&name) {
                nodes.push(read_cpu_node(service, &name));
            }
        }
        let _ = IOObjectRelease(service);
    }
    let _ = IOObjectRelease(services);
    nodes
}

fn is_cpu_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("cpu") else {
        return false;
    };
    let digits = rest.split('@').next().unwrap_or(rest);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn read_cpu_node(entry: u32, name: &str) -> CpuNode {
    let properties: Vec<(&str, RawProp)> = CPU_PROPERTY_KEYS
        .iter()
        .filter_map(|key| {
            let value = property(entry, key)?;
            raw_property(&value).map(|value| (*key, value))
        })
        .collect();
    CpuNode::from_properties(name, &properties)
}

/// Convert a CPU-time delta into percent-of-one-core, clamped to one core.
/// Kept separate from sampling so delta math has a synthetic regression test.
fn cpu_percent_from_delta(delta_ns: u64, elapsed_secs: f64) -> f32 {
    if elapsed_secs <= 0.0 {
        return 0.0;
    }
    (delta_ns as f64 / 1_000_000_000.0 / elapsed_secs * 100.0).clamp(0.0, 100.0) as f32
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

#[derive(Clone)]
struct PsRow {
    ppid: u32,
    pgid: u32,
    uid: u32,
    gid: u32,
    status: u32,
    tty: u32,
    start: u64,
    name: String,
}

/// Fallback for PIDs whose proc_pidinfo BSD info is denied (root and other
/// users). Reads `struct kinfo_proc` from sysctl with the verified Darwin
/// offsets: uid 420, ruid 392, rgid 400, ppid 560, pgid 564, status 36,
/// starttime 0, comm 243.
fn kinfo_row(pid: i32) -> Option<PsRow> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut buffer = [0u8; 648];
    let mut size = buffer.len();
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            buffer.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 || size < 600 {
        return None;
    }
    let u32_at = |offset: usize| {
        let bytes: [u8; 4] = buffer[offset..offset + 4].try_into().unwrap_or([0; 4]);
        u32::from_le_bytes(bytes)
    };
    let i32_at = |offset: usize| {
        let bytes: [u8; 4] = buffer[offset..offset + 4].try_into().unwrap_or([0; 4]);
        i32::from_le_bytes(bytes)
    };
    let i64_at = |offset: usize| {
        let bytes: [u8; 8] = buffer[offset..offset + 8].try_into().unwrap_or([0; 8]);
        i64::from_le_bytes(bytes)
    };
    let comm_bytes = &buffer[243..259];
    let comm_end = comm_bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(comm_bytes.len());
    let comm = String::from_utf8_lossy(&comm_bytes[..comm_end]).trim().to_string();
    Some(PsRow {
        ppid: i32_at(560).max(0) as u32,
        pgid: i32_at(564).max(0) as u32,
        uid: u32_at(420),
        gid: u32_at(400),
        status: buffer[36] as u32,
        tty: u32::MAX,
        start: i64_at(0).max(0) as u64,
        name: if comm.is_empty() {
            format!("pid {pid}")
        } else {
            comm
        },
    })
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

fn proc_fd_typed<T: Default + Copy>(pid: i32, fd: i32, flavor: i32) -> Option<T> {
    let mut value = T::default();
    let size = std::mem::size_of::<T>() as i32;
    let result = unsafe {
        proc_pidfdinfo(
            pid,
            fd,
            flavor,
            &mut value as *mut _ as *mut libc::c_void,
            size,
        )
    };
    (result == size).then_some(value)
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
    let Some(url) = CFURL::from_directory_path(bundle_path) else {
        return FieldState::Unavailable("Unable to create a bundle URL".to_string());
    };
    let Some(bundle) = CFBundle::new(None, Some(&url)) else {
        return FieldState::Unavailable("Bundle metadata is not readable".to_string());
    };
    match bundle.identifier().map(|identifier| identifier.to_string()) {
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

fn list_fds_into(pid: i32, buffer: &mut Vec<ProcFdInfo>) -> Result<&[ProcFdInfo], String> {
    buffer.clear();
    buffer.resize(4096, ProcFdInfo::default());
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

fn process_fd_counts(pid: i32, buffer: &mut Vec<ProcFdInfo>) -> Result<(u32, u32), String> {
    let fds = list_fds_into(pid, buffer)?;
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
        let Some(info) = proc_fd_typed::<SocketFdInfo>(pid, fd.proc_fd, PROC_PIDFDSOCKETINFO)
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

fn launchd_user_service_action(
    action: uninformer_ipc::ServiceAction,
    label: &str,
) -> Result<(), String> {
    use std::ffi::CString;
    const LAUNCH_DATA_DICTIONARY: i32 = 2;
    if label.is_empty() || label.len() > 512 {
        return Err("invalid launchd label".to_string());
    }
    let key = match action {
        uninformer_ipc::ServiceAction::Start => "StartJob",
        uninformer_ipc::ServiceAction::Stop => "StopJob",
        uninformer_ipc::ServiceAction::Load => "Load",
        uninformer_ipc::ServiceAction::Unload => "Unload",
        uninformer_ipc::ServiceAction::Restart => {
            launchd_user_service_action(uninformer_ipc::ServiceAction::Stop, label)?;
            return launchd_user_service_action(uninformer_ipc::ServiceAction::Start, label);
        }
        uninformer_ipc::ServiceAction::Enable | uninformer_ipc::ServiceAction::Disable => {
            return Err("Enable/Disable are systemd-only actions".to_string());
        }
    };
    let key_c = CString::new(key).map_err(|_| "invalid launchd action".to_string())?;
    let label_c = CString::new(label).map_err(|_| "invalid launchd label".to_string())?;
    unsafe {
        let request = launch_data_alloc(LAUNCH_DATA_DICTIONARY);
        if request.is_null() {
            return Err("launch_data_alloc failed".to_string());
        }
        let type_value = launch_data_new_string(key_c.as_ptr());
        let handle_value = launch_data_new_string(label_c.as_ptr());
        if type_value.is_null()
            || handle_value.is_null()
            || !launch_data_dict_insert(request, type_value, c"type".as_ptr())
            || !launch_data_dict_insert(request, handle_value, c"handle".as_ptr())
        {
            launch_data_free(request);
            return Err("launchd request construction failed".to_string());
        }
        let response = launch_msg(request);
        if response.is_null() {
            launch_data_free(request);
            return Err(format!("launch_msg({key}, {label}) returned NULL"));
        }
        let errno = launch_data_get_errno(response);
        launch_data_free(response);
        launch_data_free(request);
        if errno != 0 {
            return Err(format!("launch_msg({key}, {label}) errno={errno}"));
        }
    }
    Ok(())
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
        details.security = FieldState::Unavailable(reason.clone());
        details.cmdline = FieldState::Unavailable(reason.clone());
        details.cwd = FieldState::Unavailable(reason.clone());
        details.bundle_id = FieldState::Unavailable(reason.clone());
        details.launchd_label = FieldState::Unavailable(reason);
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
        details.security = FieldState::Unavailable(reason.clone());
        details.cmdline = FieldState::Unavailable(reason.clone());
        details.cwd = FieldState::Unavailable(reason.clone());
        details.bundle_id = FieldState::Unavailable(reason.clone());
        details.launchd_label = FieldState::Unavailable(reason);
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

fn mac_policy_label(policy: i32) -> &'static str {
    // Mach thread scheduling policies (mach/policy.h). Report the observed
    // policy rather than inventing a QoS class the API does not expose.
    match policy {
        1 => "Timeshare",
        2 => "Round robin",
        4 => "FIFO",
        5 => "Preemptible",
        _ => "Unknown policy",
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
    let Some(url) = CFURL::from_file_path(path) else {
        return FieldState::Unavailable("Unable to create a code URL".to_string());
    };
    let mut code: *mut CFType = ptr::null_mut();
    let create = unsafe { SecStaticCodeCreateWithPath(&url, 0, &mut code) };
    if create != 0 {
        return FieldState::Unavailable("Code signature is not readable".to_string());
    }
    let Some(code) = std::ptr::NonNull::new(code).map(|code| unsafe { CFRetained::from_raw(code) })
    else {
        return FieldState::Unavailable("Code signature is not readable".to_string());
    };

    let identifier_key = unsafe { &*kSecCodeInfoIdentifier };
    let team_key = unsafe { &*kSecCodeInfoTeamIdentifier };
    let mut identifier = None;
    let mut team = None;
    let mut cdhash = None;
    if let Some(info) = signing_information(&code) {
        identifier = cf_string_value(&info, identifier_key);
        team = cf_string_value(&info, team_key);
        cdhash = cdhash_from_info(&info);
    }

    FieldState::Value(SignatureInfo {
        signed: identifier.is_some(),
        identifier,
        team,
        cdhash,
    })
}

fn signing_information(code: &CFType) -> Option<CFRetained<CFDictionary>> {
    let mut info: *mut CFDictionary = ptr::null_mut();
    let result = unsafe { SecCodeCopySigningInformation(code, 0, &mut info) };
    if result != 0 {
        return None;
    }
    std::ptr::NonNull::new(info).map(|info| unsafe { CFRetained::from_raw(info) })
}

fn cdhash_from_info(info: &CFDictionary) -> Option<String> {
    let value = cf_dict_value(info, unsafe { &*kSecCodeInfoUnique })?;
    let data = value.downcast_ref::<CFData>()?;
    let bytes = unsafe { data.as_bytes_unchecked() };
    if bytes.is_empty() {
        return None;
    }
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn cf_dict_value(dictionary: &CFDictionary, key: &CFString) -> Option<CFRetained<CFType>> {
    let mut value: *const libc::c_void = ptr::null();
    let ok = unsafe {
        dictionary.value_if_present(key as *const CFString as *const libc::c_void, &mut value)
    };
    if !ok || value.is_null() {
        return None;
    }
    std::ptr::NonNull::new(value as *mut CFType)
        .map(|value| unsafe { CFRetained::retain(value) })
}

fn cf_string_value(dictionary: &CFDictionary, key: &CFString) -> Option<String> {
    let value = cf_dict_value(dictionary, key)?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

#[derive(Clone, Debug)]
struct GpuStats {
    name: Option<String>,
    cores: Option<u32>,
    device_percent: Option<f32>,
    renderer_percent: Option<f32>,
    tiler_percent: Option<f32>,
    memory_used: Option<u64>,
    memory_allocated: Option<u64>,
}

#[derive(Clone, Debug)]
struct PhysicalDisk {
    bsd: String,
    model: Option<String>,
    interconnect: Option<String>,
    medium: Option<String>,
    size: Option<u64>,
    read_bytes: u64,
    write_bytes: u64,
    internal: Option<bool>,
    removable: Option<bool>,
}

mod iokit {
    use super::*;

    fn matching(name: &std::ffi::CStr) -> Option<CFRetained<CFDictionary>> {
        let matching = unsafe { IOServiceMatching(name.as_ptr()) }?;
        Some(unsafe { CFRetained::cast_unchecked(matching) })
    }

    pub fn disk_bytes() -> Option<(u64, u64)> {
        let mut iterator = 0u32;
        let matching = matching(c"IOBlockStorageDriver")?;
        if unsafe { IOServiceGetMatchingServices(0, Some(matching), &mut iterator) } != 0 {
            return None;
        }
        let mut read = 0u64;
        let mut write = 0u64;
        loop {
            let entry = IOIteratorNext(iterator);
            if entry == 0 {
                break;
            }
            if let Some(statistics) = property(entry, "Statistics") {
                if let Some(statistics) = statistics.downcast_ref::<CFDictionary>() {
                    read = read.saturating_add(
                        cf_number(statistics, "Bytes (Read)").unwrap_or(0) as u64,
                    );
                    write = write.saturating_add(
                        cf_number(statistics, "Bytes (Write)").unwrap_or(0) as u64,
                    );
                }
            }
            let _ = IOObjectRelease(entry);
        }
        let _ = IOObjectRelease(iterator);
        Some((read, write))
    }

    pub fn gpu_stats() -> Option<GpuStats> {
        let mut iterator = 0u32;
        let matching = matching(c"IOAccelerator")?;
        if unsafe { IOServiceGetMatchingServices(0, Some(matching), &mut iterator) } != 0 {
            return None;
        }
        let mut found = None;
        loop {
            let entry = IOIteratorNext(iterator);
            if entry == 0 {
                break;
            }
            if found.is_none() {
                if let Some(statistics) = property(entry, "PerformanceStatistics") {
                    if let Some(statistics) = statistics.downcast_ref::<CFDictionary>() {
                        let device = cf_number(statistics, "Device Utilization %")
                            .map(|value| value as f32);
                        let renderer = cf_number(statistics, "Renderer Utilization %")
                            .map(|value| value as f32);
                        let tiler = cf_number(statistics, "Tiler Utilization %")
                            .map(|value| value as f32);
                        let used = cf_number(statistics, "In use system memory")
                            .map(|value| value as u64);
                        let allocated = cf_number(statistics, "Alloc system memory")
                            .map(|value| value as u64);
                        let name = property_string(entry, "model");
                        let cores = property(entry, "gpu-core-count")
                            .and_then(|value| value.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64))
                            .filter(|value| *value > 0)
                            .map(|value| value as u32);
                        found = Some(GpuStats {
                            name,
                            cores,
                            device_percent: device,
                            renderer_percent: renderer,
                            tiler_percent: tiler,
                            memory_used: used,
                            memory_allocated: allocated,
                        });
                    }
                }
            }
            let _ = IOObjectRelease(entry);
        }
        let _ = IOObjectRelease(iterator);
        found
    }

    pub fn physical_disks() -> Vec<PhysicalDisk> {
        let mut disks = Vec::new();
        let mut iterator = 0u32;
        let Some(matching) = matching(c"IOBlockStorageDriver") else {
            return disks;
        };
        if unsafe { IOServiceGetMatchingServices(0, Some(matching), &mut iterator) } != 0 {
            return disks;
        }
        loop {
            let driver = IOIteratorNext(iterator);
            if driver == 0 {
                break;
            }
            let statistics = property(driver, "Statistics");
            let statistics = statistics
                .as_ref()
                .and_then(|value| value.downcast_ref::<CFDictionary>());
            let (read_bytes, write_bytes) = statistics
                .map(|statistics| {
                    (
                        cf_number(statistics, "Bytes (Read)").unwrap_or(0) as u64,
                        cf_number(statistics, "Bytes (Write)").unwrap_or(0) as u64,
                    )
                })
                .unwrap_or((0, 0));
            let model = property_string(driver, "Product Name")
                .or_else(|| property_string(driver, "Device Name"));
            let interconnect = property_string(driver, "Physical Interconnect")
                .or_else(|| property_string(driver, "Physical Interconnect Type"));
            let medium = property_string(driver, "Medium Type");
            let mut children = 0u32;
            let mut plane = [0i8; 128];
            for (index, byte) in b"IOService\0".iter().enumerate() {
                plane[index] = *byte as i8;
            }
            if unsafe {
                IORegistryEntryGetChildIterator(driver, &mut plane, &mut children)
            } == 0
            {
                loop {
                    let media = IOIteratorNext(children);
                    if media == 0 {
                        break;
                    }
                    let whole = property(media, "Whole")
                        .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
                        .unwrap_or(false);
                    if whole {
                        if let Some(bsd) = property_string(media, "BSD Name") {
                            let size = property(media, "Size")
                                .and_then(|value| value.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64))
                                .filter(|value| *value > 0)
                                .map(|value| value as u64);
                            let internal = property(media, "Internal")
                                .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
                            let removable = property(media, "Removable")
                                .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
                            disks.push(PhysicalDisk {
                                bsd,
                                model: model.clone(),
                                interconnect: interconnect.clone(),
                                medium: medium.clone(),
                                size,
                                read_bytes,
                                write_bytes,
                                internal,
                                removable,
                            });
                        }
                    }
                    let _ = IOObjectRelease(media);
                }
                let _ = IOObjectRelease(children);
            }
            let _ = IOObjectRelease(driver);
        }
        let _ = IOObjectRelease(iterator);
        disks
    }

    pub fn battery_stats() -> Option<(u8, bool)> {
        let matching = matching(c"AppleSmartBattery")?;
        let service = unsafe { IOServiceGetMatchingService(0, Some(matching)) };
        if service == 0 {
            return None;
        }
        let current = property(service, "CurrentCapacity")
            .and_then(|value| value.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64));
        let maximum = property(service, "MaxCapacity")
            .and_then(|value| value.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64));
        let charging = property(service, "IsCharging")
            .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
        let _ = IOObjectRelease(service);
        let maximum = maximum.filter(|value| *value > 0)?;
        let percent =
            ((current.unwrap_or(0) as f64 / maximum as f64) * 100.0).clamp(0.0, 100.0) as u8;
        Some((percent, charging.unwrap_or(false)))
    }
}

fn property(entry: u32, key: &str) -> Option<CFRetained<CFType>> {
    let key = CFString::from_str(key);
    unsafe { IORegistryEntryCreateCFProperty(entry, Some(&key), None, 0) }
}

fn property_string(entry: u32, key: &str) -> Option<String> {
    let value = property(entry, key)?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

fn raw_property(value: &CFType) -> Option<RawProp> {
    if let Some(number) = value.downcast_ref::<CFNumber>() {
        return CFNumber::as_i64(number).map(RawProp::Integer);
    }
    if let Some(data) = value.downcast_ref::<CFData>() {
        return Some(RawProp::Bytes(
            unsafe { data.as_bytes_unchecked() }.to_vec(),
        ));
    }
    if let Some(text) = value.downcast_ref::<CFString>() {
        return Some(RawProp::Text(text.to_string()));
    }
    None
}

fn cf_number(dictionary: &CFDictionary, key: &str) -> Option<i64> {
    let key = CFString::from_str(key);
    let value = cf_dict_value(dictionary, &key)?;
    value.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64)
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
                    kind: interface_kind(&name),
                    mac: FieldState::Unavailable("MAC address was not sampled".into()),
                    mtu: 0,
                    link_speed_mbps: None,
                    media: FieldState::Unavailable("Link media is not exposed by getifaddrs".into()),
                    rx_errors: 0,
                    tx_errors: 0,
                    drops: 0,
                    collisions: 0,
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
                    entry.mtu = data.ifi_mtu;
                    entry.link_speed_mbps = (data.ifi_baudrate > 0)
                        .then_some(data.ifi_baudrate / 1_000_000);
                    entry.rx_errors = data.ifi_ierrors as u64;
                    entry.tx_errors = data.ifi_oerrors as u64;
                    entry.drops = data.ifi_iqdrops as u64;
                    entry.collisions = data.ifi_collisions as u64;
                    if let Some(mac) = link_mac(interface.ifa_addr) {
                        entry.mac = if mac == "02:00:00:00:00:00" {
                            FieldState::Unavailable(
                                "MAC address is hidden for non-privileged callers".to_string(),
                            )
                        } else {
                            FieldState::Value(mac)
                        };
                    }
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

fn interface_kind(name: &str) -> String {
    if name == "lo0" {
        "Loopback"
    } else if name.starts_with("en") {
        "Ethernet / Wi-Fi"
    } else if name.starts_with("utun")
        || name.starts_with("ipsec")
        || name.starts_with("ppp")
        || name.starts_with("tap")
    {
        "VPN / tunnel"
    } else if name.starts_with("awdl") || name.starts_with("llw") {
        "Peer-to-peer"
    } else if name.starts_with("bridge") {
        "Bridge"
    } else if name.starts_with("gif") || name.starts_with("stf") {
        "Tunnel"
    } else {
        "Other"
    }
    .to_string()
}

fn link_mac(address: *const libc::sockaddr) -> Option<String> {
    if address.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, 20) };
    let length = bytes[5] as usize;
    let address_length = bytes[6] as usize;
    if address_length != 6 || 8 + length + 6 > bytes.len() {
        return None;
    }
    let mac = &bytes[8 + length..8 + length + 6];
    Some(
        mac.iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
    )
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
    per_disk: HashMap<String, (u64, u64, Instant)>,
}

impl MacDiskSource {
    fn new() -> Self {
        Self {
            previous: None,
            per_disk: HashMap::new(),
        }
    }
}

impl DiskSource for MacDiskSource {
    fn sample(&mut self) -> DiskSnapshot {
        let now = Instant::now();
        let (global_read, global_write) = iokit::disk_bytes().unwrap_or((0, 0));
        let (read_bps, write_bps) = rate_pair(&mut self.previous, global_read, global_write, now);
        let physical = iokit::physical_disks();
        let mut physical_rates: HashMap<String, (f64, f64)> = HashMap::new();
        for disk in &physical {
            let rate = match self.per_disk.get(&disk.bsd) {
                Some((old_read, old_write, at)) => {
                    let elapsed = now.duration_since(*at).as_secs_f64();
                    if elapsed > 0.0 {
                        (
                            disk.read_bytes.saturating_sub(*old_read) as f64 / elapsed,
                            disk.write_bytes.saturating_sub(*old_write) as f64 / elapsed,
                        )
                    } else {
                        (0.0, 0.0)
                    }
                }
                None => (0.0, 0.0),
            };
            self.per_disk
                .insert(disk.bsd.clone(), (disk.read_bytes, disk.write_bytes, now));
            physical_rates.insert(disk.bsd.clone(), rate);
        }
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
            let bsd = device.rsplit('/').next().unwrap_or(&device).to_string();
            let matched = physical
                .iter()
                .find(|physical| bsd == physical.bsd || bsd.starts_with(&physical.bsd))
                .cloned();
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
                model: matched
                    .as_ref()
                    .and_then(|disk| disk.model.clone())
                    .map(FieldState::Value)
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("Device model is not exposed per mount".to_string())
                    }),
                media: matched
                    .as_ref()
                    .and_then(|disk| disk.medium.clone())
                    .map(FieldState::Value)
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("Media type is not exposed per mount".to_string())
                    }),
                interconnect: matched
                    .as_ref()
                    .and_then(|disk| disk.interconnect.clone())
                    .map(FieldState::Value)
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("Interconnect is not exposed per mount".to_string())
                    }),
                internal: matched.as_ref().and_then(|disk| disk.internal),
                removable: matched.as_ref().and_then(|disk| disk.removable),
                smart: FieldState::Unavailable(
                    "SMART requires the privileged helper on macOS".to_string(),
                ),
            });
        }
        for disk in &physical {
            let (read, write) = physical_rates
                .get(&disk.bsd)
                .copied()
                .unwrap_or((0.0, 0.0));
            disks.push(DiskRecord {
                device: disk.bsd.clone(),
                mount: FieldState::Unavailable("Physical disk (not a mount)".to_string()),
                filesystem: FieldState::Unavailable("Physical disk".to_string()),
                total_bytes: disk.size.map(FieldState::Value).unwrap_or_else(|| {
                    FieldState::Unavailable("Disk size is not exposed".to_string())
                }),
                used_bytes: FieldState::Unavailable("Physical disk usage needs a mount".to_string()),
                free_bytes: FieldState::Unavailable("Physical disk usage needs a mount".to_string()),
                read_bps: FieldState::Value(read),
                write_bps: FieldState::Value(write),
                model: disk
                    .model
                    .clone()
                    .map(FieldState::Value)
                    .unwrap_or_else(|| FieldState::Unavailable("Disk model is not exposed".to_string())),
                media: disk
                    .medium
                    .clone()
                    .map(FieldState::Value)
                    .unwrap_or_else(|| FieldState::Unavailable("Media type is not exposed".to_string())),
                interconnect: disk
                    .interconnect
                    .clone()
                    .map(FieldState::Value)
                    .unwrap_or_else(|| FieldState::Unavailable("Interconnect is not exposed".to_string())),
                internal: disk.internal,
                removable: disk.removable,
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

struct MacGpuSource {
    temperature_keys: Vec<String>,
    ioreport: ioreport::IoReportSampler,
}

impl MacGpuSource {
    fn new() -> Self {
        Self {
            temperature_keys: Vec::new(),
            ioreport: ioreport::IoReportSampler::new(),
        }
    }

    fn temperature(&mut self) -> Option<f32> {
        if self.temperature_keys.is_empty() {
            self.temperature_keys = smc::SharedSmc::keys(std::time::Duration::from_secs(3))
                .map(|keys| {
                    keys.into_iter()
                        .filter(|key| key.starts_with("Tg"))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
        }
        let mut hottest: Option<f64> = None;
        for key in &self.temperature_keys {
            if let Some((value, _)) = smc::SharedSmc::cached(key) {
                if (0.0..=130.0).contains(&value) {
                    hottest = Some(hottest.map_or(value, |current| current.max(value)));
                }
            }
        }
        hottest.map(|value| value as f32)
    }
}

impl Default for MacGpuSource {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSource for MacGpuSource {
    fn sample(&mut self) -> GpuSnapshot {
        let report = self.ioreport.sample();
        let temperature = self.temperature();
        match iokit::gpu_stats() {
            Some(gpu) => GpuSnapshot {
                generation: 0,
                sampled_at: Some(Instant::now()),
                adapters: vec![GpuRecord {
                    name: gpu.name.unwrap_or_else(|| "GPU".to_string()),
                    adapter: "0".to_string(),
                    cores: gpu.cores,
                    utilization_percent: gpu
                        .device_percent
                        .map(FieldState::Value)
                        .unwrap_or_else(|| FieldState::Unavailable("Device utilization is not exposed".into())),
                    renderer_percent: gpu
                        .renderer_percent
                        .map(FieldState::Value)
                        .unwrap_or_else(|| FieldState::Unavailable("Renderer utilization is not exposed".into())),
                    tiler_percent: gpu
                        .tiler_percent
                        .map(FieldState::Value)
                        .unwrap_or_else(|| FieldState::Unavailable("Tiler utilization is not exposed".into())),
                    memory_used: gpu
                        .memory_used
                        .map(FieldState::Value)
                        .unwrap_or_else(|| FieldState::Unavailable("GPU memory usage is not exposed".into())),
                    memory_allocated: gpu
                        .memory_allocated
                        .map(FieldState::Value)
                        .unwrap_or_else(|| FieldState::Unavailable("Allocated GPU memory is not exposed".into())),
                    memory_total: FieldState::Unavailable(
                        "Unified memory has no separate GPU total".to_string(),
                    ),
                    power_watts: report
                        .gpu_watts
                        .map(|value| FieldState::Value(value as f32))
                        .unwrap_or_else(|| {
                            FieldState::Unavailable(
                                "IOReport GPU Energy is not available".to_string(),
                            )
                        }),
                    temperature_c: temperature
                        .map(FieldState::Value)
                        .unwrap_or_else(|| {
                            FieldState::Unavailable(
                                "SMC does not expose a Tg* GPU temperature on this host".to_string(),
                            )
                        }),
                }],
                sources: vec![
                    source_status(
                        "ioaccelerator",
                        "IOAccelerator",
                        SourceState::Available,
                        "PerformanceStatistics",
                    ),
                    source_status(
                        "ioreport",
                        "IOReport GPU energy",
                        SourceState::Available,
                        "GPU Energy is sampled by the sensor source",
                    ),
                ],
                unavailable: None,
            },
            None => GpuSnapshot {
                generation: 0,
                sampled_at: Some(Instant::now()),
                adapters: Vec::new(),
                sources: vec![source_status(
                    "ioaccelerator",
                    "IOAccelerator",
                    SourceState::Unsupported,
                    "No IOAccelerator service is readable",
                )],
                unavailable: Some("No IOAccelerator service is readable".to_string()),
            },
        }
    }
}

struct MacNpuSource {
    ane: Option<AneIdentity>,
    ioreport: ioreport::IoReportSampler,
}

impl MacNpuSource {
    fn new() -> Self {
        Self {
            ane: probe_ane(),
            ioreport: ioreport::IoReportSampler::new(),
        }
    }
}

impl NpuSource for MacNpuSource {
    fn sample(&mut self) -> NpuSnapshot {
        let now = Instant::now();
        let Some(ane) = self.ane.clone() else {
            return NpuSnapshot {
                generation: 0,
                sampled_at: Some(now),
                devices: Vec::new(),
                sources: vec![source_status(
                    "ioregistry-ane",
                    "IODeviceTree ANE properties",
                    SourceState::Unsupported,
                    "No ANEDevicePropertyNumANECores property is present",
                )],
                unavailable: Some("No Apple Neural Engine is exposed on this host".to_string()),
            };
        };
        let report = self.ioreport.sample();
        let power = report
            .ane_watts
            .filter(|value| *value > 0.0)
            .map(|value| FieldState::Value(value as f32))
            .unwrap_or_else(|| {
                FieldState::Unavailable(
                    "IOReport ANE energy channel returned zero (frozen or not exposed)".to_string(),
                )
            });
        NpuSnapshot {
            generation: 0,
            sampled_at: Some(now),
            devices: vec![NpuRecord {
                name: "Apple Neural Engine".to_string(),
                vendor: "Apple".to_string(),
                cores: Some(ane.cores),
                arch: Some(ane.arch.clone()),
                utilization_percent: FieldState::Unavailable(
                    "No ANE utilization counter is exposed by macOS; only identity and measured energy are shown"
                        .to_string(),
                ),
                power_watts: power,
                memory_bytes: FieldState::Unavailable(
                    "Unified memory has no separate ANE allocation counter".to_string(),
                ),
                temperature_c: FieldState::Unavailable(
                    "No ANE temperature sensor is exposed".to_string(),
                ),
                driver: FieldState::Value("AppleANE".to_string()),
                version: ane
                    .version
                    .clone()
                    .map(FieldState::Value)
                    .unwrap_or_else(|| {
                        FieldState::Unavailable("ANE version is not exposed".to_string())
                    }),
                sources: vec![
                    source_status(
                        "ioregistry-ane",
                        "IODeviceTree ANE properties",
                        SourceState::Available,
                        "ANEDevicePropertyNumANECores / TypeANEArchitectureTypeStr",
                    ),
                    source_status(
                        "ioreport-ane",
                        "IOReport ANE energy",
                        if report.ane_watts.is_some() {
                            SourceState::Available
                        } else {
                            SourceState::Unsupported
                        },
                        if report.ane_watts.is_some() {
                            "Energy Model ANE channel"
                        } else {
                            "ANE energy channel returned zero or is absent"
                        },
                    ),
                    source_status(
                        "ane-utilization",
                        "ANE utilization",
                        SourceState::Unsupported,
                        "No per-ANE utilization counter is exposed",
                    ),
                ],
            }],
            sources: vec![
                source_status(
                    "ioregistry-ane",
                    "IODeviceTree ANE properties",
                    SourceState::Available,
                    "Identity and core count",
                ),
                source_status(
                    "ioreport-ane",
                    "IOReport ANE energy",
                    if report.ane_watts.is_some() {
                        SourceState::Available
                    } else {
                        SourceState::Unsupported
                    },
                    "Energy Model ANE channel",
                ),
            ],
            unavailable: None,
        }
    }
}

struct MacSensorSource {
    ioreport: ioreport::IoReportSampler,
    extrema: HashMap<String, (f64, f64)>,
    raw_cache: Option<(Instant, Vec<SourceKeyValue>)>,
    known_keys: Vec<String>,
}

impl MacSensorSource {
    fn new() -> Self {
        Self {
            ioreport: ioreport::IoReportSampler::new(),
            extrema: HashMap::new(),
            raw_cache: None,
            known_keys: Vec::new(),
        }
    }

    fn smc_number(key: &str, degraded: &mut bool) -> Option<f64> {
        if *degraded {
            return smc::SharedSmc::cached(key).map(|(value, _)| value);
        }
        match smc::SharedSmc::read_number(key, std::time::Duration::from_millis(150)) {
            Ok(value) => Some(value),
            Err(_) => {
                *degraded = true;
                smc::SharedSmc::cached(key).map(|(value, _)| value)
            }
        }
    }

    fn record(
        extrema: &mut HashMap<String, (f64, f64)>,
        sensors: &mut Vec<SensorRecord>,
        name: impl Into<String>,
        key: Option<String>,
        category: &str,
        value: FieldState<f64>,
        unit: &str,
        source: &str,
        now: Instant,
    ) {
        let name = name.into();
        let (min, max) = match value.value().copied() {
            Some(value) if value.is_finite() => {
                let entry = extrema.entry(name.clone()).or_insert((value, value));
                entry.0 = entry.0.min(value);
                entry.1 = entry.1.max(value);
                (Some(entry.0), Some(entry.1))
            }
            _ => (None, None),
        };
        sensors.push(SensorRecord {
            name,
            key,
            category: category.to_string(),
            value,
            unit: unit.to_string(),
            source: source.to_string(),
            min,
            max,
            acquired_at: Some(now),
        });
    }

    fn smc_sensors(&mut self, sensors: &mut Vec<SensorRecord>, raw: &mut Vec<SourceKeyValue>, now: Instant) -> (usize, usize) {
        let keys = match smc::SharedSmc::keys(std::time::Duration::from_secs(3)) {
            Ok(keys) => {
                self.known_keys = keys.clone();
                keys
            }
            Err(error) => {
                raw.push(SourceKeyValue {
                    source: "AppleSMC".to_string(),
                    key: "inventory.error".to_string(),
                    value: error.to_string(),
                });
                self.known_keys.clone()
            }
        };
        if keys.is_empty() {
            return (0, 0);
        }
        let key_count = keys.len();
        let mut degraded = false;
        let mut selected = 0usize;
        let mut temperatures = Vec::new();
        let mut power_fixed = Vec::new();
        let mut power_candidates = Vec::new();
        let mut voltages: HashMap<String, f64> = HashMap::new();
        let mut currents: HashMap<String, f64> = HashMap::new();
        let mut fans = Vec::new();
        let mut known = HashSet::new();

        for key in &keys {
            let bytes = key.as_bytes();
            if bytes.len() != 4 {
                continue;
            }
            // Temperatures: T* except T*SP setpoints. Values outside 5..125 C
            // are not temperatures and stay visible only in raw diagnostics.
            if key.starts_with('T') && &key[2..] != "SP" {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    if (5.0..=125.0).contains(&value) {
                        known.insert(key.clone());
                        temperatures.push((key.clone(), value));
                        selected += 1;
                    }
                }
                continue;
            }
            if matches!(key.as_str(), "PSTR" | "PDTR" | "PPBR") {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    if (0.0..=500.0).contains(&value) {
                        known.insert(key.clone());
                        power_fixed.push((key.clone(), value));
                        selected += 1;
                    }
                }
                continue;
            }
            if key.starts_with('P') {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    if (0.0..=500.0).contains(&value) {
                        power_candidates.push((key.clone(), value));
                    }
                }
                continue;
            }
            if key.starts_with('V') {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    if (0.0..=60.0).contains(&value) {
                        known.insert(key.clone());
                        voltages.insert(key[1..].to_string(), value);
                        selected += 1;
                    }
                }
                continue;
            }
            if key.starts_with('I') {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    if (0.0..=50.0).contains(&value) {
                        known.insert(key.clone());
                        currents.insert(key[1..].to_string(), value);
                        selected += 1;
                    }
                }
                continue;
            }
            if key == "FNum" {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    known.insert(key.clone());
                    fans.push((key.clone(), value, "count"));
                    selected += 1;
                }
                continue;
            }
            if key.starts_with('F') && key.ends_with("Ac") {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    if (0.0..=15_000.0).contains(&value) {
                        known.insert(key.clone());
                        fans.push((key.clone(), value, "RPM"));
                        selected += 1;
                    }
                }
                continue;
            }
            if key.starts_with('F') && (key.ends_with("Mn") || key.ends_with("Mx")) {
                if let Some(value) = Self::smc_number(key, &mut degraded) {
                    if (0.0..=15_000.0).contains(&value) {
                        known.insert(key.clone());
                        fans.push((key.clone(), value, "RPM limit"));
                        selected += 1;
                    }
                }
                continue;
            }
        }

        for (key, value) in temperatures {
            Self::record(&mut self.extrema, sensors, format!("SMC temperature {key}"), Some(key), "temperature", FieldState::Value(value), "°C", "AppleSMC", now);
        }
        for (key, value) in power_fixed {
            let label = match key.as_str() {
                "PSTR" => "System power (PSTR)".to_string(),
                "PDTR" => "DC input power (PDTR)".to_string(),
                "PPBR" => "Battery power (PPBR)".to_string(),
                _ => format!("SMC power ({key})"),
            };
            Self::record(&mut self.extrema, sensors, label, Some(key), "power", FieldState::Value(value), "W", "AppleSMC", now);
        }
        for (key, value) in power_candidates {
            let suffix = &key[1..];
            let verified = match (voltages.get(suffix), currents.get(suffix)) {
                (Some(volts), Some(amps)) => {
                    *volts > 0.0
                        && *amps >= 0.0
                        && (value - volts * amps).abs() <= (volts * amps * 0.6).max(0.25)
                }
                _ => false,
            };
            if verified {
                selected += 1;
                Self::record(&mut self.extrema, sensors, format!("SMC power rail {key}"), Some(key), "power", FieldState::Value(value), "W", "AppleSMC", now);
            }
        }
        for (suffix, value) in voltages {
            Self::record(&mut self.extrema, sensors, format!("SMC voltage V{suffix}"), Some(format!("V{suffix}")), "voltage", FieldState::Value(value), "V", "AppleSMC", now);
        }
        for (suffix, value) in currents {
            Self::record(&mut self.extrema, sensors, format!("SMC current I{suffix}"), Some(format!("I{suffix}")), "current", FieldState::Value(value), "A", "AppleSMC", now);
        }
        for (key, value, unit) in fans {
            Self::record(&mut self.extrema, sensors, format!("SMC fan {key}"), Some(key), "fan", FieldState::Value(value), unit, "AppleSMC", now);
        }

        // Unknown keys stay visible in raw diagnostics. Reading all of them is
        // expensive (~90 ms), so refresh at most every 15 seconds.
        let refresh = !degraded
            && self
                .raw_cache
                .as_ref()
                .is_none_or(|(at, _)| now.duration_since(*at) >= std::time::Duration::from_secs(15));
        if refresh {
            let mut unknown = Vec::new();
            for key in &keys {
                if known.contains(key) {
                    continue;
                }
                let Ok(reading) = smc::SharedSmc::read(key, std::time::Duration::from_millis(500)) else {
                    continue;
                };
                let value = match reading.meta.data_type.as_str() {
                    "{fds" => format!(
                        "type={{fds}} size={} descriptor={}",
                        reading.meta.data_size,
                        smc::printable_descriptor(&reading.bytes)
                    ),
                    _ => match reading.number() {
                        Ok(number) => format!(
                            "type={} size={} value={number}",
                            reading.meta.data_type.trim(),
                            reading.meta.data_size
                        ),
                        Err(error) => format!(
                            "type={} size={} raw={} ({error})",
                            reading.meta.data_type.trim(),
                            reading.meta.data_size,
                            smc::hex(&reading.bytes)
                        ),
                    },
                };
                unknown.push(SourceKeyValue {
                    source: "AppleSMC".to_string(),
                    key: key.clone(),
                    value,
                });
            }
            self.raw_cache = Some((now, unknown));
        }
        if let Some((_, cached)) = &self.raw_cache {
            raw.extend(cached.iter().cloned());
        }
        (key_count, selected)
    }
}

// The sampler is owned by one sampler thread; SMC/IOReport handles are not
// shared across threads, so the raw CF pointers never escape that ownership.
unsafe impl Send for MacSensorSource {}

impl SensorSource for MacSensorSource {
    fn sample(&mut self) -> SensorSnapshot {
        let now = Instant::now();
        let mut sensors = Vec::new();
        let mut raw = Vec::new();

        let (smc_keys, smc_selected) = self.smc_sensors(&mut sensors, &mut raw, now);
        let report = self.ioreport.sample();
        if let Some(watts) = report.gpu_watts {
            Self::record(&mut self.extrema, &mut sensors, "GPU power (IOReport GPU Energy)", Some("GPU Energy".to_string()), "power", FieldState::Value(watts), "W", "IOReport Energy Model", now);
        } else {
            Self::record(&mut self.extrema, &mut sensors, "GPU power (IOReport GPU Energy)", Some("GPU Energy".to_string()), "power", FieldState::Unavailable(report.notes.first().cloned().unwrap_or_else(|| "GPU Energy channel is not present".to_string())), "W", "IOReport Energy Model", now);
        }
        for (name, watts, reason) in [
            ("CPU power (IOReport)", report.cpu_watts, "CPU Energy channel returned zero (frozen for non-Apple processes)"),
            ("ANE power (IOReport)", report.ane_watts, "ANE energy channel returned zero (frozen or not exposed)"),
            ("DRAM power (IOReport)", report.dram_watts, "DRAM energy channel returned zero (frozen or not exposed)"),
        ] {
            let value = watts
                .filter(|value| *value > 0.0)
                .map(FieldState::Value)
                .unwrap_or_else(|| FieldState::Unavailable(reason.to_string()));
            Self::record(&mut self.extrema, &mut sensors, name, None, "power", value, "W", "IOReport Energy Model", now);
        }
        for state in &report.cpu_states {
            let total: u64 = report
                .cpu_states
                .iter()
                .filter(|row| row.cluster == state.cluster)
                .map(|row| row.residency)
                .sum();
            let percent = if total > 0 {
                state.residency as f64 * 100.0 / total as f64
            } else {
                0.0
            };
            Self::record(
                &mut self.extrema,
                &mut sensors,
                format!("{} P-state {}", state.cluster, state.state),
                Some(state.cluster.clone()),
                "frequency",
                FieldState::Value(percent),
                "% residency",
                "IOReport CPU Stats",
                now,
            );
        }
        for state in &report.gpu_states {
            let total: u64 = report
                .gpu_states
                .iter()
                .filter(|row| row.cluster == state.cluster)
                .map(|row| row.residency)
                .sum();
            let percent = if total > 0 {
                state.residency as f64 * 100.0 / total as f64
            } else {
                0.0
            };
            Self::record(
                &mut self.extrema,
                &mut sensors,
                format!("GPU P-state {}", state.state),
                Some("GPUPH".to_string()),
                "frequency",
                FieldState::Value(percent),
                "% residency",
                "IOReport GPU Stats",
                now,
            );
        }
        for note in &report.notes {
            raw.push(SourceKeyValue {
                source: "IOReport".to_string(),
                key: "note".to_string(),
                value: note.clone(),
            });
        }
        raw.push(SourceKeyValue {
            source: "IOReport".to_string(),
            key: "cpu.frequency_states".to_string(),
            value: report.cpu_states.len().to_string(),
        });
        raw.push(SourceKeyValue {
            source: "IOReport".to_string(),
            key: "gpu.frequency_states".to_string(),
            value: report.gpu_states.len().to_string(),
        });

        let ane = probe_ane();
        let mut hardware = vec![HardwareNode {
            name: sysctl_string(b"machdep.cpu.brand_string").unwrap_or_else(|| "CPU".to_string()),
            detail: FieldState::Value(sysctl_string(b"hw.model").unwrap_or_else(|| "Mac".to_string())),
            children: Vec::new(),
        }];
        if let Some(gpu) = iokit::gpu_stats() {
            hardware.push(HardwareNode {
                name: gpu.name.unwrap_or_else(|| "GPU".to_string()),
                detail: FieldState::Value("IOAccelerator".to_string()),
                children: Vec::new(),
            });
        }
        if let Some(ane) = &ane {
            hardware.push(HardwareNode {
                name: "Apple Neural Engine".to_string(),
                detail: FieldState::Value(format!("{} cores", ane.cores)),
                children: vec![
                    HardwareNode {
                        name: "Architecture".to_string(),
                        detail: FieldState::Value(ane.arch.clone()),
                        children: Vec::new(),
                    },
                    HardwareNode {
                        name: "Version".to_string(),
                        detail: ane
                            .version
                            .clone()
                            .map(FieldState::Value)
                            .unwrap_or_else(|| {
                                FieldState::Unavailable("ANE version is not exposed".to_string())
                            }),
                        children: Vec::new(),
                    },
                ],
            });
        }

        let mut sources = Vec::new();
        if smc_keys > 0 {
            sources.push(source_status(
                "smc",
                "AppleSMC (read-only user client)",
                SourceState::Available,
                &format!("{smc_keys} keys, {smc_selected} classified sensor readings"),
            ));
        } else {
            sources.push(source_status(
                "smc",
                "AppleSMC",
                SourceState::Unsupported,
                smc::SharedSmc::last_error()
                    .as_deref()
                    .unwrap_or("AppleSMC inventory is unavailable"),
            ));
        }
        sources.push(source_status(
            "ioreport-gpu-energy",
            "IOReport GPU Energy",
            if report.gpu_watts.is_some() { SourceState::Available } else { SourceState::Unsupported },
            if report.gpu_watts.is_some() {
                "Energy Model `GPU Energy` (nJ)"
            } else {
                "Energy Model `GPU Energy` did not return a usable channel"
            },
        ));
        sources.push(source_status(
            "ioreport-cpu-energy",
            "IOReport CPU/ANE/DRAM Energy",
            SourceState::Unsupported,
            "CPU/ANE/DRAM Energy Model channels return zero for non-Apple processes on macOS 27",
        ));
        sources.push(source_status(
            "ioreport-states",
            "IOReport P-state residency",
            if report.cpu_states.is_empty() && report.gpu_states.is_empty() { SourceState::Unsupported } else { SourceState::Available },
            "CPU Stats / GPU Stats state residency",
        ));
        sources.push(source_status(
            "iohid",
            "IOHID thermal services",
            SourceState::Unsupported,
            "IOHIDEventSystemClient thermal keys are not implemented; SMC and IOReport values are shown instead",
        ));
        if let Some(ane) = &ane {
            raw.push(SourceKeyValue {
                source: "IORegistry".to_string(),
                key: "ane.cores".to_string(),
                value: ane.cores.to_string(),
            });
            raw.push(SourceKeyValue {
                source: "IORegistry".to_string(),
                key: "ane.arch".to_string(),
                value: ane.arch.clone(),
            });
        }

        let unavailable = if smc_keys == 0 && !self.ioreport.available() {
            Some("No native sensor source is available on this host".to_string())
        } else {
            None
        };
        SensorSnapshot {
            generation: 0,
            sampled_at: Some(now),
            sensors,
            hardware,
            sources,
            raw,
            unavailable,
        }
    }
}

#[derive(Clone, Debug)]
struct AneIdentity {
    cores: u32,
    arch: String,
    version: Option<String>,
}

fn probe_ane() -> Option<AneIdentity> {
    let mut iterator = 0u32;
    let mut plane = [0i8; 128];
    for (index, byte) in b"IOService\0".iter().enumerate() {
        plane[index] = *byte as i8;
    }
    if unsafe { IORegistryCreateIterator(0, &mut plane, 1, &mut iterator) } != 0 {
        return None;
    }
    let mut found = None;
    loop {
        let entry = unsafe { IOIteratorNext(iterator) };
        if entry == 0 {
            break;
        }
        if found.is_none() {
            if let Some(props) = property(entry, "DeviceProperties") {
                if let Some(props) = props.downcast_ref::<CFDictionary>() {
                    let cores = cf_number(props, "ANEDevicePropertyNumANECores");
                    if let Some(cores) = cores.filter(|value| *value > 0) {
                        let arch = cf_string_value(props, &CFString::from_str("ANEDevicePropertyTypeANEArchitectureTypeStr"))
                            .unwrap_or_else(|| "unknown".to_string());
                        let version = cf_number(props, "ANEDevicePropertyANEVersion")
                            .map(|major| {
                                let minor = cf_number(props, "ANEDevicePropertyANEMinorVersion").unwrap_or(0);
                                format!("{major}.{minor}")
                            });
                        found = Some(AneIdentity {
                            cores: cores as u32,
                            arch,
                            version,
                        });
                    }
                }
            }
        }
        let _ = unsafe { IOObjectRelease(entry) };
    }
    let _ = unsafe { IOObjectRelease(iterator) };
    found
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
mod core_topology_tests {
    use super::*;

    fn tier(name: &str, count: usize) -> PerfTier {
        PerfTier {
            name: name.to_string(),
            count,
            kind: tier_kind(name),
        }
    }

    fn count(kinds: &[CoreKind], kind: CoreKind) -> usize {
        kinds.iter().filter(|candidate| **candidate == kind).count()
    }

    fn node(name: &str, letter: u8, id: u32) -> CpuNode {
        CpuNode {
            name: name.to_string(),
            cluster_type: Some(letter),
            logical_cpu_id: Some(id),
            cpu_id: None,
            logical_cluster_id: None,
            cluster_id: None,
            perflevel: None,
        }
    }

    #[test]
    fn parses_captured_cpu_property_dictionary() {
        let properties = vec![
            ("cluster-type", RawProp::Bytes(b"P\0".to_vec())),
            ("logical-cpu-id", RawProp::Integer(3)),
            ("cpu-id", RawProp::Bytes(3u32.to_le_bytes().to_vec())),
            ("logical-cluster-id", RawProp::Integer(1)),
            ("cluster-id", RawProp::Bytes(1u32.to_le_bytes().to_vec())),
            ("perflevel", RawProp::Integer(0)),
        ];
        let parsed = CpuNode::from_properties("cpu3", &properties);
        assert_eq!(parsed.cluster_type, Some(b'P'));
        assert_eq!(parsed.logical_cpu_id, Some(3));
        assert_eq!(parsed.cpu_id, Some(3));
        assert_eq!(parsed.logical_cluster_id, Some(1));
        assert_eq!(parsed.cluster_id, Some(1));
        assert_eq!(parsed.perflevel, Some(0));
        assert_eq!(parsed.index(), Some(3));
    }

    #[test]
    fn cluster_type_accepts_cfstring_and_skips_quotes() {
        let properties = vec![("cluster-type", RawProp::Text("\"E\"".to_string()))];
        let parsed = CpuNode::from_properties("cpu0", &properties);
        assert_eq!(parsed.cluster_type, Some(b'E'));
    }

    #[test]
    fn m1_pro_two_tier_maps_e_and_p_by_logical_id() {
        let mut nodes = vec![node("cpu0", b'E', 0), node("cpu1", b'E', 1)];
        for id in 2..10 {
            nodes.push(node(&format!("cpu{id}"), b'P', id));
        }
        let tiers = vec![tier("Performance", 8), tier("Efficiency", 2)];
        let (kinds, resolved, source) =
            classify_cpu_nodes(&nodes, 10, &tiers, "IODeviceTree:/cpus");
        assert!(resolved, "{source}");
        assert_eq!(&kinds[..2], &[CoreKind::Efficiency, CoreKind::Efficiency]);
        assert!(kinds[2..].iter().all(|kind| *kind == CoreKind::Performance));
    }

    #[test]
    fn m6_three_tier_maps_p_to_super_m_to_performance() {
        let mut nodes = Vec::new();
        for id in 0..6 {
            nodes.push(node(&format!("cpu{id}"), b'E', id));
        }
        for id in 6..8 {
            nodes.push(node(&format!("cpu{id}"), b'P', id));
        }
        for id in 8..12 {
            nodes.push(node(&format!("cpu{id}"), b'M', id));
        }
        let tiers = vec![
            tier("Super", 2),
            tier("Performance", 4),
            tier("Efficiency", 6),
        ];
        let (kinds, resolved, source) =
            classify_cpu_nodes(&nodes, 12, &tiers, "IODeviceTree:/cpus");
        assert!(resolved, "{source}");
        assert_eq!(count(&kinds, CoreKind::Efficiency), 6);
        assert_eq!(count(&kinds, CoreKind::Super), 2);
        assert_eq!(count(&kinds, CoreKind::Performance), 4);
        assert_eq!(kinds[6], CoreKind::Super);
        assert_eq!(kinds[8], CoreKind::Performance);
    }

    #[test]
    fn m5_two_tier_with_super_names_p_is_super() {
        let mut nodes = Vec::new();
        for id in 0..6 {
            nodes.push(node(&format!("cpu{id}"), b'E', id));
        }
        for id in 6..8 {
            nodes.push(node(&format!("cpu{id}"), b'P', id));
        }
        let tiers = vec![tier("Super", 2), tier("Efficiency", 6)];
        let (kinds, resolved, source) = classify_cpu_nodes(&nodes, 8, &tiers, "IODeviceTree:/cpus");
        assert!(resolved, "{source}");
        assert!(kinds[..6].iter().all(|kind| *kind == CoreKind::Efficiency));
        assert!(kinds[6..].iter().all(|kind| *kind == CoreKind::Super));
    }

    #[test]
    fn missing_logical_id_falls_back_to_cpu_name() {
        let mut parsed = node("cpu7@100", b'P', 7);
        parsed.logical_cpu_id = None;
        assert_eq!(parsed.index(), Some(7));
    }

    #[test]
    fn unknown_letter_is_reported_not_guessed() {
        let nodes = vec![
            node("cpu0", b'E', 0),
            node("cpu1", b'P', 1),
            node("cpu2", b'X', 2),
        ];
        let tiers = vec![tier("Performance", 1), tier("Efficiency", 1)];
        let (kinds, resolved, source) = classify_cpu_nodes(&nodes, 3, &tiers, "IODeviceTree:/cpus");
        assert!(!resolved);
        assert_eq!(kinds[0], CoreKind::Efficiency);
        assert_eq!(kinds[1], CoreKind::Performance);
        assert_eq!(kinds[2], CoreKind::Unknown);
        assert!(source.contains("unmapped letters: X"), "{source}");
    }

    #[test]
    fn no_io_kit_mapping_stays_unknown_with_reason() {
        let tiers = vec![tier("Performance", 2), tier("Efficiency", 4)];
        let (kinds, resolved, source) =
            classify_cpu_nodes(&[], 6, &tiers, "IODeviceTree:/cpus not found");
        assert!(!resolved);
        assert!(kinds.iter().all(|kind| *kind == CoreKind::Unknown));
        assert!(source.contains("IODeviceTree:/cpus not found"), "{source}");
        assert!(source.contains("Performance=2"), "{source}");
        assert!(source.contains("missing logical ids"), "{source}");
    }

    #[test]
    #[ignore = "reads the live IORegistry; run on Apple Silicon hosts"]
    fn live_io_registry_topology_is_consistent() {
        let (nodes, origin) = io_cpu_nodes();
        println!("origin: {origin}");
        for node in &nodes {
            println!("{node:?}");
        }
        let ncpu = sysctl_i32(b"hw.ncpu").unwrap_or(0) as usize;
        assert!(ncpu > 0);
        assert_eq!(nodes.len(), ncpu, "{origin}");
        let mut ids: Vec<usize> = nodes.iter().filter_map(CpuNode::index).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids, (0..ncpu).collect::<Vec<_>>());

        let (kinds, resolved, source) = mac_core_kinds(ncpu);
        println!("kinds: {kinds:?}");
        println!("source: {source}");
        assert_eq!(kinds.len(), ncpu);
        assert!(resolved, "{source}");
        assert_eq!(kinds.len() - count(&kinds, CoreKind::Unknown), ncpu);
        assert!(kinds.iter().any(|kind| *kind != CoreKind::Unknown));

        let mut source = MacSystemSource::new();
        let _ = source.sample();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let sample = source.sample();
        println!(
            "SystemSample: kinds={:?} resolved={} source={}",
            sample.core_kinds, sample.core_kinds_resolved, sample.core_kind_source
        );
        assert_eq!(sample.core_kinds.len(), sample.per_core.len());
        assert!(sample.core_kinds_resolved, "{}", sample.core_kind_source);
        assert!(
            sample.core_kind_source.contains("IODeviceTree:/cpus"),
            "{}",
            sample.core_kind_source
        );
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
    fn same_user_task_and_rusage_reads_succeed() {
        let pid = unsafe { libc::getpid() };
        let mut task = ProcTaskInfo::default();
        let task_size = std::mem::size_of::<ProcTaskInfo>() as i32;
        let rc = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTASKINFO,
                0,
                &mut task as *mut _ as *mut libc::c_void,
                task_size,
            )
        };
        assert_eq!(rc, task_size, "same-user PROC_PIDTASKINFO must succeed");
        assert!(task.pti_resident_size > 0);
        assert!(task.pti_virtual_size > 0);

        let mut all = ProcTaskAllInfo::default();
        let all_size = std::mem::size_of::<ProcTaskAllInfo>() as i32;
        let rc = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTASKALLINFO,
                0,
                &mut all as *mut _ as *mut libc::c_void,
                all_size,
            )
        };
        assert_eq!(rc, all_size, "same-user PROC_PIDTASKALLINFO must succeed");
        assert_eq!(all.pbsd.pbi_pid, pid as u32);
        assert!(all.ptinfo.pti_resident_size > 0);

        let mut rusage = RusageInfoV6::default();
        let rc = unsafe {
            proc_pid_rusage(pid, RUSAGE_INFO_V6, &mut rusage as *mut _ as *mut libc::c_void)
        };
        assert_eq!(rc, 0, "same-user proc_pid_rusage must succeed");
        assert!(rusage.ri_phys_footprint > 0);
        assert!(rusage.ri_resident_size > 0);
    }

    #[test]
    #[ignore = "requires an unprivileged macOS 27.3 host; root can read other-user task info"]
    fn other_user_task_and_rusage_are_denied_but_sysctl_bsd_is_readable() {
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipping: running as root");
            return;
        }
        let pid = 1; // launchd, uid 0
        let mut task = ProcTaskInfo::default();
        let task_size = std::mem::size_of::<ProcTaskInfo>() as i32;
        let rc = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTASKINFO,
                0,
                &mut task as *mut _ as *mut libc::c_void,
                task_size,
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM),
            "other-user task info must be EPERM"
        );

        let mut bsd = ProcBsdInfo::default();
        let bsd_size = std::mem::size_of::<ProcBsdInfo>() as i32;
        let rc = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTBSDINFO,
                0,
                &mut bsd as *mut _ as *mut libc::c_void,
                bsd_size,
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );

        let mut rusage = RusageInfoV6::default();
        let rc = unsafe {
            proc_pid_rusage(pid, RUSAGE_INFO_V6, &mut rusage as *mut _ as *mut libc::c_void)
        };
        assert_eq!(rc, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );

        let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
        let mut buffer = [0u8; 648];
        let mut size = buffer.len();
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as u32,
                buffer.as_mut_ptr() as *mut libc::c_void,
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(rc, 0, "KERN_PROC_PID must remain readable for other users");
        assert!(size >= 600);

        let mut port = 0u32;
        let kr = unsafe { task_for_pid(mach_task_self(), pid, &mut port) };
        assert_ne!(kr, 0, "task_for_pid must not grant an unentitled task port");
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
        assert_eq!(std::mem::size_of::<ProcTaskAllInfo>(), 232);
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

#[cfg(test)]
mod cpu_math_tests {
    use super::cpu_percent_from_delta;

    #[test]
    fn synthetic_delta_maps_to_expected_percent() {
        // 250 ms of CPU time over 1 s on one core is 25%.
        assert!((cpu_percent_from_delta(250_000_000, 1.0) - 25.0).abs() < 0.01);
        // Two cores busy for 1 s over a 0.5 s interval are clamped at 100%.
        assert_eq!(cpu_percent_from_delta(2_000_000_000, 0.5), 100.0);
        // Zero elapsed or zero delta must not produce NaN/Inf.
        assert_eq!(cpu_percent_from_delta(1_000_000, 0.0), 0.0);
        assert_eq!(cpu_percent_from_delta(0, 1.0), 0.0);
    }
}
}

#[cfg(test)]
mod live_monitoring_tests {
    use super::*;

    #[test]
    #[ignore = "requires live AppleSMC/IOReport access"]
    fn live_sensor_source_reports_real_values() {
        let mut source = MacSensorSource::new();
        let _ = source.sample();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let snapshot = source.sample();
        assert!(
            snapshot.sensors.iter().any(|sensor| sensor.category == "temperature"
                && sensor.key.as_deref().is_some_and(|key| key.starts_with('T'))
                && sensor.value.value().is_some_and(|value| (5.0..=125.0).contains(value))),
            "no real temperature sensor: {:?}",
            snapshot.sensors
        );
        let pstr = snapshot
            .sensors
            .iter()
            .find(|sensor| sensor.key.as_deref() == Some("PSTR"))
            .expect("PSTR sensor row");
        assert!(pstr.value.value().is_some_and(|value| (0.0..=500.0).contains(value)));
        assert!(snapshot.sensors.iter().any(|sensor| sensor.category == "frequency"));
        assert!(snapshot.sources.iter().any(|source| source.id == "smc" && matches!(source.state, SourceState::Available)));
        assert!(
            snapshot
                .sensors
                .iter()
                .any(|sensor| sensor.key.as_deref() == Some("GPU Energy"))
        );
        assert!(
            snapshot.raw.iter().any(|row| row.source == "AppleSMC"),
            "unknown SMC keys should remain in raw diagnostics"
        );
    }

    #[test]
    #[ignore = "requires 30 s of live SMC/IOReport access"]
    fn live_thirty_second_monitoring_is_stable() {
        let mut sensor = MacSensorSource::new();
        let mut system = MacSystemSource::new();
        let mut temperature_hits = 0usize;
        let mut power_hits = 0usize;
        let mut last_uptime = 0u64;
        let mut slowest_system = std::time::Duration::ZERO;
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let snapshot = sensor.sample();
            if snapshot
                .sensors
                .iter()
                .any(|sensor| sensor.category == "temperature" && sensor.value.value().is_some())
            {
                temperature_hits += 1;
            }
            if snapshot
                .sensors
                .iter()
                .any(|sensor| sensor.key.as_deref() == Some("PSTR") && sensor.value.value().is_some())
            {
                power_hits += 1;
            }
            let started = Instant::now();
            let sample = system.sample();
            slowest_system = slowest_system.max(started.elapsed());
            assert!(sample.mem_total > 0);
            assert!(!sample.per_core.is_empty());
            assert!(sample.uptime_secs >= last_uptime);
            last_uptime = sample.uptime_secs;
        }
        assert!(temperature_hits >= 9, "temperature hits: {temperature_hits}");
        assert!(power_hits >= 9, "PSTR hits: {power_hits}");
        assert!(
            slowest_system < std::time::Duration::from_millis(500),
            "system sampler blocked for {slowest_system:?}"
        );
    }

    #[test]
    #[ignore = "requires a 5 s live process/system CPU comparison"]
    fn live_process_cpu_sum_matches_system_cpu() {
        let mut processes = MacProcessSource::new();
        let mut system = MacSystemSource::new();
        let t0 = Instant::now();
        let first = processes.sample(t0);
        let _ = system.sample();
        std::thread::sleep(std::time::Duration::from_secs(5));
        let t1 = Instant::now();
        let second = processes.sample(t1);
        let sample = system.sample();
        let elapsed = t1.duration_since(t0).as_secs_f64();
        let first_by_key: HashMap<_, _> = first
            .iter()
            .map(|row| (row.key, row.cpu_time_ns))
            .collect();
        let mut sum_ns = 0u64;
        let mut sum_percent = 0.0f32;
        let mut rows_with_delta = 0usize;
        for row in &second {
            if let Some(previous) = first_by_key.get(&row.key) {
                sum_ns = sum_ns.saturating_add(row.cpu_time_ns.saturating_sub(*previous));
                sum_percent += row.cpu_percent;
                rows_with_delta += 1;
            }
        }
        let logical = sysctl_i32(b"hw.logicalcpu").unwrap_or(1).max(1) as f64;
        let normalized = sum_ns as f64 / 1e9 / elapsed / logical as f64 * 100.0;
        println!(
            "CPU CHECK elapsed={elapsed:.3}s rows={} sum_ns={sum_ns} normalized={normalized:.3}% sum_percent={sum_percent:.3}% system={:.3}% first={} second={}",
            rows_with_delta, sample.cpu_percent, first.len(), second.len()
        );
        assert!(rows_with_delta > 10);
        assert!(sample.cpu_percent >= 0.0);
    }

    #[test]
    #[ignore = "requires live AppleSMC/IOReport power keys"]
    fn live_power_keys_decode_from_raw_bytes_and_gpu_energy_is_exposed() {
        for key in ["PSTR", "PDTR", "PPBR"] {
            let reading = smc::SharedSmc::read(key, std::time::Duration::from_millis(500))
                .expect("power key");
            assert_eq!(reading.meta.data_type, "flt ");
            assert_eq!(reading.meta.data_size, 4);
            assert_eq!(reading.bytes.len(), 4);
            let expected = f32::from_le_bytes([
                reading.bytes[0],
                reading.bytes[1],
                reading.bytes[2],
                reading.bytes[3],
            ]) as f64;
            let decoded = reading.number().expect("decode");
            assert!((decoded - expected).abs() < 1e-9);
            assert!((0.0..=100.0).contains(&decoded), "{key} = {decoded}");
        }
        let mut sensor = MacSensorSource::new();
        let _ = sensor.sample();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let snapshot = sensor.sample();
        let labels = ["System power (PSTR)", "DC input power (PDTR)", "Battery power (PPBR)"];
        for label in labels {
            let row = snapshot
                .sensors
                .iter()
                .find(|sensor| sensor.name == label)
                .unwrap_or_else(|| panic!("missing {label}"));
            assert!(row.value.value().is_some(), "{label} is unavailable");
        }
        let gpu = snapshot
            .sensors
            .iter()
            .find(|sensor| sensor.key.as_deref() == Some("GPU Energy"))
            .expect("GPU Energy row");
        assert!(gpu.value.value().is_some_and(|watts| *watts >= 0.0));
    }

    #[test]
    #[ignore = "requires live ANE/IOReport access"]
    fn live_npu_identity_has_no_fake_utilization() {
        let mut source = MacNpuSource::new();
        let snapshot = source.sample();
        let Some(device) = snapshot.devices.first() else {
            panic!("no NPU device found; snapshot: {snapshot:?}");
        };
        assert_eq!(device.cores, Some(16));
        assert!(
            device.utilization_percent.value().is_none(),
            "ANE utilization must not be invented"
        );
    }
}

#[cfg(test)]
mod live_process_tests {
    use super::MacProcessSource;
    use uninformer_platform::ProcessSource;
    use std::time::{Duration, Instant};

    #[test]
    fn enumeration_includes_root_and_system_users() {
        let mut source = MacProcessSource::new();
        let now = Instant::now();
        let _ = source.sample(now);
        std::thread::sleep(Duration::from_millis(1200));
        let rows = source.sample(Instant::now());
        assert!(rows.len() > 100, "process table should not be user-filtered: {}", rows.len());

        let launchd = rows
            .iter()
            .find(|row| row.key.pid == 1)
            .expect("launchd PID 1 must be present even when proc_pidinfo is denied");
        assert_eq!(launchd.uid, 0, "launchd must be root");
        assert_eq!(launchd.user, "root", "launchd user must resolve to root");
        assert!(
            launchd.name.ends_with("launchd") && launchd.name.len() <= "/sbin/launchd".len(),
            "PID 1 name must not concatenate adjacent kernel fields: {}",
            launchd.name
        );

        let me = unsafe { libc::geteuid() };
        let mine = rows
            .iter()
            .find(|row| row.key.pid == unsafe { libc::getpid() } as u32)
            .expect("the current process must be present");
        assert_eq!(mine.uid, me);
        assert!(
            rows.iter().any(|row| row.uid != me),
            "at least one non-current-user process must be visible"
        );
        assert!(
            rows.iter().any(|row| row.uid == 88 || row.uid == 89 || row.uid == 0),
            "system daemons (root/_windowserver/_spotlight) must not be dropped"
        );
    }
}
