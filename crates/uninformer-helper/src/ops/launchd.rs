use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;

use uninformer_ipc::{LaunchdAction, LaunchdJob, ServiceAction, ServiceScope};

type LaunchData = *mut c_void;

unsafe extern "C" {
    fn launch_msg(request: LaunchData) -> LaunchData;
    fn launch_data_alloc(kind: i32) -> LaunchData;
    fn launch_data_new_string(value: *const c_char) -> LaunchData;
    fn launch_data_dict_insert(dict: LaunchData, value: LaunchData, key: *const c_char) -> bool;
    fn launch_data_dict_lookup(dict: LaunchData, key: *const c_char) -> LaunchData;
    fn launch_data_dict_get_count(dict: LaunchData) -> usize;
    fn launch_data_dict_iterate(
        dict: LaunchData,
        callback: extern "C" fn(LaunchData, *const c_char, *mut c_void),
        context: *mut c_void,
    );
    fn launch_data_get_type(value: LaunchData) -> i32;
    fn launch_data_get_errno(value: LaunchData) -> i32;
    fn launch_data_get_integer(value: LaunchData) -> i64;
    fn launch_data_get_string(value: LaunchData) -> *const c_char;
    fn launch_data_free(value: LaunchData);
}

const LAUNCH_DATA_DICTIONARY: i32 = 1;
const LAUNCH_DATA_STRING: i32 = 6;

pub fn list_jobs() -> Result<Vec<LaunchdJob>, String> {
    let request = unsafe { launch_data_new_string(c"GetJobs".as_ptr()) };
    if request.is_null() {
        return Err("launch_data_new_string(GetJobs) returned NULL".to_string());
    }
    let response = unsafe { launch_msg(request) };
    if response.is_null() {
        unsafe { launch_data_free(request) };
        return Err("launch_msg(GetJobs) returned NULL".to_string());
    }
    let kind = unsafe { launch_data_get_type(response) };
    if kind != LAUNCH_DATA_DICTIONARY {
        let errno = unsafe { launch_data_get_errno(response) };
        unsafe {
            launch_data_free(response);
            launch_data_free(request);
        }
        return Err(format!("GetJobs response type={kind} errno={errno}"));
    }
    let count = unsafe { launch_data_dict_get_count(response) };
    let mut jobs = Vec::with_capacity(count);
    unsafe {
        launch_data_dict_iterate(response, collect_job, &mut jobs as *mut _ as *mut c_void);
    }
    unsafe {
        launch_data_free(response);
        launch_data_free(request);
    }
    jobs.sort_by(|a: &LaunchdJob, b: &LaunchdJob| a.label.cmp(&b.label));
    Ok(jobs)
}

extern "C" fn collect_job(value: LaunchData, key: *const c_char, context: *mut c_void) {
    if key.is_null() || context.is_null() {
        return;
    }
    let jobs = unsafe { &mut *(context as *mut Vec<LaunchdJob>) };
    let label = unsafe { CStr::from_ptr(key) }
        .to_string_lossy()
        .into_owned();
    let pid = lookup_integer(value, c"PID").and_then(|value| u32::try_from(value).ok());
    let status =
        lookup_integer(value, c"LastExitStatus").and_then(|value| i32::try_from(value).ok());
    let path = lookup_string(value, c"Program");
    jobs.push(LaunchdJob {
        label,
        pid,
        status,
        path,
    });
}

fn lookup_integer(dict: LaunchData, key: &CStr) -> Option<i64> {
    let value = unsafe { launch_data_dict_lookup(dict, key.as_ptr()) };
    if value.is_null() {
        return None;
    }
    (unsafe { launch_data_get_type(value) } == 4).then(|| unsafe { launch_data_get_integer(value) })
}

