use std::mem::size_of;

use libproc::libproc::bsd_info::BSDInfo;
use libproc::libproc::proc_pid::pidinfo;
use uninformer_ipc::{MemoryChunk, TaskInfo, TaskThreadInfo};

type KernReturn = i32;
type MachPort = u32;

const TASK_BASIC_INFO_64: u32 = 5;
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
    fn vm_deallocate(target_task: MachPort, address: u64, size: u64) -> KernReturn;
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

pub fn task_port(pid: u32, start_time: u64) -> Result<TaskHandle, String> {
    validate_pid(pid, start_time)?;
    let mut port: MachPort = 0;
    let kr = unsafe { task_for_pid(mach_task_self(), pid as i32, &mut port) };
    if kr != 0 || port == 0 {
        return Err(format!(
            "task_for_pid({pid}) failed kr=0x{kr:x} (root or debugger entitlement required)"
        ));
    }
    Ok(TaskHandle { port })
}

pub fn task_info(pid: u32, start_time: u64) -> Result<TaskInfo, String> {
    let handle = task_port(pid, start_time)?;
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

    Ok(TaskInfo {
        pid,
        start_time,
        virtual_size: basic.virtual_size,
        resident_size: basic.resident_size,
        user_time_ns: time_ns(basic.user_time),
        system_time_ns: time_ns(basic.system_time),
        suspend_count: basic.suspend_count,
        thread_count,
    })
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
}
