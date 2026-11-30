use std::sync::Arc;

use crate::service::Helper;

#[cfg(target_os = "macos")]
pub mod smappservice;
#[cfg(target_os = "macos")]
pub mod xpc;

#[cfg(target_os = "linux")]
pub mod uds;

pub fn run(helper: Arc<Helper>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        xpc::run(helper)
    }
    #[cfg(target_os = "linux")]
    {
        uds::run(helper)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = helper;
        Err("unsupported platform".to_string())
    }
}

#[cfg(target_os = "linux")]
pub mod linux_install;
