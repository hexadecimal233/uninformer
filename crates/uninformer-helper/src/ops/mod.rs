#[cfg(target_os = "macos")]
pub mod bpf;
#[cfg(target_os = "macos")]
pub mod endpoint;
#[cfg(target_os = "macos")]
pub mod ioreport;
#[cfg(target_os = "macos")]
pub mod launchd;
#[cfg(target_os = "macos")]
pub mod smart;
#[cfg(target_os = "linux")]
pub mod systemd;
#[cfg(target_os = "macos")]
pub mod smc;
#[cfg(target_os = "macos")]
pub mod task;

#[cfg(target_os = "linux")]
pub mod linux;
#[allow(dead_code)]
pub mod linux_commands;

use uninformer_ipc::ErrorCode;

#[derive(Debug)]
pub struct OpError {
    pub code: ErrorCode,
    pub message: String,
}

impl OpError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn denied(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Denied, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unsupported, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    #[cfg(target_os = "macos")]
    pub fn from_string(message: String) -> Self {
        if message.contains("NotPrivileged")
            || message.contains("root")
            || message.contains("Yama")
            || message.contains("ptrace")
            || message.contains("user-domain")
            || message.contains("authentication")
            || message.contains("not authorized")
        {
            Self::denied(message)
        } else if message.contains("not present")
            || message.contains("unsupported")
            || message.contains("no IONVMe")
        {
            Self::unsupported(message)
        } else {
            Self::internal(message)
        }
    }
}
