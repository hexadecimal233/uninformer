//! Pure parsers for procfs/sysfs/netlink data.
//!
//! Kept independent of `libc` so they can be unit-tested on any host.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatFields {
    pub pid: u32,
    pub name: String,
    pub state: char,
    pub ppid: u32,
    pub pgrp: u32,
    pub session: u32,
    pub tty_nr: i32,
    pub minflt: u64,
    pub majflt: u64,
    pub utime: u64,
    pub stime: u64,
    pub threads: u32,
    pub starttime: u64,
    pub vsize: u64,
    pub rss_pages: u64,
    pub priority: i32,
    pub nice: i32,
}

pub fn parse_stat(text: &str) -> Option<StatFields> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid = text[..open].trim().parse::<u32>().ok()?;
    let name = text[open + 1..close].to_string();
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }
    let state = fields[0].chars().next()?;
    let ppid = fields[1].parse().ok()?;
    let pgrp = fields[2].parse().ok()?;
    let session = fields[3].parse().ok()?;
    let tty_nr = fields[4].parse().unwrap_or(0);
    let minflt = fields[7].parse().unwrap_or(0);
    let majflt = fields[9].parse().unwrap_or(0);
    let utime = fields[11].parse().ok()?;
    let stime = fields[12].parse().ok()?;
    let priority = fields[15].parse().ok()?;
    let nice = fields[16].parse().ok()?;
    let threads = fields[17].parse().ok()?;
    let starttime = fields[19].parse().ok()?;
    let vsize = fields[20].parse().ok()?;
    let rss_pages = fields[21].parse().ok()?;
    Some(StatFields {
        pid,
        name,
        state,
        ppid,
        pgrp,
        session,
        tty_nr,
        minflt,
        majflt,
        utime,
        stime,
        threads,
        starttime,
        vsize,
        rss_pages,
        priority,
        nice,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusFields {
    pub uid: u32,
    pub gid: u32,
    pub vm_rss: u64,
    pub vm_size: u64,
    pub vm_swap: u64,
    pub vm_hwm: u64,
    pub vm_peak: u64,
    pub voluntary_ctxt: u64,
    pub nonvoluntary_ctxt: u64,
    pub threads: u32,
    pub cap_eff: Option<u64>,
    pub seccomp: Option<u32>,
    pub no_new_privs: Option<u32>,
    pub selinux_label: Option<String>,
}

pub fn parse_status(text: &str) -> StatusFields {
    let value = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key).map(str::trim))
    };
    let first = |key: &str| -> Option<u64> {
        value(key)?.split_whitespace().next()?.parse().ok()
    };
    let uid = value("Uid:")
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let gid = value("Gid:")
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    StatusFields {
        uid,
        gid,
        vm_rss: first("VmRSS:").unwrap_or(0).saturating_mul(1024),
        vm_size: first("VmSize:").unwrap_or(0).saturating_mul(1024),
        vm_swap: first("VmSwap:").unwrap_or(0).saturating_mul(1024),
        vm_hwm: first("VmHWM:").unwrap_or(0).saturating_mul(1024),
        vm_peak: first("VmPeak:").unwrap_or(0).saturating_mul(1024),
        voluntary_ctxt: first("voluntary_ctxt_switches:").unwrap_or(0),
        nonvoluntary_ctxt: first("nonvoluntary_ctxt_switches:").unwrap_or(0),
        threads: value("Threads:")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
        cap_eff: value("CapEff:").and_then(|v| u64::from_str_radix(v, 16).ok()),
        seccomp: value("Seccomp:").and_then(|v| v.parse().ok()),
        no_new_privs: value("NoNewPrivs:").and_then(|v| v.parse().ok()),
        selinux_label: value("SELinux:").map(str::to_string),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub total: u64,
    pub available: u64,
    pub free: u64,
    pub buffers: u64,
    pub cached: u64,
    pub swap_total: u64,
    pub swap_free: u64,
    pub dirty: u64,
    pub writeback: u64,
    pub shmem: u64,
}

pub fn parse_meminfo(text: &str) -> MemInfo {
    let mut info = MemInfo::default();
    let mut values: BTreeMap<&str, u64> = BTreeMap::new();
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        if let Some(value) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()) {
            values.insert(key, value.saturating_mul(1024));
        }
    }
    info.total = values.get("MemTotal").copied().unwrap_or(0);
    info.available = values.get("MemAvailable").copied().unwrap_or(0);
    info.free = values.get("MemFree").copied().unwrap_or(0);
    info.buffers = values.get("Buffers").copied().unwrap_or(0);
    info.cached = values.get("Cached").copied().unwrap_or(0);
    info.swap_total = values.get("SwapTotal").copied().unwrap_or(0);
    info.swap_free = values.get("SwapFree").copied().unwrap_or(0);
    info.dirty = values.get("Dirty").copied().unwrap_or(0);
    info.writeback = values.get("Writeback").copied().unwrap_or(0);
    info.shmem = values.get("Shmem").copied().unwrap_or(0);
    info
}

