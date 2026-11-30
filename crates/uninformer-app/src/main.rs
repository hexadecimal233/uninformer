use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use uninformer_platform::Platform;
mod helper;

use uninformer_sampler::start;

struct InstanceGuard {
    _file: File,
}

impl InstanceGuard {
    fn acquire() -> Option<Self> {
        let path = lock_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .ok()?;
        let fd = std::os::unix::io::AsRawFd::as_raw_fd(&file);
        let result = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            Some(Self { _file: file })
        } else {
            None
        }
    }
}

fn lock_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join("Library/Application Support/io.uninformer/instance.lock")
}

fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--helper") | Some("--uninformer-helper") => {
            use std::io::Write as _;
            let code = uninformer_helper::run();
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            unsafe { libc::_exit(code) };
        }
        Some("--install-helper") => {
            match uninformer_helper::install_helper() {
                Ok(status) => println!("helper registration: {status}"),
                Err(err) => eprintln!("helper registration failed: {err}"),
            }
            return Ok(());
        }
        Some("--uninstall-helper") => {
            match uninformer_helper::uninstall_helper() {
                Ok(status) => println!("helper unregistration: {status}"),
                Err(err) => eprintln!("helper unregistration failed: {err}"),
            }
            return Ok(());
        }
        Some("--helper-status") => {
            match uninformer_helper::status_helper() {
                Ok(status) => println!("helper status: {status}"),
                Err(err) => eprintln!("helper status failed: {err}"),
            }
            return Ok(());
        }
        _ => {}
    }

    let Some(_instance) = InstanceGuard::acquire() else {
        eprintln!("uninformer: another instance is already running");
        return Ok(());
    };

    #[cfg(target_os = "macos")]
    let platform: Box<dyn Platform> = Box::new(uninformer_platform_macos::MacPlatform::new());
    #[cfg(target_os = "linux")]
    let platform: Box<dyn Platform> = Box::new(uninformer_platform_linux::LinuxPlatform::new());

    let sampler = start(platform);
    let helper_actions = helper::spawn(sampler.stores.clone());
    uninformer_ui::set_helper_actions(helper_actions);
    // The landing surface is the process list. Wait briefly for the first
    // process snapshot so the table is born with real rows rather than an
    // empty placeholder that later has to be replaced.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while sampler.stores.processes.load().generation == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    uninformer_ui::run(sampler)
}
