//! Linux helper installation through systemd's D-Bus manager.
//! Unit files are written by this process; there is no shell-out to systemctl.

use std::ffi::CString;
use std::path::Path;

pub const SERVICE_NAME: &str = "uninformer-helper.service";
pub const SERVICE_PATH: &str = "/etc/systemd/system/uninformer-helper.service";
pub const SOCKET_NAME: &str = "uninformer-helper.socket";
pub const SOCKET_PATH: &str = "/etc/systemd/system/uninformer-helper.socket";

pub const SERVICE_UNIT: &str = r#"[Unit]
Description=Uninformer privileged helper
Documentation=https://github.com/uninformer/uninformer
After=dbus.socket uninformer-helper.socket
Requires=dbus.socket uninformer-helper.socket

[Service]
Type=simple
# Started by uninformer-helper.socket so the listener is inherited via LISTEN_FDS.
RefuseManualStart=yes
ExecStart=/usr/bin/uninformer --helper
Restart=on-failure
RestartSec=2
RuntimeDirectory=uninformer
RuntimeDirectoryMode=0755
StateDirectory=uninformer
StateDirectoryMode=0750
# The helper needs CAP_SYS_PTRACE (process_vm_readv), CAP_SYS_RAWIO
# (SG_IO/NVMe SMART) and CAP_NET_RAW (AF_PACKET); it does not drop them.
AmbientCapabilities=CAP_SYS_PTRACE CAP_SYS_RAWIO CAP_NET_RAW
CapabilityBoundingSet=CAP_SYS_PTRACE CAP_SYS_RAWIO CAP_NET_RAW CAP_DAC_READ_SEARCH
NoNewPrivileges=yes
PrivateTmp=yes
ProtectHome=read-only
ProtectSystem=full

"#;

pub const SOCKET_UNIT: &str = r#"[Unit]
Description=Uninformer privileged helper socket
Documentation=https://github.com/uninformer/uninformer

[Socket]
ListenStream=/run/uninformer/helper.sock
DirectoryMode=0755
SocketMode=0660
SocketUser=root
SocketGroup=uninformer
RemoveOnStop=yes

[Install]
WantedBy=sockets.target
"#;

const SOCKET_UNIT_FALLBACK: &str = r#"[Unit]
Description=Uninformer privileged helper socket
Documentation=https://github.com/uninformer/uninformer

[Socket]
ListenStream=/run/uninformer/helper.sock
DirectoryMode=0755
SocketMode=0666
RemoveOnStop=yes

[Install]
WantedBy=sockets.target
"#;

fn elevate(argument: &str) -> Result<String, String> {
    let executable = std::env::current_exe()
        .map_err(|err| format!("cannot resolve the app executable for pkexec: {err}"))?;
    let output = std::process::Command::new("pkexec")
        .arg(&executable)
        .arg(argument)
        .output()
        .map_err(|err| {
            format!(
                "pkexec unavailable ({err}); run `sudo {} {argument}`",
                executable.display()
            )
        })?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(format!(
            "pkexec {} failed ({}): {}",
            argument,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn group_exists(name: &str) -> bool {
    let Ok(name) = CString::new(name) else {
        return false;
    };
    unsafe { !libc::getgrnam(name.as_ptr()).is_null() }
}

fn socket_unit() -> &'static str {
    if group_exists("uninformer") {
        SOCKET_UNIT
    } else {
        SOCKET_UNIT_FALLBACK
    }
}

fn systemd() -> Result<zbus::blocking::Connection, String> {
    zbus::blocking::Connection::system().map_err(|err| format!("systemd D-Bus unavailable: {err}"))
}

fn manager<'a>(
    connection: &'a zbus::blocking::Connection,
) -> Result<zbus::blocking::Proxy<'a>, String> {
    zbus::blocking::Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .map_err(|err| format!("systemd manager proxy: {err}"))
}

pub fn install_helper() -> Result<String, String> {
    if unsafe { libc::geteuid() } != 0 {
        return elevate("--install-helper");
    }
    let path = Path::new(SERVICE_PATH);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("create {}: {err}", parent.display()))?;
    }
    std::fs::write(path, SERVICE_UNIT).map_err(|err| format!("write {}: {err}", path.display()))?;
    let socket_path = Path::new(SOCKET_PATH);
    std::fs::write(socket_path, socket_unit())
        .map_err(|err| format!("write {}: {err}", socket_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for unit in [path, socket_path] {
            std::fs::set_permissions(unit, std::fs::Permissions::from_mode(0o644))
                .map_err(|err| format!("chmod {}: {err}", unit.display()))?;
        }
    }
    let connection = systemd()?;
    let manager = manager(&connection)?;
    let _: zbus::zvariant::OwnedObjectPath = manager
        .call("Reload", &())
        .map_err(|err| format!("Reload: {err}"))?;
    // Upgrades may have an old standalone service holding the socket path.
    let _: Result<zbus::zvariant::OwnedObjectPath, _> =
        manager.call("StopUnit", &(SERVICE_NAME, "replace"));
    let _: (bool, Vec<(String, String, String)>) = manager
        .call("EnableUnitFiles", &(vec![SOCKET_NAME], false, true))
        .map_err(|err| format!("EnableUnitFiles: {err}"))?;
    let _: zbus::zvariant::OwnedObjectPath = manager
        .call("StartUnit", &(SOCKET_NAME, "replace"))
        .map_err(|err| format!("StartUnit: {err}"))?;
    let mode = if group_exists("uninformer") {
        "group uninformer, mode 0660"
    } else {
        "no uninformer group: fallback mode 0666"
    };
    Ok(format!(
        "installed {SERVICE_NAME} and {SOCKET_NAME} ({mode})"
    ))
}

pub fn uninstall_helper() -> Result<String, String> {
    if unsafe { libc::geteuid() } != 0 {
        return elevate("--uninstall-helper");
    }
    let connection = systemd()?;
    let manager = manager(&connection)?;
    let _: Result<zbus::zvariant::OwnedObjectPath, _> =
        manager.call("StopUnit", &(SOCKET_NAME, "replace"));
    let _: Result<zbus::zvariant::OwnedObjectPath, _> =
        manager.call("StopUnit", &(SERVICE_NAME, "replace"));
    let _: Result<Vec<(String, String, String)>, _> = manager.call(
        "DisableUnitFiles",
        &(vec![SOCKET_NAME, SERVICE_NAME], false),
    );
    for path in [SERVICE_PATH, SOCKET_PATH] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("remove {path}: {err}")),
        }
    }
    let _: zbus::zvariant::OwnedObjectPath = manager
        .call("Reload", &())
        .map_err(|err| format!("Reload: {err}"))?;
    Ok(format!("removed {SERVICE_NAME}"))
}

pub fn status_helper() -> Result<String, String> {
    let connection = systemd()?;
    let manager = manager(&connection)?;
    let unit: zbus::zvariant::OwnedObjectPath = match manager.call("GetUnit", &(SERVICE_NAME,)) {
        Ok(unit) => unit,
        Err(_) => return Ok(format!("not installed ({SERVICE_PATH})")),
    };
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.systemd1",
        unit.as_str(),
        "org.freedesktop.systemd1.Unit",
    )
    .map_err(|err| format!("unit proxy: {err}"))?;
    let active: String = proxy
        .get_property("ActiveState")
        .map_err(|err| format!("ActiveState: {err}"))?;
    let sub: String = proxy
        .get_property("SubState")
        .map_err(|err| format!("SubState: {err}"))?;
    Ok(format!("{SERVICE_NAME}: {active}/{sub} ({SERVICE_PATH})"))
}
