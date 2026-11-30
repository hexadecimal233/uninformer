use std::mem::size_of;

use libproc::libproc::bsd_info::BSDInfo;
use libproc::libproc::pid_rusage::{pidrusage, RUsageInfoV4};
use libproc::libproc::proc_pid::pidinfo;
use libproc::libproc::task_info::TaskInfo as LibprocTaskInfo;
use uninformer_ipc::{MemoryChunk, TaskInfo, TaskThreadInfo};

type KernReturn = i32;
type MachPort = u32;

const TASK_BASIC_INFO_64: u32 = 5;
const TASK_VM_INFO: u32 = 22;
const THREAD_BASIC_INFO: u32 = 3;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct TimeValue {
    seconds: i32,
    microseconds: i32,
}

#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct TaskBasicInfo64 {
    suspend_count: i32,
    virtual_size: u64,
    resident_size: u64,
    user_time: TimeValue,
    system_time: TimeValue,
    policy: i32,
}

#[cfg(not(target_arch = "aarch64"))]
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct TaskBasicInfo64 {
    virtual_size: u64,
    resident_size: u64,
    user_time: TimeValue,
    system_time: TimeValue,
    policy: i32,
    suspend_count: i32,
}

/// Prefix of `task_vm_info_data_t` through `phys_footprint`.
///
/// XNU accepts a short `TASK_VM_INFO` buffer and returns the prefix it filled;
/// 19 fields (38 `integer_t`s, 152 bytes on both arm64 and x86_64) are enough
/// for the resident/footprint fields used here.
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct TaskVmInfoPrefix {
    virtual_size: u64,
    region_count: i32,
    page_size: i32,
    resident_size: u64,
    resident_size_peak: u64,
    device: u64,
    device_peak: u64,
    internal: u64,
    internal_peak: u64,
    external: u64,
    external_peak: u64,
    reusable: u64,
    reusable_peak: u64,
    purgeable_volatile_pmap: u64,
    purgeable_volatile_resident: u64,
    purgeable_volatile_virtual: u64,
    compressed: u64,
    compressed_peak: u64,
    compressed_lifetime: u64,
    phys_footprint: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct ThreadBasicInfo {
    user_time: TimeValue,
    system_time: TimeValue,
    cpu_usage: i32,
    policy: i32,
    run_state: i32,
    flags: i32,
    suspend_count: i32,
    sleep_time: i32,
}

unsafe extern "C" {
    fn task_for_pid(target_tport: MachPort, pid: i32, t: *mut MachPort) -> KernReturn;
    #[link_name = "task_info"]
    fn mach_task_info(
        target_task: MachPort,
        flavor: u32,
        task_info_out: *mut i32,
        task_info_count: *mut u32,
    ) -> KernReturn;
    #[link_name = "task_threads"]
    fn mach_task_threads(
        target_task: MachPort,
        act_list: *mut *mut MachPort,
        act_list_cnt: *mut u32,
    ) -> KernReturn;
    fn thread_info(
        target_act: MachPort,
        flavor: u32,
        thread_info_out: *mut i32,
        thread_info_count: *mut u32,
    ) -> KernReturn;
    fn mach_vm_read_overwrite(
        target_task: MachPort,
        address: u64,
        size: u64,
        data: u64,
        out_size: *mut u64,
    ) -> KernReturn;
    fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
    fn mach_task_self() -> MachPort;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    fn vm_deallocate(target_task: MachPort, address: u64, size: u64) -> KernReturn;
}

/// `proc_pid_rusage` and `PROC_PIDTASKINFO` report Mach absolute ticks. Convert
/// them with the host timebase; on Apple Silicon this is 125/3 ns per tick.
fn mach_ticks_to_ns(ticks: u64) -> u64 {
    static TIMEBASE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo::default();
        if unsafe { mach_timebase_info(&mut info) } == 0 && info.numer != 0 && info.denom != 0 {
            (info.numer, info.denom)
        } else {
            (1, 1)
        }
    });
    ticks.saturating_mul(numer as u64) / denom as u64
}