pub fn parse_loadavg(text: &str) -> (f64, f64, f64) {
    let mut values = text.split_whitespace();
    (
        values.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
        values.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
        values.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
    )
}

pub fn parse_uptime(text: &str) -> f64 {
    text.split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

pub fn parse_diskstats(text: &str) -> Vec<DiskStat> {
    let mut out = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 14 {
            continue;
        }
        let name = fields[2].to_string();
        if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("dm-") {
            continue;
        }
        out.push(DiskStat {
            name,
            reads: fields[3].parse().unwrap_or(0),
            sectors_read: fields[5].parse().unwrap_or(0),
            writes: fields[7].parse().unwrap_or(0),
            sectors_written: fields[9].parse().unwrap_or(0),
            io_ticks_ms: fields[12].parse().unwrap_or(0),
        });
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskStat {
    pub name: String,
    pub reads: u64,
    pub sectors_read: u64,
    pub writes: u64,
    pub sectors_written: u64,
    pub io_ticks_ms: u64,
}

pub fn parse_net_dev(text: &str) -> Vec<NetDevStat> {
    let mut out = Vec::new();
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 16 {
            continue;
        }
        out.push(NetDevStat {
            name: name.trim().to_string(),
            rx_bytes: fields[0].parse().unwrap_or(0),
            rx_packets: fields[1].parse().unwrap_or(0),
            rx_errors: fields[2].parse().unwrap_or(0),
            rx_dropped: fields[3].parse().unwrap_or(0),
            tx_bytes: fields[8].parse().unwrap_or(0),
            tx_packets: fields[9].parse().unwrap_or(0),
            tx_errors: fields[10].parse().unwrap_or(0),
            tx_dropped: fields[11].parse().unwrap_or(0),
        });
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetDevStat {
    pub name: String,
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub rx_errors: u64,
    pub rx_dropped: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
    pub tx_errors: u64,
    pub tx_dropped: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapEntry {
    pub start: u64,
    pub end: u64,
    pub perms: String,
    pub offset: u64,
    pub device: String,
    pub inode: u64,
    pub path: Option<String>,
}

pub fn parse_maps(text: &str) -> Vec<MapEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some((start, end)) = range.split_once('-') else { continue };
        let Ok(start) = u64::from_str_radix(start, 16) else { continue };
        let Ok(end) = u64::from_str_radix(end, 16) else { continue };
        let perms = parts.next().unwrap_or("").to_string();
        let offset = parts
            .next()
            .and_then(|v| u64::from_str_radix(v, 16).ok())
            .unwrap_or(0);
        let device = parts.next().unwrap_or("").to_string();
        let inode = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let path = parts.collect::<Vec<_>>().join(" ");
        out.push(MapEntry {
            start,
            end,
            perms,
            offset,
            device,
            inode,
            path: (!path.is_empty()).then_some(path),
        });
    }
    out
}

pub fn parse_cmdline(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

pub fn parse_environ(bytes: &[u8]) -> Vec<(String, String)> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let text = String::from_utf8_lossy(entry);
            match text.split_once('=') {
                Some((key, value)) => (key.to_string(), value.to_string()),
                None => (text.into_owned(), String::new()),
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElfInfo {
    pub class: u8,
    pub machine: u16,
    pub interpreter: Option<String>,
}

pub fn parse_elf(data: &[u8]) -> Option<ElfInfo> {
    if data.len() < 64 || &data[..4] != b"\x7fELF" {
        return None;
    }
    let class = data[4];
    let little = data[5] == 1;
    let u16_at = |offset: usize| -> Option<u16> {
        let bytes = [*data.get(offset)?, *data.get(offset + 1)?];
        Some(if little { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) })
    };
    let u32_at = |offset: usize| -> Option<u32> {
        let bytes = [
            *data.get(offset)?,
            *data.get(offset + 1)?,
            *data.get(offset + 2)?,
            *data.get(offset + 3)?,
        ];
        Some(if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) })
    };
    let u64_at = |offset: usize| -> Option<u64> {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(data.get(offset..offset + 8)?);
        Some(if little { u64::from_le_bytes(bytes) } else { u64::from_be_bytes(bytes) })
    };
    let machine = u16_at(18)?;
    let (phoff, phentsize, phnum) = if class == 2 {
        (u64_at(32)? as usize, u16_at(54)? as usize, u16_at(56)? as usize)
    } else {
        (u32_at(28)? as usize, u16_at(42)? as usize, u16_at(44)? as usize)
    };
    let mut interpreter = None;
    for index in 0..phnum {
        let offset = phoff.checked_add(index.checked_mul(phentsize)?)?;
        if offset + phentsize > data.len() {
            break;
        }
        if u32_at(offset)? != 3 {
            continue;
        }
        let (p_offset, p_filesz) = if class == 2 {
            (u64_at(offset + 8)? as usize, u64_at(offset + 32)? as usize)
        } else {
            (u32_at(offset + 4)? as usize, u32_at(offset + 16)? as usize)
        };
        let end = p_offset.checked_add(p_filesz)?;
        if end <= data.len() {
            let bytes = &data[p_offset..end];
            let text = bytes.split(|b| *b == 0).next().unwrap_or(bytes);
            interpreter = Some(String::from_utf8_lossy(text).into_owned());
        }
        break;
    }
    Some(ElfInfo {
        class,
        machine,
        interpreter,
    })
}

/// A PID is the same process only when its start-time tick matches.
pub fn same_process(expected_start: u64, current_start: u64) -> bool {
    expected_start != 0 && expected_start == current_start
}

pub fn machine_label(machine: u16) -> &'static str {
    match machine {
        3 => "i386",
        8 => "mips",
        20 => "ppc",
        21 => "ppc64",
        40 => "arm",
        62 => "x86_64",
        183 => "aarch64",
        243 => "riscv64",
        258 => "loongarch64",
        _ => "unknown",
    }
}

