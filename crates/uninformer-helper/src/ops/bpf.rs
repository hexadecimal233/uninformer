use std::ffi::CString;
use std::mem::size_of;
use std::os::unix::io::AsRawFd;

use uninformer_ipc::PacketRecord;

use super::OpError;

const BIOCSETIF: libc::c_ulong = 0x8020_426c;
const BIOCPROMISC: libc::c_ulong = 0x2000_4269;
const BIOCSBLEN: libc::c_ulong = 0xc004_4266;
const BIOCSETF: libc::c_ulong = 0x8010_4267;
const BIOCIMMEDIATE: libc::c_ulong = 0x8004_4270;

const BPF_LD: u16 = 0x00;
const BPF_H: u16 = 0x08;
const BPF_ABS: u16 = 0x20;
const BPF_JMP: u16 = 0x05;
const BPF_JEQ: u16 = 0x10;
const BPF_K: u16 = 0x00;
const BPF_RET: u16 = 0x06;

#[repr(C)]
struct BpfInsn {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

#[repr(C)]
struct BpfProgram {
    len: u32,
    insns: *mut BpfInsn,
}

#[repr(C)]
struct BpfHeader {
    tv_sec: i32,
    tv_usec: i32,
    caplen: u32,
    datalen: u32,
    hdrlen: u16,
}

pub fn probe() -> Result<(), String> {
    match open_bpf() {
        Ok(_) => Ok(()),
        Err(errno) if errno == libc::EACCES || errno == libc::EPERM => {
            Err("BPF open denied (root required)".to_string())
        }
        Err(errno) => Err(format!("no usable /dev/bpf device: errno {errno}")),
    }
}

pub fn capture(interface: &str, count: u32, timeout_ms: u32) -> Result<Vec<PacketRecord>, OpError> {
    let file = open_bpf().map_err(|errno| {
        if errno == libc::EACCES || errno == libc::EPERM {
            OpError::denied("BPF capture requires root (open /dev/bpf* returned EACCES)")
        } else {
            OpError::unsupported(format!("no usable /dev/bpf device: errno {errno}"))
        }
    })?;
    let fd = file.as_raw_fd();

    let mut buf_len: libc::c_uint = 1 << 20;
    ioctl(fd, BIOCSBLEN, &mut buf_len)
        .map_err(|errno| OpError::internal(format!("BIOCSBLEN: {errno}")))?;

    let mut ifreq: libc::ifreq = unsafe { std::mem::zeroed() };
    let name = interface.as_bytes();
    if name.len() >= libc::IFNAMSIZ {
        return Err(OpError::new(
            uninformer_ipc::ErrorCode::InvalidArgument,
            "interface name too long",
        ));
    }
    for (slot, byte) in ifreq.ifr_name.iter_mut().zip(name.iter()) {
        *slot = *byte as libc::c_char;
    }
    ioctl(fd, BIOCSETIF, &mut ifreq).map_err(|errno| {
        if errno == libc::ENXIO {
            OpError::new(
                uninformer_ipc::ErrorCode::InvalidArgument,
                format!("interface {interface} not found"),
            )
        } else {
            OpError::internal(format!("BIOCSETIF({interface}): errno {errno}"))
        }
    })?;

    let mut one: libc::c_int = 1;
    let _ = ioctl(fd, BIOCPROMISC, &mut one);
    let _ = ioctl(fd, BIOCIMMEDIATE, &mut one);

    // Capture IPv4 Ethernet frames: load ethertype, accept 0x0800, else drop.
    let mut insns = [
        BpfInsn {
            code: BPF_LD | BPF_H | BPF_ABS,
            jt: 0,
            jf: 0,
            k: 12,
        },
        BpfInsn {
            code: BPF_JMP | BPF_JEQ | BPF_K,
            jt: 0,
            jf: 1,
            k: 0x0800,
        },
        BpfInsn {
            code: BPF_RET | BPF_K,
            jt: 0,
            jf: 0,
            k: 0xffff_ffff,
        },
        BpfInsn {
            code: BPF_RET | BPF_K,
            jt: 0,
            jf: 0,
            k: 0,
        },
    ];
    let mut program = BpfProgram {
        len: insns.len() as u32,
        insns: insns.as_mut_ptr(),
    };
    ioctl(fd, BIOCSETF, &mut program)
        .map_err(|errno| OpError::internal(format!("BIOCSETF: {errno}")))?;

    let mut records = Vec::new();
    let mut buffer = vec![0u8; buf_len as usize];
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
    while records.len() < count as usize && std::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = remaining.as_millis().min(200) as i32;
        let ready = unsafe { libc::poll(&mut pollfd, 1, timeout) };
        if ready < 0 {
            let errno = std::io::Error::last_os_error();
            if errno.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(OpError::internal(format!("poll(BPF): {errno}")));
        }
        if ready == 0 {
            continue;
        }
        let read =
            unsafe { libc::read(fd, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len()) };
        if read < 0 {
            let errno = std::io::Error::last_os_error();
            if errno.kind() == std::io::ErrorKind::WouldBlock {
                continue;
            }
            return Err(OpError::internal(format!("read(BPF): {errno}")));
        }
        let read = read as usize;
        let mut offset = 0usize;
        while offset + size_of::<BpfHeader>() <= read {
            let header = unsafe { &*(buffer.as_ptr().add(offset) as *const BpfHeader) };
            let header_len = header.hdrlen as usize;
            if header_len < size_of::<BpfHeader>() || offset + header_len > read {
                break;
            }
            let caplen = header.caplen as usize;
            let available = read.saturating_sub(offset + header_len).min(caplen);
            let data = buffer[offset + header_len..offset + header_len + available].to_vec();
            records.push(PacketRecord {
                timestamp_us: (header.tv_sec as i64 * 1_000_000 + header.tv_usec as i64).max(0)
                    as u64,
                caplen: header.caplen,
                datalen: header.datalen,
                data,
            });
            if records.len() >= count as usize {
                break;
            }
            let aligned = (header_len + header.caplen as usize + 3) & !3;
            offset += aligned;
        }
    }

    if records.is_empty() {
        return Err(OpError::internal(format!(
            "BPF captured no packets on {interface} within {timeout_ms} ms"
        )));
    }
    Ok(records)
}

fn open_bpf() -> Result<std::fs::File, i32> {
    for index in 0..16 {
        let path = format!("/dev/bpf{index}");
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => return Ok(file),
            Err(err) => {
                let errno = err.raw_os_error().unwrap_or(libc::ENOENT);
                if errno != libc::EBUSY && errno != libc::ENOENT {
                    return Err(errno);
                }
            }
        }
    }
    Err(libc::ENOENT)
}

fn ioctl<T>(fd: i32, request: libc::c_ulong, value: &mut T) -> Result<(), i32> {
    let rc = unsafe { libc::ioctl(fd, request, value as *mut T as *mut libc::c_void) };
    if rc == -1 {
        Err(std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO))
    } else {
        Ok(())
    }
}

#[allow(dead_code)]
fn interface_name(interface: &str) -> Result<CString, OpError> {
    CString::new(interface)
        .map_err(|_| OpError::new(uninformer_ipc::ErrorCode::InvalidArgument, "interface"))
}