fn lookup_string(dict: LaunchData, key: &CStr) -> Option<String> {
    let value = unsafe { launch_data_dict_lookup(dict, key.as_ptr()) };
    if value.is_null() {
        return None;
    }
    if unsafe { launch_data_get_type(value) } != LAUNCH_DATA_STRING {
        return None;
    }
    let ptr = unsafe { launch_data_get_string(value) };
    if ptr.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

pub fn action(action: LaunchdAction, label: &str) -> Result<(), String> {
    service_action(
        match action {
            LaunchdAction::Start => ServiceAction::Start,
            LaunchdAction::Stop => ServiceAction::Stop,
            LaunchdAction::Load => ServiceAction::Load,
            LaunchdAction::Unload => ServiceAction::Unload,
        },
        label,
        ServiceScope::System,
    )
}

pub fn service_action(
    action: ServiceAction,
    label: &str,
    scope: ServiceScope,
) -> Result<(), String> {
    validate_label(label)?;
    if scope == ServiceScope::User {
        return Err(
            "user-domain launchd actions must run in the user session; the system helper cannot address that bootstrap"
                .to_string(),
        );
    }
    match action {
        ServiceAction::Restart => {
            launchd_request(launchd_key(ServiceAction::Stop)?, label)?;
            launchd_request(launchd_key(ServiceAction::Start)?, label)
        }
        ServiceAction::Enable | ServiceAction::Disable => {
            Err("Enable/Disable are systemd-only service actions".to_string())
        }
        other => launchd_request(launchd_key(other)?, label),
    }
}

fn launchd_key(action: ServiceAction) -> Result<&'static str, String> {
    match action {
        ServiceAction::Start => Ok("StartJob"),
        ServiceAction::Stop => Ok("StopJob"),
        ServiceAction::Load => Ok("Load"),
        ServiceAction::Unload => Ok("Unload"),
        ServiceAction::Restart | ServiceAction::Enable | ServiceAction::Disable => {
            Err("service action has no single launch_msg key".to_string())
        }
    }
}

fn launchd_request(key: &str, label: &str) -> Result<(), String> {
    let key = CString::new(key).map_err(|_| "invalid launchd key".to_string())?;
    let label_c = CString::new(label).map_err(|_| "invalid launchd label".to_string())?;
    let request = unsafe { launch_data_alloc(LAUNCH_DATA_DICTIONARY) };
    if request.is_null() {
        return Err("launch_data_alloc(dictionary) returned NULL".to_string());
    }
    let type_value = unsafe { launch_data_new_string(key.as_ptr()) };
    let handle_value = unsafe { launch_data_new_string(label_c.as_ptr()) };
    if type_value.is_null() || handle_value.is_null() {
        unsafe {
            if !type_value.is_null() { launch_data_free(type_value); }
            if !handle_value.is_null() { launch_data_free(handle_value); }
            launch_data_free(request);
        }
        return Err("launch_data_new_string returned NULL".to_string());
    }
    let inserted = unsafe {
        launch_data_dict_insert(request, type_value, c"type".as_ptr())
            && launch_data_dict_insert(request, handle_value, c"handle".as_ptr())
    };
    if !inserted {
        unsafe { launch_data_free(request) };
        return Err("launch_data_dict_insert failed".to_string());
    }
    let response = unsafe { launch_msg(request) };
    if response.is_null() {
        unsafe { launch_data_free(request) };
        return Err(format!("launch_msg({key:?}, {label}) returned NULL"));
    }
    let errno = unsafe { launch_data_get_errno(response) };
    unsafe {
        launch_data_free(response);
        launch_data_free(request);
    }
    if errno != 0 {
        return Err(format!("launch_msg({key:?}, {label}) errno={errno}"));
    }
    Ok(())
}

fn validate_label(label: &str) -> Result<(), String> {
    if label.is_empty()
        || label.len() > 512
        || !label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err("invalid launchd label".to_string());
    }
    Ok(())
}

pub fn install_plist(label: &str, plist: &str) -> Result<PathBuf, String> {
    validate_label(label)?;
    let path = PathBuf::from(format!("/Library/LaunchDaemons/{label}.plist"));
    std::fs::write(&path, plist).map_err(|err| format!("write {}: {err}", path.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
        .map_err(|err| format!("chmod {}: {err}", path.display()))?;
    Ok(path)
}

pub fn remove_plist(label: &str) -> Result<PathBuf, String> {
    validate_label(label)?;
    let path = PathBuf::from(format!("/Library/LaunchDaemons/{label}.plist"));
    std::fs::remove_file(&path).map_err(|err| format!("remove {}: {err}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_actions_map_to_launch_msg_keys() {
        assert_eq!(launchd_key(ServiceAction::Start).unwrap(), "StartJob");
        assert_eq!(launchd_key(ServiceAction::Stop).unwrap(), "StopJob");
        assert_eq!(launchd_key(ServiceAction::Load).unwrap(), "Load");
        assert_eq!(launchd_key(ServiceAction::Unload).unwrap(), "Unload");
        assert!(launchd_key(ServiceAction::Restart).is_err());
    }

    #[test]
    fn user_scope_is_rejected_by_the_system_helper() {
        let err = service_action(ServiceAction::Start, "com.example.job", ServiceScope::User)
            .unwrap_err();
        assert!(err.contains("user-domain"));
    }

    #[test]
    fn launchd_labels_are_validated_without_shelling_out() {
        assert!(validate_label("com.example.job").is_ok());
        assert!(validate_label("bad label").is_err());
        assert!(validate_label("bad/label").is_err());
    }
}
