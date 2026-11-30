//! Read-only AppleSMC user-client access.
//!
//! The `AppleSMC` match on Apple Silicon resolves to `AppleSMCKeysEndpoint`
//! and opens without privilege. Writes are deliberately not exposed here; the
//! privileged helper owns those.

use std::collections::HashMap;
use std::ffi::c_void;

use objc2_core_foundation::CFRetained;
use objc2_io_kit::{
    IOConnectCallStructMethod, IOServiceClose, IOServiceGetMatchingService, IOServiceMatching,
    IOServiceOpen, io_connect_t, io_object_t, kIOMainPortDefault,
};

use objc2_core_foundation::CFDictionary;

const KERNEL_INDEX_SMC: u32 = 2;
const SMC_CMD_READ_BYTES: u8 = 5;
const SMC_CMD_READ_INDEX: u8 = 8;
const SMC_CMD_READ_KEYINFO: u8 = 9;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmcVersion {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmcLimit {
    version: u16,
    length: u16,
    cpu: u32,
    gpu: u32,
    mem: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmcKeyInfoData {
    data_size: u32,
    data_type: u32,
    data_attributes: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SmcParam {
    key: u32,
    version: SmcVersion,
    limit: SmcLimit,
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
            version: SmcVersion::default(),
            limit: SmcLimit::default(),
            key_info: SmcKeyInfoData::default(),
            result: 0,
            status: 0,
            selector: 0,
            data32: 0,
            bytes: [0; 32],
        }
    }
}

const _: () = assert!(std::mem::size_of::<SmcParam>() == 80);
const _: () = assert!(std::mem::size_of::<SmcKeyInfoData>() == 12);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyMeta {
    pub key: String,
    pub data_type: String,
    pub data_size: u8,
}

#[derive(Clone, Debug)]
pub struct RawReading {
    pub meta: KeyMeta,
    pub bytes: Vec<u8>,
}

impl RawReading {
    pub fn number(&self) -> Result<f64, String> {
        decode_number(&self.meta.data_type, &self.bytes)
    }
}

pub struct Smc {
    conn: io_connect_t,
    keys: Option<Vec<String>>,
    meta: HashMap<String, KeyMeta>,
}

impl Smc {
    pub fn open() -> Result<Self, String> {
        let matching = unsafe { IOServiceMatching(c"AppleSMC".as_ptr()) };
        let Some(matching) = matching else {
            return Err("IOServiceMatching(AppleSMC) returned NULL".to_string());
        };
        let matching = unsafe { CFRetained::cast_unchecked::<CFDictionary>(matching) };
        let service: io_object_t =
            unsafe { IOServiceGetMatchingService(kIOMainPortDefault, Some(matching)) };
        if service == 0 {
            return Err("AppleSMC service is not present".to_string());
        }
        let mut conn: io_connect_t = 0;
        let kr = unsafe {
            IOServiceOpen(
                service,
                super::mach_task_self(),
                0,
                &mut conn,
            )
        };
        // IOServiceGetMatchingService returns a reference the caller owns.
        let _ = unsafe { objc2_io_kit::IOObjectRelease(service) };
        if kr != 0 || conn == 0 {
            return Err(format!("IOServiceOpen(AppleSMC) failed: 0x{kr:x}"));
        }
        Ok(Self {
            conn,
            keys: None,
            meta: HashMap::new(),
        })
    }

    fn call(&self, input: &SmcParam) -> Result<SmcParam, String> {
        let mut output = SmcParam::default();
        let mut output_size = std::mem::size_of::<SmcParam>();
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                KERNEL_INDEX_SMC,
                input as *const SmcParam as *const c_void,
                std::mem::size_of::<SmcParam>(),
                &mut output as *mut SmcParam as *mut c_void,
                &mut output_size,
            )
        };
        if kr != 0 {
            return Err(format!("IOConnectCallStructMethod failed: 0x{kr:x}"));
        }
        if output.result == 132 {
            return Err("SMC key not found".to_string());
        }
        if output.result != 0 {
            return Err(format!("SMC result {}", output.result));
        }
        Ok(output)
    }

    pub fn key_meta(&mut self, key: &str) -> Result<KeyMeta, String> {
        if let Some(meta) = self.meta.get(key) {
            return Ok(meta.clone());
        }
        let mut input = SmcParam::default();
        input.key = key_code(key)?;
        input.selector = SMC_CMD_READ_KEYINFO;
        let output = self.call(&input)?;
        let meta = KeyMeta {
            key: key.to_string(),
            data_type: type_name(output.key_info.data_type),
            data_size: output.key_info.data_size.min(32) as u8,
        };
        self.meta.insert(key.to_string(), meta.clone());
        Ok(meta)
    }

    pub fn read(&mut self, key: &str) -> Result<RawReading, String> {
        if key.len() != 4 {
            return Err("SMC key must be four ASCII bytes".to_string());
        }
        let meta = self.key_meta(key)?;
        if meta.data_size == 0 {
            return Err("SMC key has zero data size".to_string());
        }
        let mut input = SmcParam::default();
        input.key = key_code(key)?;
        input.key_info = SmcKeyInfoData {
            data_size: meta.data_size as u32,
            data_type: fourcc(&meta.data_type),
            data_attributes: 0,
        };
        input.selector = SMC_CMD_READ_BYTES;
        let output = self.call(&input)?;
        let len = meta.data_size as usize;
        Ok(RawReading {
            meta,
            bytes: output.bytes[..len].to_vec(),
        })
    }

    pub fn read_number(&mut self, key: &str) -> Result<f64, String> {
        self.read(key)?.number()
    }

    pub fn keys(&mut self) -> Result<&[String], String> {
        if self.keys.is_none() {
            let count = self.read_number("#KEY")? as u32;
            if count == 0 || count > 16_384 {
                return Err(format!("#KEY returned an implausible count {count}"));
            }
            let mut keys = Vec::with_capacity(count as usize);
            for index in 0..count {
                let mut input = SmcParam::default();
                input.selector = SMC_CMD_READ_INDEX;
                input.data32 = index;
                if let Ok(output) = self.call(&input) {
                    let key = fourcc_string(output.key);
                    if key.len() == 4 && key.bytes().all(|b| b.is_ascii_graphic()) {
                        keys.push(key);
                    }
                }
            }
            self.keys = Some(keys);
        }
        Ok(self.keys.as_deref().unwrap_or(&[]))
    }
}

