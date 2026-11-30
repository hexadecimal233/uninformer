//! Typed systemd service control over D-Bus. No `systemctl` subprocess.
//!
//! System-scope calls use the system bus (root helper or polkit-mediated
//! caller); user-scope calls use the session bus. `Load`/`Unload` are launchd
//! concepts and return a typed unsupported error on Linux.

use uninformer_ipc::{ServiceAction, ServiceScope};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedObjectPath;

fn connection(scope: ServiceScope) -> Result<Connection, String> {
    match scope {
        ServiceScope::System => Connection::system(),
        ServiceScope::User => Connection::session(),
    }
    .map_err(|err| format!("systemd D-Bus {:?} bus unavailable: {err}", scope))
}

fn manager<'a>(connection: &'a Connection) -> Result<Proxy<'a>, String> {
    Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .map_err(|err| format!("systemd manager proxy: {err}"))
}

fn validate(unit: &str) -> Result<(), String> {
    if unit.is_empty() || unit.len() > 512 {
        return Err("invalid systemd unit name".to_string());
    }
    if unit.contains('/') || unit.chars().any(char::is_whitespace) {
        return Err("invalid systemd unit name".to_string());
    }
    Ok(())
}

pub fn probe(scope: ServiceScope) -> Result<(), String> {
    let connection = connection(scope)?;
    let manager = manager(&connection)?;
    let _: String = manager
        .get_property("Version")
        .map_err(|err| format!("systemd Version: {err}"))?;
    Ok(())
}

fn method_name(action: ServiceAction) -> Result<&'static str, String> {
    match action {
        ServiceAction::Start => Ok("StartUnit"),
        ServiceAction::Stop => Ok("StopUnit"),
        ServiceAction::Restart => Ok("RestartUnit"),
        ServiceAction::Enable => Ok("EnableUnitFiles"),
        ServiceAction::Disable => Ok("DisableUnitFiles"),
        ServiceAction::Load | ServiceAction::Unload => {
            Err("Load/Unload are launchd-only actions".to_string())
        }
    }
}

pub fn action(action: ServiceAction, unit: &str, scope: ServiceScope) -> Result<(), String> {
    let _ = method_name(action)?;
    validate(unit)?;
    let connection = connection(scope)?;
    let manager = manager(&connection)?;
    match action {
        ServiceAction::Start => {
            let _: OwnedObjectPath = manager
                .call("StartUnit", &(unit, "replace"))
                .map_err(|err| format!("StartUnit {unit}: {err}"))?;
        }
        ServiceAction::Stop => {
            let _: OwnedObjectPath = manager
                .call("StopUnit", &(unit, "replace"))
                .map_err(|err| format!("StopUnit {unit}: {err}"))?;
        }
        ServiceAction::Restart => {
            let _: OwnedObjectPath = manager
                .call("RestartUnit", &(unit, "replace"))
                .map_err(|err| format!("RestartUnit {unit}: {err}"))?;
        }
        ServiceAction::Enable => {
            let _: (bool, Vec<(String, String, String)>) = manager
                .call("EnableUnitFiles", &(vec![unit], false, true))
                .map_err(|err| format!("EnableUnitFiles {unit}: {err}"))?;
        }
        ServiceAction::Disable => {
            let _: Vec<(String, String, String)> = manager
                .call("DisableUnitFiles", &(vec![unit], false))
                .map_err(|err| format!("DisableUnitFiles {unit}: {err}"))?;
        }
        ServiceAction::Load | ServiceAction::Unload => {
            return Err("Load/Unload are launchd-only actions".to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_methods_are_typed() {
        assert_eq!(method_name(ServiceAction::Start).unwrap(), "StartUnit");
        assert_eq!(method_name(ServiceAction::Stop).unwrap(), "StopUnit");
        assert_eq!(method_name(ServiceAction::Restart).unwrap(), "RestartUnit");
        assert_eq!(method_name(ServiceAction::Enable).unwrap(), "EnableUnitFiles");
        assert_eq!(method_name(ServiceAction::Disable).unwrap(), "DisableUnitFiles");
        assert!(method_name(ServiceAction::Load).is_err());
        assert!(method_name(ServiceAction::Unload).is_err());
    }

    #[test]
    fn unit_names_are_validated_before_dbus() {
        assert!(validate("sshd.service").is_ok());
        assert!(validate("user@1000.service").is_ok());
        assert!(validate("").is_err());
        assert!(validate("bad unit").is_err());
        assert!(validate("../etc/passwd").is_err());
    }
}
