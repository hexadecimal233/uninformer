use std::ffi::CString;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use uninformer_ipc::{NvmeLogPage, PacketRecord, SmartInfo, TaskInfo, TaskThreadInfo};

use super::linux_commands::{
    BpfInsn, NVME_IOCTL_ADMIN_CMD, SG_DXFER_FROM_DEV, SG_IO, SgIoHdr, ata_smart_cdb, ata_to_smart,
    compile_filter, nvme_smart_cmd, nvme_to_smart, parse_nvme_smart_log, pid_start_matches,
    proc_stat_start,
};

// ── task / process memory ──────────────────────────────────────────────────

pub fn probe_pidfd() -> Result<(), String> {
    open_pidfd(std::process::id()).map(|_fd| ())
}

fn open_pidfd(pid: u32) -> Result<OwnedFd, String> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as i32, 0) as i32 };
    if fd < 0 {
        return Err(format!(
            "pidfd_open({pid}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub fn probe_yama() -> Result<(), String> {
    let text = std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .map_err(|err| format!("Yama ptrace_scope unreadable: {err}"))?;
    let scope = text.trim();
    if scope == "0" || scope == "1" {
        Ok(())
    } else {
        Err(format!(
            "Yama ptrace_scope={scope}; process_vm_readv may be denied for non-descendants"
        ))
    }
}

pub fn task_info(pid: u32, start_time: u64) -> Result<TaskInfo, String> {
    let _pidfd = open_pidfd(pid)?;
    validate(pid, start_time)?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|err| format!("stat unavailable: {err}"))?;
    let (_, current) = proc_stat_start(&stat).ok_or_else(|| "cannot parse stat".to_string())?;
    if !pid_start_matches(start_time, current) {
        return Err(format!("pid {pid} start time mismatch"));
    }
    let fields: Vec<&str> = stat[stat.rfind(')').ok_or("stat comm")? + 1..]
        .split_whitespace()
        .collect();
    let utime = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    let threads = fields.get(17).and_then(|v| v.parse().ok()).unwrap_or(0);
    let vsize = fields.get(20).and_then(|v| v.parse().ok()).unwrap_or(0);
    let rss_pages: u64 = fields.get(21).and_then(|v| v.parse().ok()).unwrap_or(0);
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    Ok(TaskInfo {
        pid,
        start_time,
        virtual_size: vsize,
        resident_size: rss_pages.saturating_mul(page),
        footprint: rss_pages.saturating_mul(page),
        user_time_ns: ticks_to_ns(utime),
        system_time_ns: ticks_to_ns(stime),
        suspend_count: 0,
        thread_count: threads,
    })
}

pub fn task_threads(pid: u32, start_time: u64) -> Result<Vec<TaskThreadInfo>, String> {
    let _pidfd = open_pidfd(pid)?;
    validate(pid, start_time)?;
    let mut out = Vec::new();
    let entries = std::fs::read_dir(format!("/proc/{pid}/task"))
        .map_err(|err| format!("task directory unavailable: {err}"))?;
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((tid, _)) = proc_stat_start(&text) else {
            continue;
        };
        let Some(close) = text.rfind(')') else {
            continue;
        };
        let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
        let utime = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
        let stime = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
        let state = fields.first().and_then(|s| s.chars().next()).unwrap_or('?');
        out.push(TaskThreadInfo {
            id: tid,
            user_time_ns: ticks_to_ns(utime),
            system_time_ns: ticks_to_ns(stime),
            run_state: run_state(state),
            sleep_time: 0,
        });
    }
    Ok(out)
}

pub fn read_memory(
    pid: u32,
    start_time: u64,
    address: u64,
    length: u32,
) -> Result<Vec<u8>, String> {
    let _pidfd = open_pidfd(pid)?;
    validate(pid, start_time)?;
    let mut local = vec![0u8; length as usize];
    let mut local_iov = libc::iovec {
        iov_base: local.as_mut_ptr() as *mut libc::c_void,
        iov_len: local.len(),
    };
    let mut remote_iov = libc::iovec {
        iov_base: address as usize as *mut libc::c_void,
        iov_len: length as usize,
    };
    let read =
        unsafe { libc::process_vm_readv(pid as i32, &mut local_iov, 1, &mut remote_iov, 1, 0) };
    if read < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EPERM) {
            return Err(format!(
                "process_vm_readv denied by ptrace/Yama: {err}; run the helper as root or as the process parent"
            ));
        }
        return Err(format!("process_vm_readv failed: {err}"));
    }
    local.truncate(read as usize);
    Ok(local)
}

