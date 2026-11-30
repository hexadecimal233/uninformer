use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;

use uninformer_ipc::{PeerCredentials, serve_connection};

use crate::service::Helper;

pub fn run(helper: Arc<Helper>) -> Result<(), String> {
    let path = socket_path();
    let listener = match activation_listener()? {
        Some(listener) => {
            helper.audit().log(
                unsafe { libc::geteuid() },
                None,
                &format!("systemd socket activation on {}", path.display()),
            );
            listener
        }
        None => {
            let listener = bind_listener(&path)?;
            helper.audit().log(
                unsafe { libc::geteuid() },
                None,
                &format!("UDS listener {}", path.display()),
            );
            listener
        }
    };

    for connection in listener.incoming() {
        let stream = match connection {
            Ok(stream) => stream,
            Err(err) => {
                helper
                    .audit()
                    .log(0, None, &format!("accept failed: {err}"));
                continue;
            }
        };
        let peer = peer_credentials(&stream);
        let helper = helper.clone();
        std::thread::spawn(move || {
            let mut stream = stream;
            let _ = serve_connection(helper.as_ref(), &mut stream, peer);
        });
    }
    Ok(())
}

fn activation_listener() -> Result<Option<UnixListener>, String> {
    let Some(pid) = std::env::var_os("LISTEN_PID") else {
        return Ok(None);
    };
    let Some(fds) = std::env::var_os("LISTEN_FDS") else {
        return Ok(None);
    };
    let pid: u32 = pid
        .to_string_lossy()
        .parse()
        .map_err(|_| "invalid LISTEN_PID".to_string())?;
    if pid != std::process::id() {
        return Ok(None);
    }
    let fds: i32 = fds
        .to_string_lossy()
        .parse()
        .map_err(|_| "invalid LISTEN_FDS".to_string())?;
    if fds == 0 {
        return Ok(None);
    }
    if fds != 1 {
        return Err(format!("expected one systemd socket, got {fds}"));
    }
    // systemd passes the first socket as fd 3 and clears FD_CLOEXEC.
    Ok(Some(unsafe { UnixListener::from_raw_fd(3) }))
}

fn bind_listener(path: &PathBuf) -> Result<UnixListener, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("remove stale {}: {err}", path.display())),
    }
    let listener =
        UnixListener::bind(path).map_err(|err| format!("bind {}: {err}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))
        .map_err(|err| format!("chmod {}: {err}", path.display()))?;
    Ok(listener)
}

fn socket_path() -> PathBuf {
    if unsafe { libc::geteuid() } == 0 {
        return PathBuf::from("/run/uninformer/helper.sock");
    }
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("uninformer/helper.sock");
    }
    PathBuf::from(format!("/tmp/uninformer-{}/helper.sock", unsafe {
        libc::geteuid()
    }))
}

fn peer_credentials(stream: &UnixStream) -> PeerCredentials {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return PeerCredentials::untrusted();
    }
    let pid = u32::try_from(cred.pid).ok();
    let trusted = peer_exe_allowed(pid, cred.uid);
    PeerCredentials {
        uid: cred.uid,
        gid: cred.gid,
        pid,
        trusted,
    }
}

fn peer_exe_allowed(pid: Option<u32>, uid: u32) -> bool {
    if uid == 0 || uid == unsafe { libc::geteuid() } {
        return true;
    }
    let Some(pid) = pid else { return false };
    let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
        return false;
    };
    let expected = std::env::var_os("UNINFORMER_CLIENT_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/uninformer"));
    let (Ok(exe), Ok(expected)) = (
        std::fs::canonicalize(&exe),
        std::fs::canonicalize(&expected),
    ) else {
        return false;
    };
    if exe != expected {
        return false;
    }
    // The installed app lives in a root-owned, non-writable location. A
    // development override is accepted only when the helper itself is not
    // running as root (the uid check above already handled same-uid peers).
    let Ok(metadata) = std::fs::metadata(&exe) else {
        return false;
    };
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == 0 && metadata.mode() & 0o022 == 0
}