impl Drop for Smc {
    fn drop(&mut self) {
        if self.conn != 0 {
            let _ = unsafe { IOServiceClose(self.conn) };
        }
    }
}

fn fourcc(key: &str) -> u32 {
    let b = key.as_bytes();
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn fourcc_string(value: u32) -> String {
    let bytes = value.to_be_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

fn type_name(value: u32) -> String {
    fourcc_string(value)
}

fn key_code(key: &str) -> Result<u32, String> {
    let bytes = key.as_bytes();
    if bytes.len() != 4 || !bytes.iter().all(|b| b.is_ascii()) {
        return Err("SMC key must be exactly four ASCII bytes".to_string());
    }
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Decode the numeric SMC types seen on Apple Silicon and Intel Macs.
///
/// `{fds` is a non-scalar fan descriptor; callers must present its raw bytes
/// rather than a number.
pub fn decode_number(type_name: &str, bytes: &[u8]) -> Result<f64, String> {
    let need = |n: usize| {
        if bytes.len() < n {
            Err(format!(
                "SMC type {type_name:?} needs {n} bytes, got {}",
                bytes.len()
            ))
        } else {
            Ok(())
        }
    };
    let value = match type_name {
        "flt " => {
            need(4)?;
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        "sp78" | "fp88" => {
            need(2)?;
            i16::from_be_bytes([bytes[0], bytes[1]]) as f64 / 256.0
        }
        "fpe2" => {
            need(2)?;
            u16::from_be_bytes([bytes[0], bytes[1]]) as f64 / 4.0
        }
        "ioft" => {
            need(8)?;
            let raw = u64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            raw as f64 / 65_536.0
        }
        "ui8 " => {
            need(1)?;
            bytes[0] as f64
        }
        "si8 " => {
            need(1)?;
            (bytes[0] as i8) as f64
        }
        "ui16" => {
            need(2)?;
            u16::from_be_bytes([bytes[0], bytes[1]]) as f64
        }
        "si16" => {
            need(2)?;
            i16::from_be_bytes([bytes[0], bytes[1]]) as f64
        }
        "ui32" => {
            need(4)?;
            u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        "si32" => {
            need(4)?;
            i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        "{fds" => {
            need(16)?;
            return Err("SMC type {fds is a fan descriptor, not a scalar".to_string());
        }
        other => return Err(format!("Unsupported SMC type {other:?}")),
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err("SMC value is not finite".to_string())
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn printable_descriptor(bytes: &[u8]) -> String {
    let text: String = bytes
        .iter()
        .map(|b| {
            if b.is_ascii_graphic() || *b == b' ' {
                *b as char
            } else {
                '.'
            }
        })
        .collect();
    format!("{} (hex {})", text.trim(), hex(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smc_param_matches_kernel_abi() {
        assert_eq!(std::mem::size_of::<SmcParam>(), 80);
        assert_eq!(std::mem::size_of::<SmcKeyInfoData>(), 12);
    }

    #[test]
    fn decodes_sp78() {
        assert_eq!(decode_number("sp78", &[0x4e, 0xd0]).unwrap(), 78.8125);
        assert_eq!(decode_number("sp78", &[0xfb, 0x00]).unwrap(), -5.0);
    }

    #[test]
    fn decodes_fp88_and_fpe2() {
        assert_eq!(decode_number("fp88", &[0x4e, 0xd0]).unwrap(), 78.8125);
        assert_eq!(decode_number("fpe2", &[0x0f, 0xa0]).unwrap(), 1000.0);
    }

    #[test]
    fn decodes_flt_little_endian() {
        let bytes = 78.969_f32.to_le_bytes();
        assert!((decode_number("flt ", &bytes).unwrap() - 78.969).abs() < 1e-4);
    }

    #[test]
    fn decodes_integers() {
        assert_eq!(decode_number("ui8 ", &[42]).unwrap(), 42.0);
        assert_eq!(decode_number("si8 ", &[0xff]).unwrap(), -1.0);
        assert_eq!(decode_number("ui16", &[0x09, 0xc4]).unwrap(), 2500.0);
        assert_eq!(decode_number("si16", &[0xff, 0xff]).unwrap(), -1.0);
        assert_eq!(decode_number("ui32", &[0x00, 0x00, 0x09, 0xc4]).unwrap(), 2500.0);
        assert_eq!(decode_number("si32", &[0xff, 0xff, 0xff, 0xff]).unwrap(), -1.0);
        assert_eq!(
            decode_number("ioft", &[0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00]).unwrap(),
            1.0
        );
    }

    #[test]
    fn decodes_captured_power_bytes_as_little_endian_floats() {
        // Captured from AppleSMCKeysEndpoint on Mac17,5 (macOS 27.3).
        let pstr = [0xbf, 0xe4, 0x39, 0x41];
        let pdtr = [0xa5, 0x1b, 0x27, 0x41];
        let ppbr = [0xd4, 0xa4, 0x09, 0x3d];
        assert!((decode_number("flt ", &pstr).unwrap() - 11.618_346).abs() < 1e-5);
        assert!((decode_number("flt ", &pdtr).unwrap() - 10.444_249).abs() < 1e-5);
        assert!((decode_number("flt ", &ppbr).unwrap() - 0.033_604_46).abs() < 1e-8);
        // A big-endian read of PDTR would be ~1.4e-14, not a wattage.
        assert!(decode_number("flt ", &pdtr).unwrap() > 0.001);
    }

    #[test]
    fn fan_descriptor_is_not_a_number() {
        let bytes = [b'F', b'a', b'n', b'0', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(decode_number("{fds", &bytes).is_err());
        assert_eq!(printable_descriptor(&bytes), "Fan0............ (hex 46616e30000000000000000000000000)");
    }

    #[test]
    fn rejects_short_and_unknown() {
        assert!(decode_number("sp78", &[0x4e]).is_err());
        assert!(decode_number("ui32", &[0, 0, 0]).is_err());
        assert!(decode_number("zzzz", &[0, 0, 0, 0]).is_err());
    }

    #[test]
    #[ignore = "requires live AppleSMC access"]
    fn live_reads_key_count_and_temperature() {
        let mut smc = Smc::open().expect("AppleSMC should open");
        let keys = smc.keys().expect("keys").to_vec();
        assert!(keys.len() > 100, "expected a real key inventory");
        assert!(keys.iter().any(|key| key.starts_with('T')));
        let reading = smc.read("Tp01").expect("Tp01 should read");
        let value = reading.number().expect("Tp01 should decode");
        assert!((0.0..=130.0).contains(&value), "Tp01 out of range: {value}");
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SmcError {
    Unavailable(String),
    Timeout,
    Failed(String),
}

impl std::fmt::Display for SmcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "SMC unavailable: {reason}"),
            Self::Timeout => write!(f, "SMC request timed out"),
            Self::Failed(reason) => write!(f, "SMC request failed: {reason}"),
        }
    }
}

enum Command {
    Keys(std::sync::mpsc::Sender<Result<Vec<String>, String>>),
    Read(String, std::sync::mpsc::Sender<Result<RawReading, String>>),
    ReadNumber(String, std::sync::mpsc::Sender<Result<f64, String>>),
}

fn receive<T>(rx: std::sync::mpsc::Receiver<T>, timeout: std::time::Duration) -> Result<T, SmcError> {
    match rx.recv_timeout(timeout) {
        Ok(value) => Ok(value),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(SmcError::Timeout),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(SmcError::Unavailable("SMC worker stopped".to_string()))
        }
    }
}

pub struct SharedSmc {
    tx: std::sync::mpsc::Sender<Command>,
    cache: std::sync::Arc<std::sync::Mutex<HashMap<String, (f64, std::time::Instant)>>>,
    last_error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl SharedSmc {
    fn get() -> &'static Self {
        static WORKER: std::sync::OnceLock<SharedSmc> = std::sync::OnceLock::new();
        WORKER.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Command>();
            let cache = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
            let last_error = std::sync::Arc::new(std::sync::Mutex::new(None));
            let worker_cache = cache.clone();
            let worker_error = last_error.clone();
            std::thread::Builder::new()
                .name("uninformer-smc-worker".to_string())
                .spawn(move || smc_worker(rx, worker_cache, worker_error))
                .expect("spawn SMC worker");
            Self {
                tx,
                cache,
                last_error,
            }
        })
    }

    pub fn keys(timeout: std::time::Duration) -> Result<Vec<String>, SmcError> {
        let (tx, rx) = std::sync::mpsc::channel();
        Self::get()
            .tx
            .send(Command::Keys(tx))
            .map_err(|_| SmcError::Unavailable("SMC worker is not running".to_string()))?;
        receive(rx, timeout).and_then(|result| result.map_err(SmcError::Failed))
    }

    pub fn read(key: &str, timeout: std::time::Duration) -> Result<RawReading, SmcError> {
        let (tx, rx) = std::sync::mpsc::channel();
        Self::get()
            .tx
            .send(Command::Read(key.to_string(), tx))
            .map_err(|_| SmcError::Unavailable("SMC worker is not running".to_string()))?;
        receive(rx, timeout).and_then(|result| result.map_err(SmcError::Failed))
    }

    pub fn read_number(key: &str, timeout: std::time::Duration) -> Result<f64, SmcError> {
        let (tx, rx) = std::sync::mpsc::channel();
        Self::get()
            .tx
            .send(Command::ReadNumber(key.to_string(), tx))
            .map_err(|_| SmcError::Unavailable("SMC worker is not running".to_string()))?;
        receive(rx, timeout).and_then(|result| result.map_err(SmcError::Failed))
    }

    pub fn cached(key: &str) -> Option<(f64, std::time::Instant)> {
        Self::get()
            .cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(key).copied())
    }

    pub fn last_error() -> Option<String> {
        Self::get().last_error.lock().ok().and_then(|error| error.clone())
    }
}

fn smc_worker(
    rx: std::sync::mpsc::Receiver<Command>,
    cache: std::sync::Arc<std::sync::Mutex<HashMap<String, (f64, std::time::Instant)>>>,
    last_error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
) {
    let mut client: Option<Smc> = None;
    let mut next_retry = std::time::Instant::now();
    while let Ok(command) = rx.recv() {
        if client.is_none() {
            if std::time::Instant::now() < next_retry {
                reply_error(command, "SMC connection is in retry backoff");
                continue;
            }
            match Smc::open() {
                Ok(opened) => {
                    client = Some(opened);
                    if let Ok(mut error) = last_error.lock() {
                        *error = None;
                    }
                }
                Err(error) => {
                    next_retry = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    if let Ok(mut last) = last_error.lock() {
                        *last = Some(error.clone());
                    }
                    reply_error(command, &error);
                    continue;
                }
            }
        }
        let Some(smc) = client.as_mut() else {
            reply_error(command, "SMC connection is unavailable");
            continue;
        };
        match command {
            Command::Keys(reply) => match smc.keys() {
                Ok(keys) => {
                    let _ = reply.send(Ok(keys.to_vec()));
                }
                Err(error) => {
                    if fatal(&error) {
                        client = None;
                        next_retry = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    }
                    if let Ok(mut last) = last_error.lock() {
                        *last = Some(error.clone());
                    }
                    let _ = reply.send(Err(error));
                }
            },
            Command::Read(key, reply) => match smc.read(&key) {
                Ok(reading) => {
                    if let Ok(mut last) = last_error.lock() {
                        *last = None;
                    }
                    let _ = reply.send(Ok(reading));
                }
                Err(error) => {
                    if fatal(&error) {
                        client = None;
                        next_retry = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    }
                    if let Ok(mut last) = last_error.lock() {
                        *last = Some(error.clone());
                    }
                    let _ = reply.send(Err(error));
                }
            },
            Command::ReadNumber(key, reply) => match smc.read_number(&key) {
                Ok(value) => {
                    if let Ok(mut cache) = cache.lock() {
                        cache.insert(key, (value, std::time::Instant::now()));
                    }
                    if let Ok(mut last) = last_error.lock() {
                        *last = None;
                    }
                    let _ = reply.send(Ok(value));
                }
                Err(error) => {
                    if fatal(&error) {
                        client = None;
                        next_retry = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    }
                    if let Ok(mut last) = last_error.lock() {
                        *last = Some(error.clone());
                    }
                    let _ = reply.send(Err(error));
                }
            },
        }
    }
}

fn reply_error(command: Command, error: &str) {
    match command {
        Command::Keys(reply) => {
            let _ = reply.send(Err(error.to_string()));
        }
        Command::Read(_, reply) => {
            let _ = reply.send(Err(error.to_string()));
        }
        Command::ReadNumber(_, reply) => {
            let _ = reply.send(Err(error.to_string()));
        }
    }
}

fn fatal(error: &str) -> bool {
    error.contains("IOConnectCallStructMethod")
        || error.contains("IOBusy")
        || error.contains("not responding")
        || error.contains("0x")
}


#[cfg(test)]
mod worker_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn receive_returns_typed_timeout() {
        let (_tx, rx) = std::sync::mpsc::channel::<u8>();
        assert_eq!(receive(rx, Duration::from_millis(20)), Err(SmcError::Timeout));
    }

    #[test]
    fn fatal_io_errors_trigger_reconnect() {
        assert!(fatal("IOConnectCallStructMethod failed: 0xe00002c1"));
        assert!(!fatal("SMC key not found"));
    }
}
