use std::mem::size_of;

use objc2_core_foundation::{CFDictionary, CFRetained};
use objc2_io_kit::{
    IOConnectCallStructMethod, IOServiceClose, IOServiceGetMatchingService, IOServiceMatching,
    IOServiceOpen, io_object_t, kIOMainPortDefault,
};
use uninformer_ipc::{SmcKeyInfo, SmcValue};

const KERN_SUCCESS: i32 = 0;
const K_IO_RETURN_NOT_PRIVILEGED: i32 = 0xE000_02C1u32 as i32;
const SMC_SELECTOR_READ: u8 = 5;
const SMC_SELECTOR_WRITE: u8 = 6;
const SMC_SELECTOR_KEY_INFO: u8 = 9;
const SMC_DRIVER_SELECTOR: u32 = 2;

#[repr(C)]
#[derive(Copy, Clone)]
struct SmcVersion {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SmcLimitData {
    version: u16,
    length: u16,
    cpu_limit: u32,
    gpu_limit: u32,
    mem_limit: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SmcKeyInfoData {
    data_size: u32,
    data_type: u32,
    data_attributes: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SmcParam {
    key: u32,
    version: SmcVersion,
    limit: SmcLimitData,
    key_info: SmcKeyInfoData,
    result: u8,
    status: u8,
    selector: u8,
    data32: u32,
    bytes: [u8; 32],
}

impl Default for SmcParam {
    fn default() -> Self {
        Self {
            key: 0,
            version: SmcVersion {
                major: 0,
                minor: 0,
                build: 0,
                reserved: 0,
                release: 0,
            },
            limit: SmcLimitData {
                version: 0,
                length: 0,
                cpu_limit: 0,
                gpu_limit: 0,
                mem_limit: 0,
            },
            key_info: SmcKeyInfoData {
                data_size: 0,
                data_type: 0,
                data_attributes: 0,
            },
            result: 0,
            status: 0,
            selector: 0,
            data32: 0,
            bytes: [0; 32],
        }
    }
}

pub struct Smc {
    conn: u32,
}

impl Smc {
    pub fn open() -> Result<Self, String> {
        let matching = matching("AppleSMC");
        let service = IoObject::new(unsafe {
            IOServiceGetMatchingService(kIOMainPortDefault, matching)
        })
        .ok_or_else(|| "AppleSMC service not present".to_string())?;
        let mut conn = 0u32;
        let kr = unsafe {
            IOServiceOpen(
                service.get(),
                #[allow(deprecated)]
                libc::mach_task_self(),
                0,
                &mut conn,
            )
        };
        if kr != 0 || conn == 0 {
            if conn != 0 {
                IOServiceClose(conn);
            }
            return Err(format!("IOServiceOpen(AppleSMC) failed kr=0x{kr:x}"));
        }
        Ok(Self { conn })
    }

    fn call(&self, input: &SmcParam) -> Result<SmcParam, String> {
        let mut output = SmcParam::default();
        let mut output_size = size_of::<SmcParam>() as libc::size_t;
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                SMC_DRIVER_SELECTOR,
                input as *const _ as *const libc::c_void,
                size_of::<SmcParam>(),
                &mut output as *mut _ as *mut libc::c_void,
                &mut output_size,
            )
        };
        if kr == K_IO_RETURN_NOT_PRIVILEGED {
            return Err("NotPrivileged: root helper required for SMC access".to_string());
        }
        if kr != KERN_SUCCESS {
            return Err(format!("IOConnectCallStructMethod failed kr=0x{kr:x}"));
        }
        if output.result == 132 {
            return Err("SMC key not found".to_string());
        }
        if output.result != 0 {
            return Err(format!("SMC result {}", output.result));
        }
        Ok(output)
    }

    fn key_info(&self, key: &str) -> Result<SmcKeyInfoData, String> {
        let mut input = SmcParam::default();
        input.key = key_code(key)?;
        input.selector = SMC_SELECTOR_KEY_INFO;
        Ok(self.call(&input)?.key_info)
    }

    pub fn read(&self, key: &str) -> Result<SmcValue, String> {
        let info = self.key_info(key)?;
        let mut input = SmcParam::default();
        input.key = key_code(key)?;
        input.key_info = info;
        input.selector = SMC_SELECTOR_READ;
        let output = self.call(&input)?;
        let size = (info.data_size as usize).min(32);
        let data = output.bytes[..size].to_vec();
        Ok(SmcValue {
            key: key.to_string(),
            data,
            data_type: type_name(info.data_type),
        })
    }

    pub fn enumerate_keys(&self, prefix: Option<&str>) -> Result<Vec<SmcKeyInfo>, String> {
        let key_count = self.read("#KEY")?;
        if key_count.data.len() != 4 {
            return Err("#KEY did not return a u32".to_string());
        }
        let count = u32::from_be_bytes([
            key_count.data[0],
            key_count.data[1],
            key_count.data[2],
            key_count.data[3],
        ]);
        let mut keys = Vec::new();
        for index in 0..count {
            let mut input = SmcParam::default();
            input.selector = 8; // GetKeyFromIndex
            input.data32 = index;
            let output = self.call(&input)?;
            let bytes = output.key.to_be_bytes();
            let key = String::from_utf8_lossy(&bytes).trim().to_string();
            if key.is_empty() {
                continue;
            }
            if let Some(prefix) = prefix {
                if !key.starts_with(prefix) {
                    continue;
                }
            }
            let info = self.key_info(&key)?;
            keys.push(SmcKeyInfo {
                key,
                data_type: type_name(info.data_type),
                data_size: info.data_size,
            });
        }
        Ok(keys)
    }

    pub fn write(&self, key: &str, data: &[u8]) -> Result<(), String> {
        let info = self.key_info(key)?;
        if data.len() != info.data_size as usize || data.len() > 32 {
            return Err(format!(
                "SMC write length {} does not match key data size {}",
                data.len(),
                info.data_size
            ));
        }
        let mut input = SmcParam::default();
        input.key = key_code(key)?;
        input.key_info = info;
        input.selector = SMC_SELECTOR_WRITE;
        input.bytes[..data.len()].copy_from_slice(data);
        let _ = self.call(&input)?;
        Ok(())
    }
}

impl Drop for Smc {
    fn drop(&mut self) {
        IOServiceClose(self.conn);
    }
}

fn matching(class: &str) -> Option<CFRetained<CFDictionary>> {
    let name = std::ffi::CString::new(class).ok()?;
    let matching = unsafe { IOServiceMatching(name.as_ptr()) }?;
    // SAFETY: IOServiceGetMatchingService consumes a CFDictionary; the
    // mutable dictionary returned by IOServiceMatching is toll-free bridged.
    Some(unsafe { CFRetained::cast_unchecked(matching) })
}

struct IoObject(io_object_t);

impl IoObject {
    fn new(handle: io_object_t) -> Option<Self> {
        (handle != 0).then_some(Self(handle))
    }

    fn get(&self) -> io_object_t {
        self.0
    }
}

impl Drop for IoObject {
    fn drop(&mut self) {
        objc2_io_kit::IOObjectRelease(self.0);
    }
}

fn key_code(key: &str) -> Result<u32, String> {
    let bytes = key.as_bytes();
    if bytes.len() != 4 {
        return Err("SMC key must be exactly four ASCII bytes".to_string());
    }
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn type_name(value: u32) -> String {
    let bytes = value.to_be_bytes();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

pub fn probe() -> Result<(), String> {
    let smc = Smc::open()?;
    let _ = smc.read("#KEY")?;
    Ok(())
}
