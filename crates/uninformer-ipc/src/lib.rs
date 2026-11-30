//! Versioned privileged-helper protocol.
//!
//! The wire format is a 4-byte big-endian length followed by a postcard-encoded
//! [`Envelope`]. Every request carries a protocol version, request id and
//! relative deadline. The server enforces frame limits, handshake ordering,
//! the op allowlist and deadlines before dispatching to a [`Service`].
//!
//! Transports are byte-stream based: XPC data on macOS, Unix sockets on Linux,
//! and [`memory_pair`] for tests.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u16 = 3;
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_MEMORY_READ: u32 = 16 * 1024 * 1024;
pub const MAX_PACKET_RECORDS: u32 = 4096;
/// Protocol default upper bound. Individual one-shot ops use shorter budgets.
pub const DEFAULT_TIMEOUT_MS: u32 = 10_000;
pub const CAPABILITY_TIMEOUT_MS: u32 = 5_000;
pub const TASK_TIMEOUT_MS: u32 = 2_000;
pub const SMART_TIMEOUT_MS: u32 = 5_000;
pub const SERVICE_ACTION_TIMEOUT_MS: u32 = 10_000;

// ── Capability model ────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PrivilegedOp {
    TaskPort,
    ReadTaskMemory,
    SmcRead,
    SmcWrite,
    SmartRead,
    PacketCapture,
    EndpointSecurity,
    LaunchdSystem,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityState {
    Available,
    Denied { reason: String },
    Unsupported { reason: String },
}

impl CapabilityState {
    pub fn available() -> Self {
        Self::Available
    }