pub fn machine_from_uname(machine: &str) -> u16 {
    match machine {
        "x86_64" => 62,
        "aarch64" | "arm64" => 183,
        "i386" | "i486" | "i586" | "i686" => 3,
        "armv7l" | "armv6l" | "arm" => 40,
        "riscv64" => 243,
        "ppc64le" | "ppc64" => 21,
        _ => 0,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchClassification {
    pub label: String,
    pub translated: bool,
    pub compat32: bool,
    pub x32: bool,
    pub detail: Option<String>,
}

pub fn classify_arch(
    host_machine: u16,
    guest: &ElfInfo,
    exe_basename: Option<&str>,
    binfmt_interpreter: Option<&str>,
    personality: u64,
    auxv_platform: Option<&str>,
) -> ArchClassification {
    let interpreter = binfmt_interpreter
        .map(str::to_string)
        .or_else(|| guest.interpreter.clone())
        .unwrap_or_default();
    let lower = interpreter.to_ascii_lowercase();
    let loader = ["qemu", "box64", "box86", "fex", "rosetta"]
        .iter()
        .any(|needle| lower.contains(needle));
    let exe_loader = exe_basename
        .map(|name| {
            let lower = name.to_ascii_lowercase();
            ["qemu", "box64", "box86", "fex", "rosetta"]
                .iter()
                .any(|needle| lower.contains(needle))
        })
        .unwrap_or(false);
    let emulated_arch = host_machine != 0 && guest.machine != host_machine;
    let platform_differs = auxv_platform
        .map(|platform| machine_from_uname(platform) != 0 && machine_from_uname(platform) != host_machine)
        .unwrap_or(false);
    let translated = loader || exe_loader || emulated_arch || platform_differs;
    let compat32 = guest.class == 1;
    let x32 = guest.class == 1 && guest.machine == 62;
    let detail = if !interpreter.is_empty() && translated {
        Some(interpreter)
    } else if x32 {
        Some("x32 ABI".to_string())
    } else if compat32 {
        Some("32-bit ABI".to_string())
    } else if personality & 0x0008 != 0 {
        Some("PER_LINUX32".to_string())
    } else {
        None
    };
    ArchClassification {
        label: machine_label(guest.machine).to_string(),
        translated,
        compat32,
        x32,
        detail,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagFlow {
    pub family: u8,
    pub protocol: u8,
    pub state: u8,
    pub local: String,
    pub remote: String,
    pub inode: u64,
    pub uid: u32,
    pub unix_path: Option<String>,
    pub fd: Option<i32>,
}

pub fn parse_inet_diag(bytes: &[u8]) -> Vec<DiagFlow> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 16 <= bytes.len() {
        let len = u32::from_ne_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]]) as usize;
        if len < 16 || offset + len > bytes.len() {
            break;
        }
        let msg_type = u16::from_ne_bytes([bytes[offset + 4], bytes[offset + 5]]);
        if msg_type == 3 {
            break;
        }
        if msg_type == 2 || msg_type == 20 || msg_type == 21 {
            let payload = &bytes[offset + 16..offset + len];
            if payload.len() >= 72 {
                let family = payload[0];
                let state = payload[1];
                let sport = u16::from_be_bytes([payload[4], payload[5]]);
                let dport = u16::from_be_bytes([payload[6], payload[7]]);
                let uid = u32::from_ne_bytes([payload[64], payload[65], payload[66], payload[67]]);
                let inode = u32::from_ne_bytes([payload[68], payload[69], payload[70], payload[71]]) as u64;
                let (local, remote) = if family == 2 {
                    let l = Ipv4Addr::new(payload[8], payload[9], payload[10], payload[11]);
                    let r = Ipv4Addr::new(payload[24], payload[25], payload[26], payload[27]);
                    (format!("{l}:{sport}"), format!("{r}:{dport}"))
                } else {
                    let mut l = [0u8; 16];
                    let mut r = [0u8; 16];
                    l.copy_from_slice(&payload[8..24]);
                    r.copy_from_slice(&payload[24..40]);
                    (format!("[{}]:{sport}", Ipv6Addr::from(l)), format!("[{}]:{dport}", Ipv6Addr::from(r)))
                };
                out.push(DiagFlow {
                    family,
                    protocol: 0,
                    state,
                    local,
                    remote,
                    inode,
                    uid,
                    unix_path: None,
                    fd: None,
                });
            }
        }
        offset += (len + 3) & !3;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/linux/{name}", env!("CARGO_MANIFEST_DIR")))
            .expect("fixture")
    }

    #[test]
    fn parses_stat_with_spaces_in_comm() {
        let stat = fixture("stat.txt");
        let parsed = parse_stat(&stat).expect("stat");
        assert_eq!(parsed.pid, 4242);
        assert_eq!(parsed.name, "name with spaces");
        assert_eq!(parsed.ppid, 1);
        assert_eq!(parsed.utime, 1234);
        assert_eq!(parsed.stime, 567);
        assert_eq!(parsed.threads, 7);
        assert_eq!(parsed.starttime, 987654);
        assert_eq!(parsed.rss_pages, 1234);
    }

    #[test]
    fn detects_pid_reuse_from_starttime() {
        let first = parse_stat(&fixture("stat.txt")).expect("stat");
        let reused = fixture("stat.txt").replace("987654", "987999");
        let second = parse_stat(&reused).expect("stat");
        assert!(same_process(first.starttime, second.starttime) == false);
        assert!(same_process(first.starttime, first.starttime));
        assert_eq!(first.pid, second.pid);
    }

    #[test]
    fn parses_meminfo_and_loadavg() {
        let info = parse_meminfo(&fixture("meminfo.txt"));
        assert_eq!(info.total, 16 * 1024 * 1024 * 1024);
        assert_eq!(info.available, 8 * 1024 * 1024 * 1024);
        assert_eq!(info.swap_total, 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_loadavg("0.50 0.25 0.10 1/100 42"), (0.5, 0.25, 0.1));
    }

    #[test]
    fn parses_maps_and_cmdline() {
        let maps = parse_maps(&fixture("maps.txt"));
        assert_eq!(maps.len(), 3);
        assert_eq!(maps[0].start, 0x400000);
        assert_eq!(maps[0].perms, "r-xp");
        assert_eq!(maps[0].path.as_deref(), Some("/usr/bin/demo"));
        assert_eq!(
            parse_cmdline(b"/usr/bin/demo\0--flag\0value\0"),
            vec!["/usr/bin/demo", "--flag", "value"]
        );
    }

    #[test]
    fn parses_elf_and_classifies_emulation() {
        let data = std::fs::read(format!(
            "{}/tests/fixtures/linux/minimal.elf",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("elf fixture");
        let elf = parse_elf(&data).expect("elf");
        assert_eq!(elf.class, 2);
        assert_eq!(elf.machine, 62);
        let classification = classify_arch(
            183,
            &elf,
            Some("qemu-x86_64"),
            Some("/usr/libexec/qemu-binfmt/x86_64-binfmt-P"),
            0,
            None,
        );
        assert!(classification.translated);
        assert_eq!(classification.label, "x86_64");
        assert_eq!(
            classification.detail.as_deref(),
            Some("/usr/libexec/qemu-binfmt/x86_64-binfmt-P")
        );
    }

    #[test]
    fn detects_32bit_and_x32() {
        let mut elf = ElfInfo { class: 1, machine: 3, interpreter: None };
        let compat = classify_arch(62, &elf, None, None, 0, None);
        assert!(compat.compat32);
        elf.machine = 62;
        let x32 = classify_arch(62, &elf, None, None, 0, None);
        assert!(x32.x32);
    }

    #[test]
    fn parses_sock_diag_fixture() {
        let bytes = std::fs::read(format!(
            "{}/tests/fixtures/linux/inet_diag.bin",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("diag fixture");
        let flows = parse_inet_diag(&bytes);
        assert!(!flows.is_empty());
        assert_eq!(flows[0].family, 2);
        assert!(flows[0].local.starts_with("127.0.0.1"));
        assert!(flows[0].inode > 0);
    }
}
