//! User-initiated launch actions. This is the only module that starts child
//! processes, and it is never reachable from sampling/data collection.

use std::ffi::CString;
use std::path::Path;

fn cstring(value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| "Value contains an embedded NUL byte".to_string())
}

/// Start an executable with an absolute path and an explicit argv array.
/// No shell is involved, so arguments are never re-parsed or expanded.
pub fn spawn_argv(path: &str, arguments: &[String]) -> Result<u32, String> {
    let path_ref = Path::new(path);
    if !path_ref.is_absolute() {
        return Err("Executable path must be absolute".to_string());
    }
    if !path_ref.is_file() {
        return Err("Executable path does not point to a file".to_string());
    }
    let path_c = cstring(path)?;
    let mut argv_strings = Vec::with_capacity(arguments.len() + 1);
    argv_strings.push(path.to_string());
    argv_strings.extend(arguments.iter().cloned());
    let mut argv: Vec<CString> = argv_strings
        .iter()
        .map(|argument| cstring(argument))
        .collect::<Result<_, _>>()?;
    let mut argv_ptrs: Vec<*mut libc::c_char> = argv
        .iter_mut()
        .map(|argument| argument.as_ptr() as *mut libc::c_char)
        .collect();
    argv_ptrs.push(std::ptr::null_mut());

    let environment = std::env::vars()
        .map(|(key, value)| format!("{key}={value}"))
        .map(|entry| cstring(&entry))
        .collect::<Result<Vec<_>, _>>()?;
    let mut environment = environment;
    let mut env_ptrs: Vec<*mut libc::c_char> = environment
        .iter_mut()
        .map(|entry| entry.as_ptr() as *mut libc::c_char)
        .collect();
    env_ptrs.push(std::ptr::null_mut());

    let mut pid: libc::pid_t = 0;
    let result = unsafe {
        libc::posix_spawn(
            &mut pid,
            path_c.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            argv_ptrs.as_mut_ptr(),
            env_ptrs.as_mut_ptr(),
        )
    };
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result).to_string());
    }
    Ok(pid as u32)
}

/// Open or reveal a file through LaunchServices. This remains a user action.
pub fn open_path(path: &str, reveal: bool) -> Result<(), String> {
    let mut arguments = Vec::new();
    if reveal {
        arguments.push("-R".to_string());
    }
    arguments.push(path.to_string());
    spawn_argv("/usr/bin/open", &arguments).map(|_| ())
}

/// Split the argument field without invoking a shell. Quotes group tokens and
/// backslashes escape the next character; no variable or glob expansion occurs.
pub fn split_arguments(input: &str) -> Result<Vec<String>, String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in input.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if character == active {
                quote = None;
            } else {
                current.push(character);
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            value if value.is_whitespace() => {
                if !current.is_empty() {
                    arguments.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }
    if escaped {
        return Err("Trailing escape in arguments".to_string());
    }
    if quote.is_some() {
        return Err("Unclosed quote in arguments".to_string());
    }
    if !current.is_empty() {
        arguments.push(current);
    }
    Ok(arguments)
}