    pub fn denied(reason: impl Into<String>) -> Self {
        Self::Denied {
            reason: reason.into(),
        }
    }

    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self::Unsupported {
            reason: reason.into(),
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::Denied { reason } | Self::Unsupported { reason } => Some(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceState {
    pub source: String,
    pub state: CapabilityState,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpCapability {
    pub op: PrivilegedOp,
    /// Aggregate: Available if any source is available; otherwise the first
    /// decisive Denied/Unsupported state. Per-source detail stays in `sources`.
    pub state: CapabilityState,
    pub sources: Vec<SourceState>,
    pub detail: String,
}

impl OpCapability {
    /// Aggregate from the first source. Use when the operation has no true
    /// fallback: other sources are still listed for UI fallback decisions.
    pub fn from_sources_primary(op: PrivilegedOp, sources: Vec<SourceState>) -> Self {
        let state = sources
            .first()
            .map(|source| source.state.clone())
            .unwrap_or_else(|| CapabilityState::unsupported("no source probed"));
        let detail = sources
            .iter()
            .map(|source| format!("{}: {}", source.source, source.state.reason().unwrap_or("available")))
            .collect::<Vec<_>>()
            .join("; ");
        Self { op, state, sources, detail }
    }

    pub fn from_sources(op: PrivilegedOp, sources: Vec<SourceState>) -> Self {
        let state = sources
            .iter()
            .find(|source| source.state.is_available())
            .map(|source| source.state.clone())
            .or_else(|| sources.first().map(|source| source.state.clone()))
            .unwrap_or_else(|| CapabilityState::unsupported("no source probed"));
        let detail = sources
            .iter()
            .map(|source| format!("{}: {}", source.source, source.state.reason().unwrap_or("available")))
            .collect::<Vec<_>>()
            .join("; ");
        Self { op, state, sources, detail }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperCapabilities {
    pub protocol: u16,
    pub helper_version: String,
    pub root: bool,
    pub endpoint_security_entitled: bool,
    pub ops: Vec<OpCapability>,
    pub notes: Vec<String>,
}

impl HelperCapabilities {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        let ops = [
            PrivilegedOp::TaskPort,
            PrivilegedOp::ReadTaskMemory,
            PrivilegedOp::SmcRead,
            PrivilegedOp::SmcWrite,
            PrivilegedOp::SmartRead,
            PrivilegedOp::PacketCapture,
            PrivilegedOp::EndpointSecurity,
            PrivilegedOp::LaunchdSystem,
        ]
        .into_iter()
        .map(|op| OpCapability {
            op,
            state: CapabilityState::denied(reason.clone()),
            sources: vec![SourceState {
                source: "helper".to_string(),
                state: CapabilityState::denied(reason.clone()),
                detail: reason.clone(),
            }],
            detail: reason.clone(),
        })
        .collect();
        Self {
            protocol: PROTOCOL_VERSION,
            helper_version: String::new(),
            root: false,
            endpoint_security_entitled: false,
            ops,
            notes: vec![reason],
        }
    }

    pub fn state(&self, op: PrivilegedOp) -> Option<&CapabilityState> {
        self.ops.iter().find(|entry| entry.op == op).map(|entry| &entry.state)
    }
}

/// Registry/allowlist. Adding a variant here is a protocol extension; older
/// peers can still decode it as `RequestOp::Unknown` and reject it explicitly.
#[derive(Clone, Copy, Debug)]
pub struct OpDescriptor {
    pub id: u16,
    pub name: &'static str,
}

pub const OP_REGISTRY: &[OpDescriptor] = &[
    OpDescriptor { id: 1, name: "hello" },
    OpDescriptor { id: 2, name: "capabilities" },
    OpDescriptor { id: 3, name: "capability_probe" },
    OpDescriptor { id: 10, name: "task_port" },
    OpDescriptor { id: 11, name: "task_threads" },
    OpDescriptor { id: 12, name: "read_task_memory" },
    OpDescriptor { id: 20, name: "smc_read" },
    OpDescriptor { id: 21, name: "smc_write" },
    OpDescriptor { id: 22, name: "smc_enumerate" },
    OpDescriptor { id: 23, name: "ioreport_channels" },
    OpDescriptor { id: 30, name: "smart_read" },
    OpDescriptor { id: 31, name: "nvme_log_pages" },
    OpDescriptor { id: 40, name: "launchd_list" },
    OpDescriptor { id: 41, name: "launchd_action" },
    OpDescriptor { id: 42, name: "launchd_properties" },
    OpDescriptor { id: 43, name: "launchd_install_plist" },
    OpDescriptor { id: 44, name: "launchd_remove_plist" },
    OpDescriptor { id: 45, name: "service_action" },
    OpDescriptor { id: 50, name: "endpoint_security" },
    OpDescriptor { id: 60, name: "packet_capture" },
];

pub fn op_name(id: u16) -> Option<&'static str> {
    OP_REGISTRY.iter().find(|entry| entry.id == id).map(|entry| entry.name)
}

// ── Operations ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchdAction {
    Start,
    Stop,
    Load,
    Unload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceScope {
    User,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
    Load,
    Unload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EsAction {
    Start,
    Stop,
    Poll,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub request_id: u64,
    pub deadline_ms: u32,
    pub op: RequestOp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum RequestOp {
    Hello { client_version: String },
    Capabilities,
    CapabilityProbe,
    TaskPort { pid: u32, start_time: u64 },
    TaskThreads { pid: u32, start_time: u64 },
    ReadTaskMemory {
        pid: u32,
        start_time: u64,
        address: u64,
        length: u32,
    },
    SmcRead { key: String },
    SmcWrite { key: String, data: Vec<u8> },
    SmartRead { device: String },
    LaunchdList,
    LaunchdAction { action: LaunchdAction, label: String },
    /// Typed service control. macOS maps to launch_msg in the selected domain;
    /// Linux maps to the systemd manager on the system/session bus.
    ServiceAction { action: ServiceAction, name: String, scope: ServiceScope },
    EndpointSecurity { action: EsAction, events: Vec<u32> },
    PacketCapture {
        interface: String,
        count: u32,
        timeout_ms: u32,
    },
    SmcEnumerate { prefix: Option<String> },
    IoReportChannels { group: Option<String> },
    NvmeLogPages { device: String },
    LaunchdProperties { label: String },
    LaunchdInstallPlist { label: String, plist: String },
    LaunchdRemovePlist { label: String },
    /// Forward-compatible envelope for an operation this build does not know.
    Unknown { op_id: u16, payload: Vec<u8> },
}

impl RequestOp {
    /// The allowlist. Unknown/streamed operations never reach a service.
    pub fn privileged_op(&self) -> Option<PrivilegedOp> {
        match self {
            Self::Hello { .. } | Self::Capabilities | Self::CapabilityProbe => None,
            Self::TaskPort { .. } | Self::TaskThreads { .. } => Some(PrivilegedOp::TaskPort),
            Self::ReadTaskMemory { .. } => Some(PrivilegedOp::ReadTaskMemory),
            Self::SmcRead { .. } => Some(PrivilegedOp::SmcRead),
            Self::SmcWrite { .. } => Some(PrivilegedOp::SmcWrite),
            Self::SmartRead { .. } => Some(PrivilegedOp::SmartRead),
            Self::LaunchdList | Self::LaunchdAction { .. } | Self::ServiceAction { .. } => {
                Some(PrivilegedOp::LaunchdSystem)
            }
            Self::EndpointSecurity { .. } => Some(PrivilegedOp::EndpointSecurity),
            Self::PacketCapture { .. } => Some(PrivilegedOp::PacketCapture),
            Self::SmcEnumerate { .. } => Some(PrivilegedOp::SmcRead),
            Self::IoReportChannels { .. } => None,
            Self::NvmeLogPages { .. } => Some(PrivilegedOp::SmartRead),
            Self::LaunchdProperties { .. } => Some(PrivilegedOp::LaunchdSystem),
            Self::LaunchdInstallPlist { .. } | Self::LaunchdRemovePlist { .. } => {
                Some(PrivilegedOp::LaunchdSystem)
            }
            Self::Unknown { .. } => None,
        }
    }

    pub fn op_id(&self) -> u16 {
        match self {
            Self::Hello { .. } => 1,
            Self::Capabilities => 2,
            Self::CapabilityProbe => 3,
            Self::TaskPort { .. } => 10,
            Self::TaskThreads { .. } => 11,
            Self::ReadTaskMemory { .. } => 12,
            Self::SmcRead { .. } => 20,
            Self::SmcWrite { .. } => 21,
            Self::SmcEnumerate { .. } => 22,
            Self::IoReportChannels { .. } => 23,
            Self::SmartRead { .. } => 30,
            Self::NvmeLogPages { .. } => 31,
            Self::LaunchdList => 40,
            Self::LaunchdAction { .. } => 41,
            Self::ServiceAction { .. } => 45,
            Self::LaunchdProperties { .. } => 42,
            Self::LaunchdInstallPlist { .. } => 43,
            Self::LaunchdRemovePlist { .. } => 44,
            Self::EndpointSecurity { .. } => 50,
            Self::PacketCapture { .. } => 60,
            Self::Unknown { op_id, .. } => *op_id,
        }
    }

    /// Per-operation client budget. Periodic callers must not inherit a 30 s
    /// default for cheap one-shot reads.
    pub fn default_timeout_ms(&self) -> u32 {
        match self {
            Self::Hello { .. } | Self::Capabilities | Self::CapabilityProbe => CAPABILITY_TIMEOUT_MS,
            Self::TaskPort { .. } | Self::TaskThreads { .. } => TASK_TIMEOUT_MS,
            Self::SmartRead { .. } | Self::NvmeLogPages { .. } => SMART_TIMEOUT_MS,
            Self::ServiceAction { .. } | Self::LaunchdAction { .. } => SERVICE_ACTION_TIMEOUT_MS,
            Self::SmcRead { .. } | Self::SmcWrite { .. } | Self::SmcEnumerate { .. } => TASK_TIMEOUT_MS,
            _ => DEFAULT_TIMEOUT_MS,
        }
    }

    pub fn validate(&self) -> Result<(), (ErrorCode, String)> {
        match self {
            Self::ReadTaskMemory { length, .. } if *length > MAX_MEMORY_READ => Err((
                ErrorCode::TooLarge,
                format!("memory read {length} exceeds {MAX_MEMORY_READ}"),
            )),
            Self::ReadTaskMemory { address: 0, .. } => {
                Err((ErrorCode::InvalidArgument, "address 0".to_string()))
            }
            Self::SmcRead { key } | Self::SmcWrite { key, .. } if key.len() != 4 => {
                Err((ErrorCode::InvalidArgument, "SMC key must be four bytes".to_string()))
            }
            Self::SmcWrite { data, .. } if data.len() > 32 => {
                Err((ErrorCode::TooLarge, "SMC write exceeds 32 bytes".to_string()))
            }
            Self::PacketCapture { count, timeout_ms, interface } => {
                if *count == 0 || *count > MAX_PACKET_RECORDS {
                    return Err((ErrorCode::InvalidArgument, "packet count out of range".to_string()));
                }
                if *timeout_ms > 30_000 {
                    return Err((ErrorCode::InvalidArgument, "packet timeout out of range".to_string()));
                }
                if interface.is_empty() || interface.len() > 32 {
                    return Err((ErrorCode::InvalidArgument, "invalid interface".to_string()));
                }
                Ok(())
            }
            Self::LaunchdAction { label, .. } if label.is_empty() || label.len() > 512 => {
                Err((ErrorCode::InvalidArgument, "invalid launchd label".to_string()))
            }
            Self::LaunchdInstallPlist { label, plist } => {
                if label.is_empty() || label.len() > 512 || plist.len() > 128 * 1024 {
                    return Err((ErrorCode::InvalidArgument, "invalid launchd plist request".to_string()));
                }
                Ok(())
            }
            Self::LaunchdRemovePlist { label } if label.is_empty() || label.len() > 512 => {
                Err((ErrorCode::InvalidArgument, "invalid launchd label".to_string()))
            }
            Self::ServiceAction { name, .. } if name.is_empty() || name.len() > 512 => {
                Err((ErrorCode::InvalidArgument, "invalid service name".to_string()))
            }
            Self::Unknown { op_id, payload } => Err((
                ErrorCode::UnknownOp,
                format!(
                    "unknown op id {op_id} ({:?}) payload_len={}",
                    op_name(*op_id),
                    payload.len()
                ),
            )),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    BadFrame,
    TooLarge,
    UnsupportedVersion,
    UnknownOp,
    Unauthorized,
    DeadlineExceeded,
    Timeout,
    InvalidArgument,
    Denied,
    Unsupported,
    NotEntitled,
    NotRoot,
    PidMismatch,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub request_id: u64,
    pub op: ResponseOp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ResponseOp {
    Hello { capabilities: HelperCapabilities },
    Capabilities { capabilities: HelperCapabilities },
    CapabilityProbe { capabilities: HelperCapabilities },
    TaskInfo(TaskInfo),
    Threads(Vec<TaskThreadInfo>),
    Memory(MemoryChunk),
    Smc(SmcValue),
    SmcWritten { key: String },
    SmcKeys(Vec<SmcKeyInfo>),
    IoReport(Vec<IoReportChannel>),
    NvmeLogPages(Vec<NvmeLogPage>),
    LaunchdProperties(Vec<KeyValue>),
    LaunchdPlist { path: String },
    Smart(SmartInfo),
    LaunchdJobs(Vec<LaunchdJob>),
    LaunchdAction { action: LaunchdAction, label: String, status: i32 },
    ServiceActionDone { action: ServiceAction, name: String, scope: ServiceScope, status: i32 },
    Endpoint(EndpointStatus),
    Packets { records: Vec<PacketRecord>, truncated: bool },
    Error { code: ErrorCode, message: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub pid: u32,
    pub start_time: u64,
    pub virtual_size: u64,
    pub resident_size: u64,
    pub footprint: u64,
    pub user_time_ns: u64,
    pub system_time_ns: u64,
    pub suspend_count: i32,
    pub thread_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskThreadInfo {
    pub id: u32,
    pub user_time_ns: u64,
    pub system_time_ns: u64,
    pub run_state: i32,
    pub sleep_time: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryChunk {
    pub address: u64,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmcKeyInfo {
    pub key: String,
    pub data_type: String,
    pub data_size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoReportChannel {
    pub group: String,
    pub subgroup: String,
    pub channel: String,
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvmeLogPage {
    pub id: u8,
    pub name: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmcValue {
    pub key: String,
    pub data: Vec<u8>,
    pub data_type: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SmartInfo {
    pub device: String,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub healthy: Option<bool>,
    pub temperature_c: Option<f32>,
    pub percentage_used: Option<u32>,
    pub data_units_read: Option<u64>,
    pub data_units_written: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchdJob {
    pub label: String,
    pub pid: Option<u32>,
    pub status: Option<i32>,
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointStatus {
    pub state: String,
    pub detail: String,
    pub subscribed_events: Vec<u32>,
    pub events: Vec<EsEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EsEvent {
    pub seq: u64,
    pub event_type: u32,
    pub pid: u32,
    pub ppid: u32,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamEvent {
    Endpoint(EsEvent),
    Packet(PacketRecord),
    End { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamChunk {
    pub stream_id: u64,
    pub sequence: u64,
    pub event: StreamEvent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketRecord {
    pub timestamp_us: u64,
    pub caplen: u32,
    pub datalen: u32,
    pub data: Vec<u8>,
}

// ── Envelope, framing and errors ────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub protocol: u16,
    pub request: Request,
}

#[derive(Debug)]
pub enum IpcError {
    Io(io::Error),
    FrameTooLarge { len: usize, max: usize },
    BadFrame(String),
    Codec(String),
    Protocol(String),
    Remote { code: ErrorCode, message: String },
    HelperUnavailable(String),
    HelperNotApproved(String),
    PermissionDenied(String),
    Timeout { operation: String, ms: u32 },
    Busy(String),
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O: {err}"),
            Self::FrameTooLarge { len, max } => write!(f, "frame {len} exceeds {max}"),
            Self::BadFrame(err) => write!(f, "bad frame: {err}"),
            Self::Codec(err) => write!(f, "codec: {err}"),
            Self::Protocol(err) => write!(f, "protocol: {err}"),
            Self::Remote { code, message } => write!(f, "{code:?}: {message}"),
            Self::HelperUnavailable(reason) => write!(f, "helper unavailable: {reason}"),
            Self::HelperNotApproved(reason) => write!(f, "helper requires approval: {reason}"),
            Self::PermissionDenied(reason) => write!(f, "helper permission denied: {reason}"),
            Self::Timeout { operation, ms } => {
                write!(f, "{operation} timed out after {ms} ms")
            }
            Self::Busy(reason) => write!(f, "helper request queue full: {reason}"),
        }
    }
}

impl std::error::Error for IpcError {}

impl From<io::Error> for IpcError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

pub type IpcResult<T> = Result<T, IpcError>;

pub const FRAME_REQUEST: u16 = 1;
pub const FRAME_RESPONSE: u16 = 2;
pub const FRAME_STREAM_CHUNK: u16 = 3;
pub const FRAME_STREAM_END: u16 = 4;
pub const FRAME_STREAM_ERROR: u16 = 5;

/// Frames carry an explicit kind so a peer can extend the protocol with new
/// message kinds and reject unknown kinds without a decoding failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFrame {
    pub kind: u16,
    pub payload: Vec<u8>,
}

pub fn encode_kind_frame<T: Serialize>(kind: u16, value: &T) -> IpcResult<Vec<u8>> {
    let payload = postcard::to_allocvec(value).map_err(|err| IpcError::Codec(err.to_string()))?;
    let wire = WireFrame { kind, payload };
    let body = postcard::to_allocvec(&wire).map_err(|err| IpcError::Codec(err.to_string()))?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            len: body.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

pub fn encode_frame<T: Serialize>(value: &T) -> IpcResult<Vec<u8>> {
    encode_kind_frame(FRAME_REQUEST, value)
}

pub fn read_frame<R: Read>(reader: &mut R, max: usize) -> IpcResult<WireFrame> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(IpcError::BadFrame("zero-length frame".to_string()));
    }
    if len > max {
        return Err(IpcError::FrameTooLarge { len, max });
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    postcard::from_bytes(&body).map_err(|err| IpcError::Codec(err.to_string()))
}

pub fn decode_envelope(body: &[u8]) -> IpcResult<Envelope> {
    postcard::from_bytes(body).map_err(|err| IpcError::Codec(err.to_string()))
}

pub fn write_response<W: Write>(writer: &mut W, response: &Response) -> IpcResult<()> {
    let frame = encode_kind_frame(FRAME_RESPONSE, response)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

// ── Service / peer policy ───────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerCredentials {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<u32>,
    /// Set only by in-memory tests or after a transport verified a code
    /// signing/peer requirement.
    pub trusted: bool,
}

impl PeerCredentials {
    pub fn trusted_test() -> Self {
        Self {
            uid: 0,
            gid: 0,
            pid: Some(std::process::id()),
            trusted: true,
        }
    }

    pub fn untrusted() -> Self {
        Self {
            uid: 501,
            gid: 20,
            pid: Some(1),
            trusted: false,
        }
    }
}

/// The helper side of the protocol. Implementations validate PID/start-time
/// pairs and return typed errors; they never panic on hostile input.
pub trait Service: Send + Sync {
    fn capabilities(&self) -> HelperCapabilities;

    fn authorize(&self, peer: &PeerCredentials) -> Result<(), String> {
        if peer.trusted {
            Ok(())
        } else {
            Err("peer did not satisfy the helper peer policy".to_string())
        }
    }

    fn handle(&self, op: RequestOp, deadline: Instant) -> ResponseOp;

    /// Override for streaming/lifecycle operations that need the request id.
    fn handle_request(&self, request: Request, deadline: Instant) -> ResponseOp {
        self.handle(request.op, deadline)
    }
}

/// Serve one connection until EOF. Returns the number of requests handled.
pub fn serve_connection<S: Read + Write>(
    service: &dyn Service,
    stream: &mut S,
    peer: PeerCredentials,
) -> IpcResult<usize> {
    if let Err(reason) = service.authorize(&peer) {
        let response = Response {
            request_id: 0,
            op: ResponseOp::Error {
                code: ErrorCode::Unauthorized,
                message: reason,
            },
        };
        let _ = write_response(stream, &response);
        return Err(IpcError::Protocol("peer rejected".to_string()));
    }

    let mut handshaken = false;
    let mut handled = 0usize;
    loop {
        let frame = match read_frame(stream, MAX_FRAME_BYTES) {
            Ok(frame) => frame,
            Err(IpcError::Io(err)) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(handled),
            Err(err) => return Err(err),
        };
        if frame.kind != FRAME_REQUEST {
            let response = Response {
                request_id: 0,
                op: ResponseOp::Error {
                    code: ErrorCode::BadFrame,
                    message: format!("unknown frame kind {} (expected request)", frame.kind),
                },
            };
            let _ = write_response(stream, &response);
            continue;
        }
        let envelope = match decode_envelope(&frame.payload) {
            Ok(envelope) => envelope,
            Err(err) => {
                let response = Response {
                    request_id: 0,
                    op: ResponseOp::Error {
                        code: ErrorCode::BadFrame,
                        message: err.to_string(),
                    },
                };
                let _ = write_response(stream, &response);
                continue;
            }
        };

        let request_id = envelope.request.request_id;
        if envelope.protocol != PROTOCOL_VERSION {
            let response = Response {
                request_id,
                op: ResponseOp::Error {
                    code: ErrorCode::UnsupportedVersion,
                    message: format!(
                        "client protocol {} != helper {PROTOCOL_VERSION}",
                        envelope.protocol
                    ),
                },
            };
            write_response(stream, &response)?;
            continue;
        }

        if !handshaken {
            match &envelope.request.op {
                RequestOp::Hello { .. } => handshaken = true,
                _ => {
                    let response = Response {
                        request_id,
                        op: ResponseOp::Error {
                            code: ErrorCode::Unauthorized,
                            message: "handshake required".to_string(),
                        },
                    };
                    write_response(stream, &response)?;
                    continue;
                }
            }
        }

        if envelope.request.deadline_ms == 0 {
            let response = Response {
                request_id,
                op: ResponseOp::Error {
                    code: ErrorCode::DeadlineExceeded,
                    message: "request deadline already expired".to_string(),
                },
            };
            write_response(stream, &response)?;
            continue;
        }

        if let Err((code, message)) = envelope.request.op.validate() {
            let response = Response {
                request_id,
                op: ResponseOp::Error { code, message },
            };
            write_response(stream, &response)?;
            continue;
        }

        let capabilities = service.capabilities();
        if let Some(op) = envelope.request.op.privileged_op() {
            match capabilities.state(op) {
                Some(CapabilityState::Available) => {}
                Some(CapabilityState::Denied { reason }) => {
                    let response = Response {
                        request_id,
                        op: ResponseOp::Error {
                            code: ErrorCode::Denied,
                            message: reason.clone(),
                        },
                    };
                    write_response(stream, &response)?;
                    continue;
                }
                Some(CapabilityState::Unsupported { reason }) => {
                    let response = Response {
                        request_id,
                        op: ResponseOp::Error {
                            code: ErrorCode::Unsupported,
                            message: reason.clone(),
                        },
                    };
                    write_response(stream, &response)?;
                    continue;
                }
                None => {
                    let response = Response {
                        request_id,
                        op: ResponseOp::Error {
                            code: ErrorCode::UnknownOp,
                            message: "operation is not in the helper allowlist".to_string(),
                        },
                    };
                    write_response(stream, &response)?;
                    continue;
                }
            }
        }

        let deadline = Instant::now()
            .checked_add(Duration::from_millis(envelope.request.deadline_ms as u64))
            .unwrap_or_else(Instant::now);
        let op = service.handle_request(envelope.request, deadline);
        let op = if Instant::now() > deadline
            && !matches!(
                op,
                ResponseOp::Error {
                    code: ErrorCode::Timeout | ErrorCode::DeadlineExceeded,
                    ..
                }
            )
        {
            ResponseOp::Error {
                code: ErrorCode::Timeout,
                message: "operation exceeded its deadline".to_string(),
            }
        } else {
            op
        };
        let response = Response {
            request_id,
            op,
        };
        write_response(stream, &response)?;
        handled += 1;
    }
}

// ── Client ──────────────────────────────────────────────────────────────────

/// A framed transport that can apply a per-request read/write deadline.
/// The worker sets this before each request; transports that cannot enforce
/// timeouts still need to accept the call.
pub trait RpcTransport: Read + Write + Send + 'static {
    fn set_timeouts(&mut self, timeout: Option<Duration>) -> io::Result<()>;
}

pub trait HelperClient {
    fn capabilities(&mut self) -> IpcResult<HelperCapabilities>;
    fn call(&mut self, op: RequestOp) -> IpcResult<ResponseOp>;
}

pub struct FramedClient<S: Read + Write> {
    stream: S,
    next_request_id: u64,
    stream_frames: Vec<WireFrame>,
}

impl<S: RpcTransport> FramedClient<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            next_request_id: 1,
            stream_frames: Vec::new(),
        }
    }

    pub fn take_stream_frames(&mut self) -> Vec<WireFrame> {
        std::mem::take(&mut self.stream_frames)
    }

    pub fn handshake(&mut self) -> IpcResult<HelperCapabilities> {
        match self.call(RequestOp::Hello {
            client_version: env!("CARGO_PKG_VERSION").to_string(),
        })? {
            ResponseOp::Hello { capabilities } => Ok(capabilities),
            ResponseOp::Error { code, message } => Err(IpcError::Remote { code, message }),
            other => Err(IpcError::Protocol(format!("unexpected handshake response: {other:?}"))),
        }
    }

    pub fn send(
        &mut self,
        op: RequestOp,
        timeout_ms: u32,
    ) -> IpcResult<ResponseOp> {
        let deadline = if timeout_ms == 0 {
            Duration::ZERO
        } else {
            Duration::from_millis(timeout_ms as u64)
        };
        self.send_with_deadline(op, deadline)
    }

    pub fn send_with_deadline(
        &mut self,
        op: RequestOp,
        deadline: Duration,
    ) -> IpcResult<ResponseOp> {
        if !deadline.is_zero() {
            self.stream.set_timeouts(Some(deadline))?;
        }
        let timeout_ms = deadline.as_millis().min(30_000) as u32;
        let request_id = self.next_request_id;
        let op_id_for_timeout = op.op_id();
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let envelope = Envelope {
            protocol: PROTOCOL_VERSION,
            request: Request {
                request_id,
                deadline_ms: timeout_ms,
                op,
            },
        };
        let frame = encode_frame(&envelope)?;
        self.stream.write_all(&frame)?;
        self.stream.flush()?;
        loop {
            let frame = match read_frame(&mut self.stream, MAX_FRAME_BYTES) {
                Ok(frame) => frame,
                Err(IpcError::Io(error)) if error.kind() == io::ErrorKind::TimedOut => {
                    return Err(IpcError::Timeout {
                        operation: format!("helper op #{}", op_id_for_timeout),
                        ms: timeout_ms,
                    });
                }
                Err(error) => return Err(error),
            };
            match frame.kind {
                FRAME_RESPONSE => {
                    let response: Response = postcard::from_bytes(&frame.payload)
                        .map_err(|err| IpcError::Codec(err.to_string()))?;
                    if response.request_id != request_id {
                        return Err(IpcError::Protocol(format!(
                            "response id {} != request {request_id}",
                            response.request_id
                        )));
                    }
                    return Ok(response.op);
                }
                FRAME_STREAM_CHUNK | FRAME_STREAM_END => {
                    self.stream_frames.push(frame);
                }
                other => {
                    return Err(IpcError::Protocol(format!(
                        "unknown response frame kind {other}"
                    )));
                }
            }
        }
    }
}

impl<S: RpcTransport> HelperClient for FramedClient<S> {
    fn capabilities(&mut self) -> IpcResult<HelperCapabilities> {
        match self.send(RequestOp::Capabilities, CAPABILITY_TIMEOUT_MS)? {
            ResponseOp::Capabilities { capabilities } => Ok(capabilities),
            ResponseOp::Error { code, message } => Err(IpcError::Remote { code, message }),
            other => Err(IpcError::Protocol(format!("unexpected capabilities: {other:?}"))),
        }
    }

    fn call(&mut self, op: RequestOp) -> IpcResult<ResponseOp> {
        let timeout = op.default_timeout_ms();
        self.send(op, timeout)
    }
}

// ── Persistent helper worker ────────────────────────────────────────────────

/// A bounded worker that owns one helper connection. Callers enqueue a request
/// and wait only for their own deadline; they never block a sampler or UI on
/// connect, write, or read.
pub struct HelperWorker<C: RpcTransport> {
    tx: std::sync::mpsc::SyncSender<WorkerJob>,
    capabilities: Arc<Mutex<Option<HelperCapabilities>>>,
    pending: Arc<std::sync::atomic::AtomicUsize>,
    capacity: usize,
    _transport: std::marker::PhantomData<fn() -> C>,
}

struct WorkerJob {
    op: RequestOp,
    deadline: Instant,
    reply: std::sync::mpsc::SyncSender<IpcResult<ResponseOp>>,
}

pub type WorkerConnector<C> = Box<
    dyn FnMut() -> IpcResult<(FramedClient<C>, HelperCapabilities)> + Send + 'static,
>;

impl<C: RpcTransport> HelperWorker<C> {
    pub fn new(queue_capacity: usize, connector: WorkerConnector<C>) -> Self {
        let capacity = queue_capacity.max(1);
        let (tx, rx) = std::sync::mpsc::sync_channel::<WorkerJob>(capacity);
        let capabilities = Arc::new(Mutex::new(None::<HelperCapabilities>));
        let pending = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker_caps = capabilities.clone();
        let worker_pending = pending.clone();
        std::thread::Builder::new()
            .name("uninformer-helper-client".into())
            .spawn(move || worker_loop(rx, connector, worker_caps, worker_pending))
            .expect("spawn helper client worker");
        Self {
            tx,
            capabilities,
            pending,
            capacity,
            _transport: std::marker::PhantomData,
        }
    }

    pub fn call(&self, op: RequestOp, timeout_ms: u32) -> IpcResult<ResponseOp> {
        self.call_with_deadline(op, Duration::from_millis(timeout_ms.max(1) as u64))
    }

    /// Use the operation's bounded default budget (Task/SMART/service aware).
    pub fn call_default(&self, op: RequestOp) -> IpcResult<ResponseOp> {
        let timeout = op.default_timeout_ms();
        self.call(op, timeout)
    }

    pub fn call_with_deadline(&self, op: RequestOp, budget: Duration) -> IpcResult<ResponseOp> {
        let deadline = Instant::now()
            .checked_add(budget)
            .unwrap_or_else(Instant::now);
        let op_id = op.op_id();
        let pending = self
            .pending
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if pending >= self.capacity {
            self.pending
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            return Err(IpcError::Busy("too many in-flight helper requests".to_string()));
        }
        let (reply, response) = std::sync::mpsc::sync_channel(1);
        let job = WorkerJob { op, deadline, reply };
        match self.tx.try_send(job) {
            Ok(()) => {}
            Err(std::sync::mpsc::TrySendError::Full(_)) => {
                self.pending
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                return Err(IpcError::Busy("request queue is full".to_string()));
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                self.pending
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                return Err(IpcError::HelperUnavailable(
                    "helper client worker stopped".to_string(),
                ));
            }
        }
        match response.recv_timeout(budget) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(IpcError::Timeout {
                operation: format!("helper request #{op_id}"),
                ms: budget.as_millis().clamp(1, u32::MAX as u128) as u32,
            }),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(IpcError::HelperUnavailable(
                "helper client worker dropped the request".to_string(),
            )),
        }
    }

    /// Last capabilities fetched by the worker. Never performs I/O.
    pub fn capabilities(&self) -> Option<HelperCapabilities> {
        self.capabilities.lock().unwrap().clone()
    }

    /// Ask the persistent connection for fresh capabilities.
    pub fn refresh_capabilities(
        &self,
        timeout_ms: u32,
    ) -> IpcResult<HelperCapabilities> {
        match self.call(RequestOp::Capabilities, timeout_ms)? {
            ResponseOp::Capabilities { capabilities }
            | ResponseOp::CapabilityProbe { capabilities }
            | ResponseOp::Hello { capabilities } => Ok(capabilities),
            ResponseOp::Error { code, message } => Err(IpcError::Remote { code, message }),
            other => Err(IpcError::Protocol(format!(
                "unexpected capabilities response: {other:?}"
            ))),
        }
    }
}

fn worker_loop<C: RpcTransport>(
    rx: std::sync::mpsc::Receiver<WorkerJob>,
    mut connector: WorkerConnector<C>,
    capabilities: Arc<Mutex<Option<HelperCapabilities>>>,
    pending: Arc<std::sync::atomic::AtomicUsize>,
) {
    let mut client: Option<FramedClient<C>> = None;
    let mut backoff = Duration::from_millis(100);
    let mut retry_at: Option<Instant> = None;
    while let Ok(job) = rx.recv() {
        if Instant::now() >= job.deadline {
            let _ = job.reply.send(Err(IpcError::Timeout {
                operation: format!("helper request #{}", job.op.op_id()),
                ms: 0,
            }));
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            continue;
        }
        if let Some(at) = retry_at {
            let now = Instant::now();
            if now < at {
                std::thread::sleep(at - now);
            }
        }
        if client.is_none() {
            match connector() {
                Ok((connected, caps)) => {
                    *capabilities.lock().unwrap() = Some(caps);
                    client = Some(connected);
                    backoff = Duration::from_millis(100);
                    retry_at = None;
                }
                Err(error) => {
                    let _ = job.reply.send(Err(error));
                    pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    retry_at = Some(Instant::now() + backoff);
                    backoff = (backoff * 2).min(Duration::from_secs(2));
                    continue;
                }
            }
        }
        let remaining = job.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = job.reply.send(Err(IpcError::Timeout {
                operation: format!("helper request #{}", job.op.op_id()),
                ms: 0,
            }));
            pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            continue;
        }
        let op_id = job.op.op_id();
        let result = client
            .as_mut()
            .expect("worker client initialized")
            .send_with_deadline(job.op, remaining);
        if let Ok(ResponseOp::Capabilities { capabilities: caps })
        | Ok(ResponseOp::CapabilityProbe { capabilities: caps })
        | Ok(ResponseOp::Hello { capabilities: caps }) = &result
        {
            *capabilities.lock().unwrap() = Some(caps.clone());
        }
        let reconnect = result.is_err();
        let _ = job.reply.send(result);
        pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if reconnect {
            client = None;
            retry_at = Some(Instant::now() + backoff);
            backoff = (backoff * 2).min(Duration::from_secs(2));
            eprintln!("uninformer-helper: connection lost on op {op_id}; retrying in {backoff:?}");
        } else {
            backoff = Duration::from_millis(100);
        }
    }
}

// ── In-memory transport ────────────────────────────────────────────────────

#[derive(Clone)]
pub struct MemoryEndpoint {
    incoming: Arc<Mutex<VecDeque<u8>>>,
    outgoing: Arc<Mutex<VecDeque<u8>>>,
    closed: Arc<(Mutex<bool>, Condvar)>,
    read_timeout: Arc<Mutex<Option<Duration>>>,
}

impl Drop for MemoryEndpoint {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.closed;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
}

impl Read for MemoryEndpoint {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (lock, cvar) = &*self.closed;
        loop {
            {
                let mut queue = self.incoming.lock().unwrap();
                if !queue.is_empty() {
                    let len = buf.len().min(queue.len());
                    for slot in buf.iter_mut().take(len) {
                        *slot = queue.pop_front().unwrap();
                    }
                    return Ok(len);
                }
                if *lock.lock().unwrap() {
                    return Ok(0);
                }
            }
            let mut closed = lock.lock().unwrap();
            while !*closed && self.incoming.lock().unwrap().is_empty() {
                let timeout = *self.read_timeout.lock().unwrap();
                if let Some(timeout) = timeout {
                    let (next, result) = cvar.wait_timeout(closed, timeout).unwrap();
                    closed = next;
                    if result.timed_out() && self.incoming.lock().unwrap().is_empty() {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "memory read timed out"));
                    }
                } else {
                    closed = cvar.wait(closed).unwrap();
                }
            }
        }
    }
}

impl Write for MemoryEndpoint {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.outgoing.lock().unwrap().extend(buf);
        let (_, cvar) = &*self.closed;
        cvar.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl RpcTransport for MemoryEndpoint {
    fn set_timeouts(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        *self.read_timeout.lock().unwrap() = timeout;
        Ok(())
    }
}

/// Two endpoints connected to each other. EOF is not synthesized; tests end
/// by dropping the client.
pub fn memory_pair() -> (MemoryEndpoint, MemoryEndpoint) {
    let a_to_b = Arc::new(Mutex::new(VecDeque::new()));
    let b_to_a = Arc::new(Mutex::new(VecDeque::new()));
    let closed = Arc::new((Mutex::new(false), Condvar::new()));
    let a = MemoryEndpoint {
        incoming: b_to_a.clone(),
        outgoing: a_to_b.clone(),
        closed: closed.clone(),
        read_timeout: Arc::new(Mutex::new(None)),
    };
    let b = MemoryEndpoint {
        incoming: a_to_b,
        outgoing: b_to_a,
        closed,
        read_timeout: Arc::new(Mutex::new(None)),
    };
    (a, b)
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) struct EchoService {
        caps: HelperCapabilities,
        reject: bool,
        delay: Duration,
    }

    impl EchoService {
        pub(super) fn new() -> Self {
            Self {
                caps: HelperCapabilities {
                    protocol: PROTOCOL_VERSION,
                    helper_version: "test".to_string(),
                    root: true,
                    endpoint_security_entitled: false,
                    ops: vec![
                        OpCapability {
                            op: PrivilegedOp::TaskPort,
                            state: CapabilityState::Available,
                            sources: Vec::new(),
                            detail: "test".to_string(),
                        },
                        OpCapability {
                            op: PrivilegedOp::SmartRead,
                            state: CapabilityState::Unsupported {
                                reason: "no SMART device".to_string(),
                            },
                            sources: Vec::new(),
                            detail: "test".to_string(),
                        },
                    ],
                    notes: Vec::new(),
                },
                reject: false,
                delay: Duration::ZERO,
            }
        }

        pub(super) fn with_delay(delay: Duration) -> Self {
            let mut service = Self::new();
            service.delay = delay;
            service
        }
    }

    impl Service for EchoService {
        fn capabilities(&self) -> HelperCapabilities {
            self.caps.clone()
        }

        fn authorize(&self, peer: &PeerCredentials) -> Result<(), String> {
            if self.reject {
                Err("mock rejection".to_string())
            } else if peer.trusted {
                Ok(())
            } else {
                Err("untrusted".to_string())
            }
        }

        fn handle(&self, op: RequestOp, _deadline: Instant) -> ResponseOp {
            if matches!(op, RequestOp::TaskPort { .. }) && !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            match op {
                RequestOp::Hello { .. } => ResponseOp::Hello {
                    capabilities: self.caps.clone(),
                },
                RequestOp::Capabilities => ResponseOp::Capabilities {
                    capabilities: self.caps.clone(),
                },
                RequestOp::TaskPort { pid, start_time } => ResponseOp::TaskInfo(TaskInfo {
                    pid,
                    start_time,
                    virtual_size: 1,
                    resident_size: 1,
                    footprint: 1,
                    user_time_ns: 1,
                    system_time_ns: 1,
                    suspend_count: 0,
                    thread_count: 1,
                }),
                _ => ResponseOp::Error {
                    code: ErrorCode::Unsupported,
                    message: "echo".to_string(),
                },
            }
        }
    }

    #[test]
    fn round_trip_request_response() {
        let (client_stream, mut server_stream) = memory_pair();
        let service = Arc::new(EchoService::new());
        let server = {
            let service = service.clone();
            std::thread::spawn(move || {
                serve_connection(service.as_ref(), &mut server_stream, PeerCredentials::trusted_test())
            })
        };
        let mut client = FramedClient::new(client_stream);
        let caps = client.handshake().unwrap();
        assert_eq!(caps.protocol, PROTOCOL_VERSION);
        let response = client
            .send(
                RequestOp::TaskPort {
                    pid: 42,
                    start_time: 7,
                },
                DEFAULT_TIMEOUT_MS,
            )
            .unwrap();
        match response {
            ResponseOp::TaskInfo(info) => {
                assert_eq!(info.pid, 42);
                assert_eq!(info.start_time, 7);
            }
            other => panic!("unexpected {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }

    #[test]
    fn frame_limit_is_enforced() {
        let oversized = vec![0u8; MAX_FRAME_BYTES + 1];
        let err = encode_frame(&oversized).unwrap_err();
        assert!(matches!(err, IpcError::FrameTooLarge { .. }));
    }

    #[test]
    fn unknown_op_or_bad_frame_returns_error() {
        let (client_stream, mut server_stream) = memory_pair();
        let service = EchoService::new();
        let server = std::thread::spawn(move || {
            serve_connection(&service, &mut server_stream, PeerCredentials::trusted_test())
        });
        let mut client = client_stream;
        // A valid frame with a postcard body that is not an Envelope.
        let bad = encode_frame(&vec![0xffu8; 16]).unwrap();
        client.write_all(&bad).unwrap();
        let frame = read_frame(&mut client, MAX_FRAME_BYTES).unwrap();
        let response: Response = postcard::from_bytes(&frame.payload).unwrap();
        match response.op {
            ResponseOp::Error { code, .. } => assert_eq!(code, ErrorCode::BadFrame),
            other => panic!("unexpected {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }

    #[test]
    fn expired_deadline_is_rejected() {
        let (client_stream, mut server_stream) = memory_pair();
        let service = EchoService::new();
        let server = std::thread::spawn(move || {
            serve_connection(&service, &mut server_stream, PeerCredentials::trusted_test())
        });
        let mut client = FramedClient::new(client_stream);
        client.handshake().unwrap();
        let response = client
            .send(RequestOp::Capabilities, 0)
            .unwrap();
        match response {
            ResponseOp::Error { code, .. } => assert_eq!(code, ErrorCode::DeadlineExceeded),
            other => panic!("unexpected {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }

    #[test]
    fn peer_rejection_is_typed() {
        let (client_stream, mut server_stream) = memory_pair();
        let mut service = EchoService::new();
        service.reject = true;
        let server = std::thread::spawn(move || {
            serve_connection(&service, &mut server_stream, PeerCredentials::untrusted())
        });
        let mut client = FramedClient::new(client_stream);
        let caps = client.handshake();
        assert!(caps.is_err());
        let _ = server.join().unwrap();
    }


    #[test]
    fn unknown_frame_kind_is_rejected() {
        let (client_stream, mut server_stream) = memory_pair();
        let service = EchoService::new();
        let server = std::thread::spawn(move || {
            serve_connection(&service, &mut server_stream, PeerCredentials::trusted_test())
        });
        let mut client = client_stream;
        let bad = encode_kind_frame(99, &()).unwrap();
        client.write_all(&bad).unwrap();
        let frame = read_frame(&mut client, MAX_FRAME_BYTES).unwrap();
        let response: Response = postcard::from_bytes(&frame.payload).unwrap();
        match response.op {
            ResponseOp::Error { code, .. } => assert_eq!(code, ErrorCode::BadFrame),
            other => panic!("unexpected {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }

    #[test]
    fn unknown_op_is_rejected_by_allowlist() {
        let (client_stream, mut server_stream) = memory_pair();
        let service = EchoService::new();
        let server = std::thread::spawn(move || {
            serve_connection(&service, &mut server_stream, PeerCredentials::trusted_test())
        });
        let mut client = FramedClient::new(client_stream);
        client.handshake().unwrap();
        let response = client
            .send(
                RequestOp::Unknown {
                    op_id: 999,
                    payload: vec![1, 2, 3],
                },
                DEFAULT_TIMEOUT_MS,
            )
            .unwrap();
        match response {
            ResponseOp::Error { code, .. } => assert_eq!(code, ErrorCode::UnknownOp),
            other => panic!("unexpected {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }

    #[test]
    fn capability_denial_short_circuits() {
        let (client_stream, mut server_stream) = memory_pair();
        let service = EchoService::new();
        let server = std::thread::spawn(move || {
            serve_connection(&service, &mut server_stream, PeerCredentials::trusted_test())
        });
        let mut client = FramedClient::new(client_stream);
        client.handshake().unwrap();
        let response = client
            .send(RequestOp::SmartRead { device: "disk0".to_string() }, DEFAULT_TIMEOUT_MS)
            .unwrap();
        match response {
            ResponseOp::Error { code, message } => {
                assert_eq!(code, ErrorCode::Unsupported);
                assert_eq!(message, "no SMART device");
            }
            other => panic!("unexpected {other:?}"),
        }
        drop(client);
        let _ = server.join().unwrap();
    }
}

// ── Default helper client ──────────────────────────────────────────────────

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(target_os = "macos")]
pub mod macos_xpc;
#[cfg(target_os = "linux")]
pub mod linux_uds;

#[cfg(target_os = "macos")]
pub type DefaultTransport = macos_xpc::XpcTransport;
#[cfg(target_os = "linux")]
pub type DefaultTransport = linux_uds::UnixTransport;

pub type DefaultClient = FramedClient<DefaultTransport>;
pub type DefaultWorker = HelperWorker<DefaultTransport>;

impl HelperWorker<DefaultTransport> {
    /// Create the process-wide-style persistent worker. The connector is
    /// called lazily on first use and again after any transport failure.
    pub fn connect_default(queue_capacity: usize) -> IpcResult<Self> {
        Ok(Self::new(
            queue_capacity,
            Box::new(|| connect_default_with_capabilities()),
        ))
    }
}

/// Connect to the installed helper, complete the Hello handshake and fetch
/// capabilities. The returned client already completed the use-only handshake.
pub fn connect_default_with_capabilities(
) -> IpcResult<(DefaultClient, HelperCapabilities)> {
    let transport = DefaultTransport::connect(DEFAULT_CONNECT_TIMEOUT)?;
    let mut client = FramedClient::new(transport);
    let capabilities = map_handshake(client.handshake())?;
    Ok((client, capabilities))
}

/// Connect to the installed helper and complete the Hello handshake.
pub fn connect_default() -> IpcResult<DefaultClient> {
    connect_default_with_capabilities().map(|(client, _)| client)
}

fn map_handshake(result: IpcResult<HelperCapabilities>) -> IpcResult<HelperCapabilities> {
    match result {
        Ok(capabilities) => Ok(capabilities),
        Err(IpcError::Io(error)) if error.kind() == io::ErrorKind::TimedOut => {
            Err(IpcError::Timeout {
                operation: "helper handshake".to_string(),
                ms: DEFAULT_CONNECT_TIMEOUT.as_millis() as u32,
            })
        }
        Err(IpcError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied => {
            Err(IpcError::PermissionDenied(error.to_string()))
        }
        Err(IpcError::Io(error)) => {
            let text = error.to_string();
            let lower = text.to_ascii_lowercase();
            if lower.contains("approval") || lower.contains("not approved") {
                Err(IpcError::HelperNotApproved(text))
            } else if lower.contains("permission") || lower.contains("denied") {
                Err(IpcError::PermissionDenied(text))
            } else if lower.contains("connection invalid")
                || lower.contains("connection interrupted")
            {
                Err(IpcError::HelperUnavailable(
                    "helper service is not installed or not running".to_string(),
                ))
            } else {
                Err(IpcError::HelperUnavailable(text))
            }
        }
        Err(IpcError::Remote { code, message })
            if matches!(
                code,
                ErrorCode::Unauthorized
                    | ErrorCode::Denied
                    | ErrorCode::NotEntitled
                    | ErrorCode::NotRoot
            ) =>
        {
            Err(IpcError::PermissionDenied(message))
        }
        Err(other) => Err(other),
    }
}

#[cfg(test)]
mod default_client_tests {
    use super::*;

    #[test]
    fn capability_payload_round_trips() {
        let capabilities = HelperCapabilities::unavailable("helper not installed");
        let bytes = postcard::to_allocvec(&capabilities).unwrap();
        let decoded: HelperCapabilities = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.protocol, PROTOCOL_VERSION);
        assert_eq!(decoded.notes, capabilities.notes);
        assert_eq!(decoded.state(PrivilegedOp::SmcRead), capabilities.state(PrivilegedOp::SmcRead));
    }

    #[test]
    #[ignore = "requires the installed helper state to be inspected on this host"]
    fn live_connect_default_reports_capabilities_or_typed_error() {
        match connect_default_with_capabilities() {
            Ok((_client, capabilities)) => {
                println!(
                    "capabilities protocol={} helper={} root={} ops={}",
                    capabilities.protocol,
                    capabilities.helper_version,
                    capabilities.root,
                    capabilities.ops.len()
                );
            }
            Err(error) => println!("typed connect error: {error}"),
        }
    }

    #[test]
    fn missing_helper_maps_to_typed_error() {
        match connect_default() {
            Ok(_) => {}
            Err(IpcError::HelperUnavailable(_))
            | Err(IpcError::HelperNotApproved(_))
            | Err(IpcError::PermissionDenied(_))
            | Err(IpcError::Timeout { .. }) => {}
            Err(other) => panic!("unexpected typed error: {other}"),
        }
    }
}

#[cfg(test)]
mod worker_tests {
    use super::tests::EchoService;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn worker_with_delay(
        attempts: Arc<AtomicUsize>,
        first_fails: bool,
        delay: Duration,
    ) -> HelperWorker<MemoryEndpoint> {
        let service = Arc::new(EchoService::with_delay(delay));
        HelperWorker::new(
            1,
            Box::new(move || {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if first_fails && attempt == 0 {
                    return Err(IpcError::HelperUnavailable("first attempt fails".to_string()));
                }
                let (client_stream, mut server_stream) = memory_pair();
                let server_service = service.clone();
                std::thread::spawn(move || {
                    let _ = serve_connection(
                        server_service.as_ref(),
                        &mut server_stream,
                        PeerCredentials::trusted_test(),
                    );
                });
                let mut client = FramedClient::new(client_stream);
                let caps = client.handshake().unwrap();
                Ok((client, caps))
            }),
        )
    }

    #[test]
    fn persistent_worker_returns_busy_instead_of_blocking_callers() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker = Arc::new(worker_with_delay(attempts, false, Duration::from_millis(400)));
        let first = {
            let worker = worker.clone();
            std::thread::spawn(move || {
                worker.call(RequestOp::TaskPort { pid: 1, start_time: 1 }, TASK_TIMEOUT_MS)
            })
        };
        std::thread::sleep(Duration::from_millis(80));
        let second = worker.call(RequestOp::TaskPort { pid: 2, start_time: 2 }, TASK_TIMEOUT_MS);
        assert!(matches!(second, Err(IpcError::Busy(_))));
        assert!(first.join().unwrap().is_ok());
    }

    #[test]
    fn persistent_worker_enforces_deadline_and_surfaces_timeout() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker = worker_with_delay(attempts, false, Duration::from_millis(500));
        let started = Instant::now();
        let result = worker.call(RequestOp::TaskPort { pid: 1, start_time: 1 }, 80);
        assert!(matches!(result, Err(IpcError::Timeout { .. })));
        assert!(started.elapsed() < Duration::from_millis(400));
    }

    #[test]
    fn persistent_worker_reconnects_after_connection_failure() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker = worker_with_delay(attempts.clone(), true, Duration::ZERO);
        assert!(worker
            .call(RequestOp::TaskPort { pid: 1, start_time: 1 }, 500)
            .is_err());
        std::thread::sleep(Duration::from_millis(150));
        let second = worker.call(RequestOp::TaskPort { pid: 2, start_time: 2 }, 1_000);
        assert!(second.is_ok(), "expected reconnect, got {second:?}");
        assert!(attempts.load(Ordering::SeqCst) >= 2);
        assert!(worker.capabilities().is_some());
    }

    #[test]
    fn persistent_worker_caches_and_refreshes_capabilities() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker = worker_with_delay(attempts, false, Duration::ZERO);
        assert!(worker.capabilities().is_none());
        let _ = worker.call(RequestOp::TaskPort { pid: 1, start_time: 1 }, 1_000);
        assert!(worker.capabilities().is_some());
        let caps = worker.refresh_capabilities(1_000).unwrap();
        assert_eq!(caps.protocol, PROTOCOL_VERSION);
    }

    #[test]
    fn service_action_is_typed_and_bounded() {
        let op = RequestOp::ServiceAction {
            action: ServiceAction::Restart,
            name: "sshd.service".to_string(),
            scope: ServiceScope::System,
        };
        assert_eq!(op.op_id(), 45);
        assert_eq!(op.privileged_op(), Some(PrivilegedOp::LaunchdSystem));
        assert_eq!(op.default_timeout_ms(), SERVICE_ACTION_TIMEOUT_MS);
        assert!(op.validate().is_ok());
        let err = RequestOp::ServiceAction {
            action: ServiceAction::Start,
            name: String::new(),
            scope: ServiceScope::User,
        }
        .validate()
        .unwrap_err();
        assert_eq!(err.0, ErrorCode::InvalidArgument);
    }
}
