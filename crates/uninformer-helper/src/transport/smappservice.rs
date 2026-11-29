//! SMAppService registration for the bundled LaunchDaemon.
//!
//! The LaunchDaemon plist lives at `Contents/Library/LaunchDaemons/` inside
//! the app bundle. There is no approval bypass: registration can return
//! `RequiresApproval` and the status is reported verbatim.

use objc2_foundation::NSString;
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::HELPER_PLIST;

pub fn status_helper() -> Result<String, String> {
    let service = daemon_service();
    Ok(status_name(unsafe { service.status() }).to_string())
}

pub fn install_helper() -> Result<String, String> {
    let service = daemon_service();
    let error = unsafe { service.registerAndReturnError() }.err();
    let status = status_name(unsafe { service.status() }).to_string();
    match error {
        Some(error) => Ok(format!(
            "{status} (register error: {})",
            error.localizedDescription()
        )),
        None => Ok(status),
    }
}

pub fn uninstall_helper() -> Result<String, String> {
    let service = daemon_service();
    let error = unsafe { service.unregisterAndReturnError() }.err();
    let status = status_name(unsafe { service.status() }).to_string();
    match error {
        Some(error) => Ok(format!(
            "{status} (unregister error: {})",
            error.localizedDescription()
        )),
        None => Ok(status),
    }
}

fn daemon_service() -> objc2::rc::Retained<SMAppService> {
    // SMAppService resolves the plist relative to the running app bundle.
    unsafe { SMAppService::daemonServiceWithPlistName(&NSString::from_str(HELPER_PLIST)) }
}

fn status_name(status: SMAppServiceStatus) -> &'static str {
    if status == SMAppServiceStatus::Enabled {
        "Enabled"
    } else if status == SMAppServiceStatus::RequiresApproval {
        "RequiresApproval"
    } else if status == SMAppServiceStatus::NotFound {
        "NotFound"
    } else {
        "NotRegistered"
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn status_query_is_non_destructive() {
        let status = super::status_helper();
        println!("smappservice status: {status:?}");
        assert!(status.is_ok(), "status query should return a typed status");
    }
}
