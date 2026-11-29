pub mod bpf;
pub mod endpoint;
pub mod launchd;
pub mod ioreport;
pub mod smart;
pub mod smc;
pub mod task;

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

    pub fn from_string(message: String) -> Self {
        if message.contains("NotPrivileged") || message.contains("root") {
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