fn validate(pid: u32, start_time: u64) -> Result<(), String> {
    if pid == 0 {
        return Err("pid 0 is the kernel".to_string());
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|err| format!("pid {pid} stat unavailable: {err}"))?;
    let (_, current) = proc_stat_start(&stat).ok_or_else(|| "cannot parse stat".to_string())?;
    if !pid_start_matches(start_time, current) {
        return Err(format!(
            "pid {pid} was reused (start {start_time} != {current})"
        ));
    }
    Ok(())
}

fn run_state(state: char) -> i32 {
    match state {
        'R' => 1,
        'S' => 2,
        'D' => 3,
        'Z' => 4,
        'T' => 5,
        't' => 6,
        _ => 0,
    }
}

fn ticks_to_ns(ticks: u64) -> u64 {
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    ticks.saturating_mul(1_000_000_000 / hz)
}

// ── SMART / NVMe / ATA ─────────────────────────────────────────────────────

pub fn smart_devices() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut nvme = Vec::new();
    let mut ata = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            let file_type = meta.file_type();
            if !file_type.is_char_device() && !file_type.is_block_device() {
                continue;
            }
            if name.starts_with("nvme") && name.chars().filter(|c| c.is_ascii_digit()).count() <= 1
            {
                nvme.push(path);
            } else if name.starts_with("sd")
                && name.len() == 3
                && name.as_bytes()[2].is_ascii_alphabetic()
            {
                ata.push(path);
            }
        }
    }
    nvme.sort();
    ata.sort();
    (nvme, ata)
}

pub fn smart_read(device: &str) -> Result<SmartInfo, String> {
    let path = Path::new(device);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.starts_with("nvme") {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open(path)
            .map_err(|err| smart_open_error(device, err))?;
        let mut buffer = vec![0u8; 512];
        let command = nvme_smart_cmd(buffer.as_mut_ptr(), buffer.len() as u32);
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), NVME_IOCTL_ADMIN_CMD, &command) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(smart_open_error(device, err));
        }
        return Ok(nvme_to_smart(device, &buffer));
    }
    if name.starts_with("sd") {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open(path)
            .map_err(|err| smart_open_error(device, err))?;
        let mut buffer = vec![0u8; 512];
        let mut cdb = ata_smart_cdb();
        let mut sense = vec![0u8; 64];
        let mut header = SgIoHdr {
            dxfer_direction: SG_DXFER_FROM_DEV,
            cmd_len: cdb.len() as u8,
            mx_sb_len: sense.len() as u8,
            dxfer_len: buffer.len() as u32,
            dxferp: buffer.as_mut_ptr() as *mut libc::c_void,
            cmdp: cdb.as_mut_ptr(),
            sbp: sense.as_mut_ptr() as *mut libc::c_void,
            timeout: 5000,
            ..Default::default()
        };
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), SG_IO, &mut header) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(smart_open_error(device, err));
        }
        if header.status != 0 || header.host_status != 0 || header.driver_status != 0 {
            return Err(format!(
                "SG_IO rejected SMART on {device} (status={} host={} driver={})",
                header.status, header.host_status, header.driver_status
            ));
        }
        return Ok(ata_to_smart(device, &buffer));
    }
    Err(format!("{device} is not an NVMe or SCSI/SATA block device"))
}

pub fn nvme_log_pages(device: &str) -> Result<Vec<NvmeLogPage>, String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .open(device)
        .map_err(|err| smart_open_error(device, err))?;
    let mut buffer = vec![0u8; 512];
    let command = nvme_smart_cmd(buffer.as_mut_ptr(), buffer.len() as u32);
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), NVME_IOCTL_ADMIN_CMD, &command) };
    if rc != 0 {
        return Err(smart_open_error(device, std::io::Error::last_os_error()));
    }
    let _parsed = parse_nvme_smart_log(&buffer);
    Ok(vec![NvmeLogPage {
        id: 2,
        name: "SMART / Health Information".to_string(),
        data: buffer,
    }])
}

fn smart_open_error(device: &str, err: std::io::Error) -> String {
    match err.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => {
            format!("SMART access denied for {device}: {err}; root/CAP_SYS_RAWIO required")
        }
        Some(libc::ENOTTY) | Some(libc::EINVAL) => {
            format!("SMART unsupported by device {device}: {err}")
        }
        _ => format!("SMART read failed for {device}: {err}"),
    }
}

// ── AF_PACKET capture / perf probe ─────────────────────────────────────────

pub fn probe_capture() -> Result<(), String> {
    unsafe {
        let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "AF_PACKET socket failed: {err}; root/CAP_NET_RAW required"
            ));
        }
        libc::close(fd);
    }
    Ok(())
}