pub struct TaskHandle {
    port: MachPort,
}

impl Drop for TaskHandle {
    fn drop(&mut self) {
        unsafe {
            mach_port_deallocate(mach_task_self(), self.port);
        }
    }
}

pub fn validate_pid(pid: u32, expected_start: u64) -> Result<(), String> {
    let info = pidinfo::<BSDInfo>(pid as i32, 0)
        .map_err(|err| format!("proc_pidinfo({pid}) failed: {err}"))?;
    let actual = info.pbi_start_tvsec as u64;
    if actual != expected_start {
        return Err(format!(
            "pid {pid} start time mismatch: expected {expected_start}, actual {actual}"
        ));
    }
    Ok(())
}

pub fn probe() -> Result<(), String> {
    let mut port: MachPort = 0;
    let kr = unsafe { task_for_pid(mach_task_self(), std::process::id() as i32, &mut port) };
    if kr != 0 || port == 0 {
        return Err(format!("task_for_pid(self) failed kr=0x{kr:x}"));
    }
    unsafe { mach_port_deallocate(mach_task_self(), port) };
    Ok(())
}

/// Acquire a task port for a validated PID.
///
/// `taskgated` requires root for another user's task. Hardened processes and
/// Apple platform binaries (`WindowServer`, `launchd`) additionally require
/// `com.apple.system-task-ports.read`, the private entitlement held by
/// `/usr/bin/top`, `/usr/bin/sample`, and the root `/usr/libexec/sysmond`
/// daemon; `com.apple.security.cs.debugger` only covers debuggable processes
/// owned by the same team and does not unlock Apple platform binaries. SIP
/// can deny even an entitled task port. `task_info` falls back to
/// `proc_pid_rusage`/`PROC_PIDTASKINFO` when this fails.
pub fn task_port(pid: u32, start_time: u64) -> Result<TaskHandle, String> {
    validate_pid(pid, start_time)?;
    let mut port: MachPort = 0;
    let kr = unsafe { task_for_pid(mach_task_self(), pid as i32, &mut port) };
    if kr != 0 || port == 0 {
        return Err(format!(
            "task_for_pid({pid}) failed kr=0x{kr:x} (root plus taskgated task-port entitlement required)"
        ));
    }
    Ok(TaskHandle { port })
}

fn task_vm_footprint(port: MachPort) -> Option<u64> {
    let mut info = TaskVmInfoPrefix::default();
    let mut count = (size_of::<TaskVmInfoPrefix>() / size_of::<i32>()) as u32;
    let kr = unsafe {
        mach_task_info(
            port,
            TASK_VM_INFO,
            &mut info as *mut _ as *mut i32,
            &mut count,
        )
    };
    (kr == 0 && info.phys_footprint > 0).then_some(info.phys_footprint)
}

fn task_info_from_port(
    handle: &TaskHandle,
    pid: u32,
    start_time: u64,
    rusage: &Option<RUsageInfoV4>,
) -> Result<TaskInfo, String> {
    let mut basic = TaskBasicInfo64::default();
    let mut count = (size_of::<TaskBasicInfo64>() / size_of::<i32>()) as u32;
    let kr = unsafe {
        mach_task_info(
            handle.port,
            TASK_BASIC_INFO_64,
            &mut basic as *mut _ as *mut i32,
            &mut count,
        )
    };
    if kr != 0 {
        return Err(format!("task_info({pid}) failed kr=0x{kr:x}"));
    }

    let mut threads_ptr: *mut MachPort = std::ptr::null_mut();
    let mut thread_count: u32 = 0;
    let kr = unsafe { mach_task_threads(handle.port, &mut threads_ptr, &mut thread_count) };
    if kr == 0 && !threads_ptr.is_null() {
        unsafe {
            vm_deallocate(
                mach_task_self(),
                threads_ptr as u64,
                thread_count as u64 * size_of::<MachPort>() as u64,
            );
        }
    }

    let footprint = task_vm_footprint(handle.port)
        .or_else(|| rusage.as_ref().map(|r| r.ri_phys_footprint).filter(|v| *v > 0))
        .unwrap_or(0);
    let resident_size = if basic.resident_size > 0 {
        basic.resident_size
    } else {
        rusage.as_ref().map(|r| r.ri_resident_size).unwrap_or(0)
    };
    Ok(TaskInfo {
        pid,
        start_time,
        virtual_size: basic.virtual_size,
        resident_size,
        footprint,
        user_time_ns: time_ns(basic.user_time),
        system_time_ns: time_ns(basic.system_time),
        suspend_count: basic.suspend_count,
        thread_count,
    })
}

