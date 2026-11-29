//! Privileged helper: XPC on macOS, Unix-domain socket on Linux.
//!
//! The binary is the same executable as the app and is entered with
//! `--helper` (or `--uninformer-helper` for the launchd plist). It never
//! initializes GPUI/AppKit windows.

mod audit;
mod ops;
mod service;
mod transport;

use uninformer_ipc::HelperCapabilities;

pub use service::Helper;

pub const HELPER_LABEL: &str = "com.unixinformer.helper";
pub const HELPER_PLIST: &str = "com.unixinformer.helper.plist";

pub fn helper_capabilities() -> HelperCapabilities {
    uninformer_ipc::Service::capabilities(&Helper::new())
}

pub fn run() -> i32 {
    let helper = std::sync::Arc::new(Helper::new());
    let uid = unsafe { libc::geteuid() };
    helper.audit().log(uid, Some(std::process::id()), "helper starting");
    if uid != 0 {
        helper
            .audit()
            .log(uid, Some(std::process::id()), "warning: not running as root");
    }

    let result = transport::run(helper);
    if let Err(err) = result {
        eprintln!("uninformer-helper: {err}");
        return 1;
    }
    0
}

#[cfg(target_os = "macos")]
pub use transport::smappservice::{install_helper, status_helper, uninstall_helper};

#[cfg(not(target_os = "macos"))]
pub fn install_helper() -> Result<String, String> {
    Err("SMAppService is macOS-only".to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn uninstall_helper() -> Result<String, String> {
    Err("SMAppService is macOS-only".to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn status_helper() -> Result<String, String> {
    Err("SMAppService is macOS-only".to_string())
}
