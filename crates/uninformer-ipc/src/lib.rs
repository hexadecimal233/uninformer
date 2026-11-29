//! Privileged-helper wire protocol. The full XPC/UDS transport is not needed
//! for the user-level monitoring slice; the versioned capability surface is
//! defined here so the helper and UI agree on what is unavailable.

pub const PROTOCOL_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivilegedOp {
    TaskPort,
    ReadTaskMemory,
    SmcRead,
    SmartRead,
    PacketCapture,
    EndpointSecurity,
    LaunchdSystem,
}

#[derive(Clone, Debug, Default)]
pub struct HelperCapabilities {
    pub protocol: u16,
    pub helper_version: String,
    pub available: Vec<PrivilegedOp>,
    pub unavailable_reason: Option<String>,
}

impl HelperCapabilities {
    pub fn unavailable() -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            helper_version: String::new(),
            available: Vec::new(),
            unavailable_reason: Some("Privileged helper is not installed".to_string()),
        }
    }
}
