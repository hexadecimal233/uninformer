//! Privileged helper: XPC on macOS, Unix-domain socket on Linux.
//!
//! The binary is the same executable as the app and is entered with
//! `--helper` (or `--uninformer-helper` for the launchd plist). It never
//! initializes GPUI/AppKit windows.

mod audit;
mod ops;
#[cfg(target_os = "macos")]
#[path = "service_macos.rs"]
mod service;
#[cfg(target_os = "linux")]
#[path = "service_linux.rs"]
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
    helper
        .audit()
        .log(uid, Some(std::process::id()), "helper starting");
    if uid != 0 {
        helper.audit().log(
            uid,
            Some(std::process::id()),
            "warning: not running as root",
        );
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

#[cfg(target_os = "linux")]
pub use transport::linux_install::{install_helper, status_helper, uninstall_helper};

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn install_helper() -> Result<String, String> {
    Err("no helper installer for this platform".to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn uninstall_helper() -> Result<String, String> {
    Err("no helper installer for this platform".to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn status_helper() -> Result<String, String> {
    Err("no helper installer for this platform".to_string())
}

/// Small, UI-consumable administrative surface around the platform installers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperState {
    Installed,
    RequiresApproval,
    NotInstalled,
    Unknown(String),
}

pub struct HelperAdmin;

impl HelperAdmin {
    pub fn status() -> Result<HelperState, String> {
        status_helper().map(|status| classify_status(&status))
    }

    pub fn install() -> Result<String, String> {
        install_helper()
    }

    pub fn uninstall() -> Result<String, String> {
        uninstall_helper()
    }
}

fn classify_status(status: &str) -> HelperState {
    let lower = status.to_ascii_lowercase();
    if lower.contains("requiresapproval") || lower.contains("requires approval") {
        HelperState::RequiresApproval
    } else if lower == "enabled"
        || lower.contains(": active/")
        || lower.contains(": inactive/")
        || lower.contains("installed uninformer-helper")
    {
        HelperState::Installed
    } else if lower.contains("not installed")
        || lower == "notregistered"
        || lower == "notfound"
    {
        HelperState::NotInstalled
    } else {
        HelperState::Unknown(status.to_string())
    }
}

#[cfg(test)]
mod admin_tests {
    use super::{classify_status, HelperState};

    #[test]
    fn classifies_platform_status_strings() {
        assert_eq!(classify_status("Enabled"), HelperState::Installed);
        assert_eq!(
            classify_status("RequiresApproval"),
            HelperState::RequiresApproval
        );
        assert_eq!(classify_status("NotFound"), HelperState::NotInstalled);
        assert_eq!(
            classify_status("uninformer-helper.service: active/running (/x)"),
            HelperState::Installed
        );
        assert_eq!(
            classify_status("not installed (/etc/systemd/system/uninformer-helper.service)"),
            HelperState::NotInstalled
        );
        assert!(matches!(
            classify_status("something new"),
            HelperState::Unknown(_)
        ));
    }
}
