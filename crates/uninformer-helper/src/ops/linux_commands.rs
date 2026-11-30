//! Pure Linux command builders and parsers used by the privileged helper.
//! Kept platform-independent so the tests run on the macOS development host.

use uninformer_ipc::SmartInfo;

pub fn proc_stat_start(text: &str) -> Option<(u32, u64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid = text[..open].trim().parse().ok()?;
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    let start = fields.get(19)?.parse().ok()?;
    Some((pid, start))
}

pub fn pid_start_matches(expected_start: u64, current_start: u64) -> bool {
    expected_start != 0 && expected_start == current_start
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NvmeAdminCmd {
    pub opcode: u8,
    pub flags: u8,
    pub rsvd1: u16,
    pub nsid: u32,
    pub cdw2: u32,
    pub cdw3: u32,
    pub metadata: u64,
    pub addr: u64,
    pub metadata_len: u32,
    pub data_len: u32,
    pub cdw10: u32,
    pub cdw11: u32,
    pub cdw12: u32,
    pub cdw13: u32,
    pub cdw14: u32,
    pub cdw15: u32,
    pub timeout_ms: u32,
    pub rsvd2: u32,
}

pub const NVME_ADMIN_GET_LOG_PAGE: u8 = 0x02;
pub const NVME_LOG_SMART: u8 = 0x02;
pub const NVME_IOCTL_ADMIN_CMD: libc::c_ulong = ((3u64 << 30)
    | ((std::mem::size_of::<NvmeAdminCmd>() as u64) << 16)
    | ((b'N' as u64) << 8)
    | 0x41) as libc::c_ulong;

pub fn nvme_smart_cmd(buffer: *mut u8, length: u32) -> NvmeAdminCmd {
    NvmeAdminCmd {
        opcode: NVME_ADMIN_GET_LOG_PAGE,
        nsid: 0xffff_ffff,
        addr: buffer as u64,
        data_len: length,
        cdw10: NVME_LOG_SMART as u32 | (((length / 4 - 1) & 0xffff) << 16),
        ..Default::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NvmeSmart {
    pub healthy: bool,
    pub temperature_c: Option<f32>,
    pub percentage_used: Option<u32>,
    pub data_units_read: Option<u64>,
    pub data_units_written: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub media_errors: Option<u64>,
}

pub fn parse_nvme_smart_log(data: &[u8]) -> NvmeSmart {
    let u64_at = |offset: usize| -> Option<u64> {
        let bytes = data.get(offset..offset + 8)?;
        Some(u64::from_le_bytes(bytes.try_into().ok()?))
    };
    let temperature = data
        .get(1..3)
        .and_then(|bytes| <[u8; 2]>::try_from(bytes).ok())
        .map(u16::from_le_bytes)
        .map(|kelvin| kelvin as f32 - 273.15);
    NvmeSmart {
        healthy: data.first().copied().unwrap_or(0) == 0,
        temperature_c: temperature,
        percentage_used: data.get(5).copied().map(u32::from),
        data_units_read: u64_at(32),
        data_units_written: u64_at(48),
        power_on_hours: u64_at(128),
        media_errors: u64_at(160),
    }
}

pub fn nvme_to_smart(path: &str, log: &[u8]) -> SmartInfo {
    let parsed = parse_nvme_smart_log(log);
    SmartInfo {
        device: path.to_string(),
        model: None,
        serial: None,
        firmware: None,
        healthy: Some(parsed.healthy),
        temperature_c: parsed.temperature_c,
        percentage_used: parsed.percentage_used,
        data_units_read: parsed.data_units_read,
        data_units_written: parsed.data_units_written,
        power_on_hours: parsed.power_on_hours,
        source: "NVME_IOCTL_ADMIN_CMD log page 0x02".to_string(),
    }
}

pub const SG_IO: libc::c_ulong = 0x2285;
pub const SG_DXFER_FROM_DEV: i32 = -3;

#[repr(C)]
#[derive(Default)]
pub struct SgIoHdr {
    pub interface_id: i32,
    pub dxfer_direction: i32,
    pub cmd_len: u8,
    pub mx_sb_len: u8,
    pub iovec_count: u16,
    pub dxfer_len: u32,
    pub dxferp: *mut libc::c_void,
    pub cmdp: *mut u8,
    pub sbp: *mut libc::c_void,
    pub timeout: u32,
    pub flags: u32,
    pub pack_id: i32,
    pub usr_ptr: *mut libc::c_void,
    pub status: u8,
    pub masked_status: u8,
    pub msg_status: u8,
    pub sb_len_wr: u8,
    pub host_status: u16,
    pub driver_status: u16,
    pub resid: i32,
    pub duration: u32,
    pub info: u32,
}

pub fn ata_smart_cdb() -> [u8; 16] {
    let mut cdb = [0u8; 16];
    cdb[0] = 0x85; // ATA PASS-THROUGH (16)
    cdb[1] = 4 << 1; // PIO data-in
    cdb[2] = 0x2e; // T_DIR, BYT_BLOK, T_LENGTH, CK_COND
    cdb[3] = 0xd0; // SMART READ DATA
    cdb[4] = 0x00;
    cdb[5] = 0x00;
    cdb[6] = 0x01; // sector count 1
    cdb[7] = 0x00;
    cdb[8] = 0x00;
    cdb[9] = 0xc2; // LBA 0xC24F00
    cdb[10] = 0x4f;
    cdb[11] = 0x00;
    cdb[12] = 0xa0; // device register
    cdb[13] = 0xb0; // ATA SMART command
    cdb[14] = 0x00;
    cdb[15] = 0x00;
    cdb
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AtaSmart {
    pub temperature_c: Option<i32>,
    pub power_on_hours: Option<u64>,
    pub reallocated_sectors: Option<u64>,
    pub wear_leveling: Option<u64>,
}

pub fn parse_ata_smart(data: &[u8]) -> AtaSmart {
    let mut out = AtaSmart::default();
    for index in 0..30 {
        let base = 2 + index * 12;
        let Some(id) = data.get(base).copied() else {
            break;
        };
        if id == 0 {
            continue;
        }
        let raw = data.get(base + 5..base + 11).unwrap_or(&[]);
        let raw_u64 = |len: usize| -> Option<u64> {
            let bytes = raw.get(..len)?;
            Some(match len {
                1 => bytes[0] as u64,
                2 => u16::from_le_bytes(bytes.try_into().ok()?) as u64,
                6 => u64::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3], 0, 0, 0, 0]),
                _ => return None,
            })
        };
        match id {
            9 => out.power_on_hours = raw_u64(6),
            5 => out.reallocated_sectors = raw_u64(6),
            194 => out.temperature_c = raw.first().map(|v| *v as i32),
            233 => out.wear_leveling = raw_u64(2),
            _ => {}
        }
    }
    out
}

pub fn ata_to_smart(path: &str, data: &[u8]) -> SmartInfo {
    let parsed = parse_ata_smart(data);
    SmartInfo {
        device: path.to_string(),
        model: None,
        serial: None,
        firmware: None,
        healthy: None,
        temperature_c: parsed.temperature_c.map(|value| value as f32),
        percentage_used: parsed
            .wear_leveling
            .map(|value| 100u32.saturating_sub(value as u32)),
        data_units_read: None,
        data_units_written: None,
        power_on_hours: parsed.power_on_hours,
        source: format!(
            "ATA SAT SMART via SG_IO (reallocated={:?})",
            parsed.reallocated_sectors
        ),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BpfInsn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

const BPF_LD: u16 = 0x00;
const BPF_H: u16 = 0x08;
const BPF_B: u16 = 0x10;
const BPF_ABS: u16 = 0x20;
const BPF_JMP: u16 = 0x05;
const BPF_JEQ: u16 = 0x10;
const BPF_K: u16 = 0x00;
const BPF_RET: u16 = 0x06;

fn accept_all() -> Vec<BpfInsn> {
    vec![BpfInsn {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: u32::MAX,
    }]
}

/// Compile the small filter language used by the helper:
/// `ip`, `ip6`, `tcp`, `udp`, `tcp or udp`, `port N`, `tcp port N`, `udp port N`.
/// `port N` matches either the source or destination port.
pub fn compile_filter(expression: &str) -> Result<Vec<BpfInsn>, String> {
    let expression = expression.trim().to_ascii_lowercase();
    if expression.is_empty() || expression == "all" {
        return Ok(accept_all());
    }
    let terms: Vec<&str> = expression
        .split(" or ")
        .flat_map(|part| part.split("||"))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if terms.is_empty() {
        return Err("empty filter".to_string());
    }
    let mut instructions: Vec<BpfInsn> = Vec::new();
    let mut accept_jumps: Vec<usize> = Vec::new();
    for term in terms {
        emit_term(term, &mut instructions, &mut accept_jumps)?;
    }
    // Reject is the fall-through target; matches jump over it to accept.
    instructions.push(BpfInsn {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: 0,
    });
    let accept = instructions.len();
    instructions.push(BpfInsn {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: u32::MAX,
    });
    for index in accept_jumps {
        let distance = accept.checked_sub(index + 1).ok_or("invalid filter jump")?;
        if distance > u8::MAX as usize {
            return Err("filter too long".to_string());
        }
        instructions[index].jt = distance as u8;
        instructions[index].jf = 0;
    }
    Ok(instructions)
}

fn emit_term(
    term: &str,
    instructions: &mut Vec<BpfInsn>,
    accept_jumps: &mut Vec<usize>,
) -> Result<(), String> {
    let mut parts = term.split_whitespace();
    let first = parts
        .next()
        .ok_or_else(|| "empty filter term".to_string())?;
    let second = parts.next();
    let third = parts.next();
    match (first, second, third) {
        ("ip", None, None) => emit_ethertype(0x0800, instructions, accept_jumps),
        ("ip6", None, None) => emit_ethertype(0x86dd, instructions, accept_jumps),
        ("tcp", None, None) => emit_ip_protocol(6, instructions, accept_jumps),
        ("udp", None, None) => emit_ip_protocol(17, instructions, accept_jumps),
        ("port", Some(number), None) => emit_port(number, instructions, accept_jumps),
        (proto @ ("tcp" | "udp"), Some("port"), Some(number)) => {
            let (ethertype, protocol) =
                emit_ip_protocol_guard(if proto == "tcp" { 6 } else { 17 }, instructions)?;
            emit_port(number, instructions, accept_jumps)?;
            let after_port = instructions.len();
            for jump in [ethertype, protocol] {
                let distance = after_port
                    .checked_sub(jump + 1)
                    .ok_or("invalid conjunction")?;
                if distance > u8::MAX as usize {
                    return Err("filter conjunction too long".to_string());
                }
                instructions[jump].jf = distance as u8;
            }
            Ok(())
        }
        _ => Err(format!("unsupported filter term: {term}")),
    }
}

fn emit_ethertype(
    ethertype: u32,
    instructions: &mut Vec<BpfInsn>,
    accept_jumps: &mut Vec<usize>,
) -> Result<(), String> {
    instructions.push(BpfInsn {
        code: BPF_LD | BPF_H | BPF_ABS,
        jt: 0,
        jf: 0,
        k: 12,
    });
    accept_jumps.push(instructions.len());
    instructions.push(BpfInsn {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: 0,
        jf: 0,
        k: ethertype,
    });
    Ok(())
}

fn emit_ip_protocol(
    protocol: u32,
    instructions: &mut Vec<BpfInsn>,
    accept_jumps: &mut Vec<usize>,
) -> Result<(), String> {
    instructions.push(BpfInsn {
        code: BPF_LD | BPF_H | BPF_ABS,
        jt: 0,
        jf: 0,
        k: 12,
    });
    instructions.push(BpfInsn {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: 0,
        jf: 2,
        k: 0x0800,
    });
    instructions.push(BpfInsn {
        code: BPF_LD | BPF_B | BPF_ABS,
        jt: 0,
        jf: 0,
        k: 23,
    });
    accept_jumps.push(instructions.len());
    instructions.push(BpfInsn {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: 0,
        jf: 0,
        k: protocol,
    });
    Ok(())
}

fn emit_ip_protocol_guard(
    protocol: u32,
    instructions: &mut Vec<BpfInsn>,
) -> Result<(usize, usize), String> {
    instructions.push(BpfInsn {
        code: BPF_LD | BPF_H | BPF_ABS,
        jt: 0,
        jf: 0,
        k: 12,
    });
    let ethertype = instructions.len();
    instructions.push(BpfInsn {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: 0,
        jf: 0,
        k: 0x0800,
    });
    instructions.push(BpfInsn {
        code: BPF_LD | BPF_B | BPF_ABS,
        jt: 0,
        jf: 0,
        k: 23,
    });
    let proto = instructions.len();
    instructions.push(BpfInsn {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: 0,
        jf: 0,
        k: protocol,
    });
    Ok((ethertype, proto))
}

fn emit_port(
    number: &str,
    instructions: &mut Vec<BpfInsn>,
    accept_jumps: &mut Vec<usize>,
) -> Result<(), String> {
    let port = number
        .parse::<u32>()
        .map_err(|_| format!("invalid port: {number}"))?;
    if port > 65535 {
        return Err(format!("port out of range: {port}"));
    }
    for offset in [34u32, 36] {
        instructions.push(BpfInsn {
            code: BPF_LD | BPF_H | BPF_ABS,
            jt: 0,
            jf: 0,
            k: offset,
        });
        accept_jumps.push(instructions.len());
        instructions.push(BpfInsn {
            code: BPF_JMP | BPF_JEQ | BPF_K,
            jt: 0,
            jf: 0,
            k: port,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_start_mismatch_is_detected() {
        let text = "4242 (name) S 1 2 3 0 -1 0 0 0 0 0 1 2 0 0 20 0 7 0 987654 0 0";
        let (pid, start) = proc_stat_start(text).expect("stat");
        assert_eq!(pid, 4242);
        assert_eq!(start, 987654);
        assert!(pid_start_matches(start, 987654));
        assert!(!pid_start_matches(start, 987655));
    }

    #[test]
    fn smart_command_structs_are_stable() {
        let mut buffer = [0u8; 512];
        let command = nvme_smart_cmd(buffer.as_mut_ptr(), 512);
        assert_eq!(command.opcode, 0x02);
        assert_eq!(command.nsid, 0xffff_ffff);
        assert_eq!(command.data_len, 512);
        assert_eq!(command.cdw10 & 0xff, 2);
        assert_eq!(std::mem::size_of::<NvmeAdminCmd>(), 72);
        assert_eq!(ata_smart_cdb()[0], 0x85);
        assert_eq!(ata_smart_cdb()[13], 0xb0);
    }

    #[test]
    fn smart_log_parsers_are_sane() {
        let mut log = [0u8; 512];
        log[0] = 0;
        log[1..3].copy_from_slice(&303u16.to_le_bytes());
        log[5] = 3;
        log[32..40].copy_from_slice(&1000u64.to_le_bytes());
        log[128..136].copy_from_slice(&120u64.to_le_bytes());
        let smart = parse_nvme_smart_log(&log);
        assert!(smart.healthy);
        assert!((smart.temperature_c.unwrap() - 29.85).abs() < 0.1);
        assert_eq!(smart.percentage_used, Some(3));
        assert_eq!(smart.power_on_hours, Some(120));

        let mut ata = [0u8; 512];
        ata[2] = 194;
        ata[2 + 5] = 35;
        ata[2 + 12] = 9;
        ata[2 + 17..2 + 21].copy_from_slice(&4321u32.to_le_bytes());
        let ata_smart = parse_ata_smart(&ata);
        assert_eq!(ata_smart.temperature_c, Some(35));
        assert_eq!(ata_smart.power_on_hours, Some(4321));
    }

    fn packet(protocol: u8, source: u16, destination: u16) -> Vec<u8> {
        let mut packet = vec![0u8; 54];
        packet[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
        packet[23] = protocol;
        packet[34..36].copy_from_slice(&source.to_be_bytes());
        packet[36..38].copy_from_slice(&destination.to_be_bytes());
        packet
    }

    fn eval_filter(program: &[BpfInsn], packet: &[u8]) -> u32 {
        let mut pc = 0usize;
        let mut acc = 0u32;
        loop {
            let insn = program[pc];
            match insn.code {
                0x28 => {
                    let offset = insn.k as usize;
                    acc = u16::from_be_bytes([packet[offset], packet[offset + 1]]) as u32;
                    pc += 1;
                }
                0x30 => {
                    acc = packet[insn.k as usize] as u32;
                    pc += 1;
                }
                0x15 => {
                    pc += 1 + if acc == insn.k { insn.jt } else { insn.jf } as usize;
                }
                0x06 => return insn.k,
                other => panic!("unexpected opcode {other:#x}"),
            }
        }
    }

    #[test]
    fn filter_compiler_supports_common_terms() {
        for expression in [
            "ip",
            "ip6",
            "tcp",
            "udp",
            "tcp or udp",
            "port 443",
            "tcp port 22",
        ] {
            let program = compile_filter(expression).expect(expression);
            assert!(program.len() >= 2, "{expression}");
            assert_eq!(program[program.len() - 2].k, 0);
            assert_eq!(program.last().unwrap().k, u32::MAX);
        }
        assert!(compile_filter("nonsense").is_err());

        let tcp_443 = packet(6, 50000, 443);
        let tcp_80 = packet(6, 50000, 80);
        let udp_443 = packet(17, 50000, 443);
        let tcp_port_443 = compile_filter("tcp port 443").unwrap();
        assert_ne!(eval_filter(&tcp_port_443, &tcp_443), 0);
        assert_eq!(eval_filter(&tcp_port_443, &tcp_80), 0);
        assert_eq!(eval_filter(&tcp_port_443, &udp_443), 0);
        let any_443 = compile_filter("port 443").unwrap();
        assert_ne!(eval_filter(&any_443, &udp_443), 0);
        let tcp_or_udp = compile_filter("tcp or udp").unwrap();
        assert_ne!(eval_filter(&tcp_or_udp, &tcp_443), 0);
        assert_ne!(eval_filter(&tcp_or_udp, &udp_443), 0);
        assert_eq!(eval_filter(&tcp_or_udp, &packet(1, 0, 0)), 0);
        let mut arp = packet(6, 0, 443);
        arp[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
        assert_eq!(eval_filter(&tcp_or_udp, &arp), 0);
    }
}