/// Root fallback for tasks whose Mach port is denied by `taskgated`/SIP.
///
/// `proc_pid_rusage` and `PROC_PIDTASKINFO` are allowed for a root helper even
/// when `task_for_pid` fails. An unprivileged caller only gets this for
/// same-uid processes (EPERM otherwise).
fn task_info_direct(
    pid: u32,
    start_time: u64,
    rusage: &Option<RUsageInfoV4>,
) -> Option<TaskInfo> {
    let task = pidinfo::<LibprocTaskInfo>(pid as i32, 0).ok();
    if task.is_none() && rusage.is_none() {
        return None;
    }
    let user_ticks = rusage
        .as_ref()
        .map(|r| r.ri_user_time)
        .or_else(|| task.as_ref().map(|t| t.pti_total_user))
        .unwrap_or(0);
    let system_ticks = rusage
        .as_ref()
        .map(|r| r.ri_system_time)
        .or_else(|| task.as_ref().map(|t| t.pti_total_system))
        .unwrap_or(0);
    let resident_size = rusage
        .as_ref()
        .map(|r| r.ri_resident_size)
        .filter(|v| *v > 0)
        .or_else(|| task.as_ref().map(|t| t.pti_resident_size))
        .unwrap_or(0);
    Some(TaskInfo {
        pid,
        start_time,
        virtual_size: task.as_ref().map(|t| t.pti_virtual_size).unwrap_or(0),
        resident_size,
        footprint: rusage.as_ref().map(|r| r.ri_phys_footprint).unwrap_or(0),
        user_time_ns: mach_ticks_to_ns(user_ticks),
        system_time_ns: mach_ticks_to_ns(system_ticks),
        suspend_count: 0,
        thread_count: task.map(|t| t.pti_threadnum.max(0) as u32).unwrap_or(0),
    })
}

pub fn task_info(pid: u32, start_time: u64) -> Result<TaskInfo, String> {
    validate_pid(pid, start_time)?;
    let rusage = pidrusage::<RUsageInfoV4>(pid as i32).ok();
    match task_port(pid, start_time) {
        Ok(handle) => match task_info_from_port(&handle, pid, start_time, &rusage) {
            Ok(info) => Ok(info),
            Err(port_error) => task_info_direct(pid, start_time, &rusage).ok_or(port_error),
        },
        Err(port_error) => task_info_direct(pid, start_time, &rusage).ok_or(port_error),
    }
}

