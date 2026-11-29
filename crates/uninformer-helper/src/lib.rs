//! Privileged helper entry point.
//!
//! This slice intentionally keeps the helper's privilege surface closed: the
//! daemon mode reports that it is not installed rather than pretending to
//! provide task ports, SMART or capture. The UI remains fully user-level.

use uninformer_ipc::HelperCapabilities;

pub fn helper_capabilities() -> HelperCapabilities {
    HelperCapabilities::unavailable()
}

pub fn run() -> i32 {
    let caps = helper_capabilities();
    eprintln!(
        "uninformer helper: protocol {}; {}",
        caps.protocol,
        caps.unavailable_reason
            .unwrap_or_else(|| "no privileged operations available".to_string())
    );
    0
}
