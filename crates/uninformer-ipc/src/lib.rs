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

pub const PROTOCOL_VERSION: u16 = 2;
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_MEMORY_READ: u32 = 16 * 1024 * 1024;
pub const MAX_PACKET_RECORDS: u32 = 4096;
pub const DEFAULT_TIMEOUT_MS: u32 = 30_000;

// ── Capability model ────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
pub struct OpCapability {
    pub op: PrivilegedOp,
    pub state: CapabilityState,
    pub detail: String,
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