pub fn task_threads(pid: u32, start_time: u64) -> Result<Vec<TaskThreadInfo>, String> {
    let handle = task_port(pid, start_time)?;
    let mut threads_ptr: *mut MachPort = std::ptr::null_mut();
    let mut count: u32 = 0;
    let kr = unsafe { mach_task_threads(handle.port, &mut threads_ptr, &mut count) };
    if kr != 0 || threads_ptr.is_null() {
        return Err(format!("task_threads({pid}) failed kr=0x{kr:x}"));
    }

    let threads = unsafe { std::slice::from_raw_parts(threads_ptr, count as usize) };
    let mut result = Vec::with_capacity(threads.len());
    for &thread in threads {
        let mut info = ThreadBasicInfo::default();
        let mut info_count = (size_of::<ThreadBasicInfo>() / size_of::<i32>()) as u32;
        let kr = unsafe {
            thread_info(
                thread,
                THREAD_BASIC_INFO,
                &mut info as *mut _ as *mut i32,
                &mut info_count,
            )
        };
        if kr == 0 {
            result.push(TaskThreadInfo {
                id: thread,
                user_time_ns: time_ns(info.user_time),
                system_time_ns: time_ns(info.system_time),
                run_state: info.run_state,
                sleep_time: info.sleep_time,
            });
        }
        unsafe {
            mach_port_deallocate(mach_task_self(), thread);
        }
    }
    unsafe {
        vm_deallocate(
            mach_task_self(),
            threads_ptr as u64,
            count as u64 * size_of::<MachPort>() as u64,
        );
    }
    Ok(result)
}

pub fn read_memory(
    pid: u32,
    start_time: u64,
    address: u64,
    length: u32,
) -> Result<MemoryChunk, String> {
    let handle = task_port(pid, start_time)?;
    let mut data = vec![0u8; length as usize];
    let mut out_size: u64 = 0;
    let kr = unsafe {
        mach_vm_read_overwrite(
            handle.port,
            address,
            length as u64,
            data.as_mut_ptr() as u64,
            &mut out_size,
        )
    };
    if kr != 0 {
        return Err(format!(
            "mach_vm_read_overwrite({pid}, 0x{address:x}, {length}) failed kr=0x{kr:x}"
        ));
    }
    data.truncate(out_size as usize);
    Ok(MemoryChunk { address, data })
}

fn time_ns(value: TimeValue) -> u64 {
    (value.seconds as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add((value.microseconds as u64).saturating_mul(1_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_pid_start_mismatch() {
        let pid = std::process::id();
        let info = pidinfo::<BSDInfo>(pid as i32, 0).expect("self BSDInfo");
        let actual = info.pbi_start_tvsec as u64;
        assert!(validate_pid(pid, actual).is_ok());
        let err = validate_pid(pid, actual.wrapping_add(1)).unwrap_err();
        assert!(err.contains("start time mismatch"));
    }

    #[test]
    fn rejects_memory_read_after_pid_reuse() {
        let pid = std::process::id();
        let err = read_memory(pid, 1, 0x1000, 4).unwrap_err();
        assert!(err.contains("start time mismatch") || err.contains("proc_pidinfo"));
    }

    #[test]
    fn vm_info_prefix_has_the_sdk_size() {
        assert_eq!(size_of::<TaskVmInfoPrefix>(), 152);
        assert_eq!(size_of::<TaskVmInfoPrefix>() / size_of::<i32>(), 38);
    }

    #[test]
    fn direct_fallback_reports_resident_footprint_and_cpu() {
        let pid = std::process::id();
        let bsd = pidinfo::<BSDInfo>(pid as i32, 0).expect("self BSD info");
        let rusage = pidrusage::<RUsageInfoV4>(pid as i32).ok();
        let info = task_info_direct(pid, bsd.pbi_start_tvsec as u64, &rusage)
            .expect("same-user direct fallback");
        assert!(info.resident_size > 0);
        assert!(info.footprint > 0);
        assert!(info.user_time_ns + info.system_time_ns > 0);
    }

    #[test]
    fn own_task_reports_resident_and_footprint() {
        let pid = std::process::id();
        let bsd = pidinfo::<BSDInfo>(pid as i32, 0).expect("self BSD info");
        let info = task_info(pid, bsd.pbi_start_tvsec as u64).expect("self task info");
        assert!(info.resident_size > 0, "resident={}", info.resident_size);
        assert!(info.footprint > 0, "footprint={}", info.footprint);
        assert!(info.virtual_size > 0, "virtual={}", info.virtual_size);
        assert!(
            info.user_time_ns + info.system_time_ns > 0,
            "cpu user={} system={}",
            info.user_time_ns,
            info.system_time_ns
        );
    }
}
