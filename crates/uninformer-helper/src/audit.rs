use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;

pub struct AuditLog {
    file: Option<Mutex<File>>,
}

impl AuditLog {
    pub fn initialize() -> Self {
        let path = std::env::var_os("UNINFORMER_HELPER_LOG")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/var/log/uninformer-helper.log"));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o640)
            .open(&path)
            .ok()
            .map(Mutex::new);
        if file.is_none() {
            eprintln!(
                "uninformer-helper: audit log {} unavailable; using stderr",
                path.display()
            );
        }
        Self { file }
    }

    pub fn log(&self, uid: u32, pid: Option<u32>, message: &str) {
        let line = format!(
            "{} uid={uid} pid={} {message}\n",
            timestamp(),
            pid.map_or_else(|| "-".to_string(), |pid| pid.to_string())
        );
        if let Some(file) = &self.file {
            if let Ok(mut file) = file.lock() {
                let _ = file.write_all(line.as_bytes());
                let _ = file.flush();
                return;
            }
        }
        eprint!("{line}");
    }
}

fn timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}", now.as_secs(), now.subsec_millis())
}