pub fn capture(interface: &str, count: u32, timeout_ms: u32) -> Result<Vec<PacketRecord>, String> {
    let fd = unsafe {
        libc::socket(
            libc::AF_PACKET,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            (libc::ETH_P_ALL as u16).to_be() as i32,
        )
    };
    if fd < 0 {
        return Err(format!(
            "AF_PACKET socket failed: {}; root/CAP_NET_RAW required",
            std::io::Error::last_os_error()
        ));
    }
    let result = capture_inner(fd, interface, count, timeout_ms);
    unsafe { libc::close(fd) };
    result
}

fn capture_inner(
    fd: i32,
    interface: &str,
    count: u32,
    timeout_ms: u32,
) -> Result<Vec<PacketRecord>, String> {
    if !interface.is_empty() {
        let c_if = CString::new(interface).map_err(|_| "invalid interface".to_string())?;
        let mut ifindex = unsafe { libc::if_nametoindex(c_if.as_ptr()) };
        if ifindex == 0 {
            return Err(format!("interface {interface} not found"));
        }
        let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        addr.sll_family = libc::AF_PACKET as u16;
        addr.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        addr.sll_ifindex = ifindex as i32;
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            )
        };
        if rc != 0 {
            return Err(format!(
                "bind AF_PACKET {interface}: {}",
                std::io::Error::last_os_error()
            ));
        }
        let _ = &mut ifindex;
    }

    let mut program = compile_filter("tcp or udp")?;
    let fprog = SockFprog {
        len: program.len() as u16,
        filter: program.as_mut_ptr(),
    };
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ATTACH_FILTER,
            &fprog as *const _ as *const libc::c_void,
            std::mem::size_of::<SockFprog>() as u32,
        )
    };
    if rc != 0 {
        return Err(format!(
            "SO_ATTACH_FILTER failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let mut records = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    let mut buffer = vec![0u8; 65536];
    while records.len() < count as usize && Instant::now() < deadline {
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(200) as i32;
        let ready = unsafe { libc::poll(&mut pollfd, 1, timeout) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll(AF_PACKET): {err}"));
        }
        if ready == 0 {
            continue;
        }
        let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        let mut addr_len = std::mem::size_of::<libc::sockaddr_ll>() as libc::socklen_t;
        let read = unsafe {
            libc::recvfrom(
                fd,
                buffer.as_mut_ptr() as *mut libc::c_void,
                buffer.len(),
                0,
                &mut addr as *mut _ as *mut libc::sockaddr,
                &mut addr_len,
            )
        };
        if read < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                continue;
            }
            return Err(format!("recvfrom(AF_PACKET): {err}"));
        }
        let len = read as usize;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        records.push(PacketRecord {
            timestamp_us: (now.as_secs() * 1_000_000 + now.subsec_micros() as u64),
            caplen: len as u32,
            datalen: len as u32,
            data: buffer[..len.min(512)].to_vec(),
        });
    }
    if records.is_empty() {
        return Err(format!(
            "AF_PACKET captured no packets on {interface} within {timeout_ms} ms"
        ));
    }
    Ok(records)
}

#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *mut BpfInsn,
}

pub fn probe_perf() -> Result<(), String> {
    #[repr(C)]
    struct PerfEventAttr {
        type_: u32,
        size: u32,
        config: u64,
        rest: [u8; 112],
    }
    let mut attr = PerfEventAttr {
        type_: 1, // PERF_TYPE_SOFTWARE
        size: std::mem::size_of::<PerfEventAttr>() as u32,
        config: 0, // PERF_COUNT_SW_CPU_CLOCK
        rest: [0; 112],
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_perf_event_open,
            &mut attr as *mut _ as *mut libc::c_void,
            0,
            -1,
            -1,
            0,
        ) as i32
    };
    if fd < 0 {
        return Err(format!(
            "perf_event_open denied: {}; check /proc/sys/kernel/perf_event_paranoid",
            std::io::Error::last_os_error()
        ));
    }
    unsafe { libc::close(fd) };
    Ok(())
}

// ── capability data ────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct SystemInfo {
    pub root: bool,
    pub cap_eff: Option<u64>,
    pub yama_scope: Option<u32>,
    pub bpf_disabled: Option<u32>,
    pub perf_paranoid: Option<i32>,
}

pub fn system_info() -> SystemInfo {
    let root = unsafe { libc::geteuid() } == 0;
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let cap_eff = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:").map(str::trim))
        .and_then(|value| u64::from_str_radix(value, 16).ok());
    let yama_scope = std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|v| v.trim().parse().ok());
    let bpf_disabled = std::fs::read_to_string("/proc/sys/kernel/unprivileged_bpf_disabled")
        .ok()
        .and_then(|v| v.trim().parse().ok());
    let perf_paranoid = std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
        .ok()
        .and_then(|v| v.trim().parse().ok());
    SystemInfo {
        root,
        cap_eff,
        yama_scope,
        bpf_disabled,
        perf_paranoid,
    }
}
