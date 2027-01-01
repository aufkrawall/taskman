//! Per-user logon startup for the TaskMan GUI.
//!
//! This deliberately uses HKCU rather than Task Scheduler: it needs no
//! elevation and never creates a persistent high-privilege launch path.

use tm_core::error::{Result, TmError};
use windows::Win32::System::Registry::KEY_SET_VALUE;

use super::win32::registry::{self, CURRENT_USER, Key, Text, USERS};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "TaskMan";

pub fn command_for(exe: &std::path::Path, start_minimized: bool) -> String {
    let mut command = format!("\"{}\"", exe.to_string_lossy());
    if start_minimized {
        command.push_str(" --minimized-to-tray");
    }
    command
}

pub fn set_enabled(enabled: bool, start_minimized: bool) -> Result<()> {
    let exe = std::env::current_exe()
        .map_err(|error| TmError::platform("current_exe", error.to_string()))?;
    set_enabled_for_exe(&exe, enabled, start_minimized)
}

fn set_enabled_for_exe(exe: &std::path::Path, enabled: bool, start_minimized: bool) -> Result<()> {
    let startup_command = enabled.then(|| command_for(exe, start_minimized));
    let key = CURRENT_USER
        .create(RUN_KEY)
        .map_err(|error| TmError::platform("RegCreateKeyExW(Run)", error.to_string()))?;
    match startup_command {
        Some(command) => key
            .set_string(VALUE_NAME, command)
            .map_err(|error| TmError::platform("RegSetValueExW(Run)", error.to_string())),
        None => registry::remove_value(&key, VALUE_NAME)
            .map_err(|error| TmError::platform("RegDeleteValueW(Run)", error.to_string())),
    }
}

/// Preserve an existing TaskMan autostart preference while moving its command
/// from a portable/download path to the protected Program Files GUI.
pub fn retarget_if_registered(exe: &std::path::Path) -> Result<()> {
    let Some(existing) = read_string(CURRENT_USER, RUN_KEY, VALUE_NAME)? else {
        return Ok(());
    };
    let current = std::env::current_exe()
        .map_err(|error| TmError::platform("current_exe", error.to_string()))?;
    let start_minimized = registered_start_minimized(&existing, &current, exe)?;
    set_enabled_for_exe(exe, true, start_minimized)
}

/// Remove what TaskMan wrote to the registry of the user `sid`: the autostart
/// entry and the marker that sends portable copies to the installed one. Only
/// values naming `exe` go; those of a portable copy stay. Returns how many.
///
/// For the uninstaller, which can run as another administrator: it has to reach
/// the desktop user's hive, not its own `HKEY_CURRENT_USER`.
pub fn remove_for_deleted_exe(sid: &str, exe: &std::path::Path) -> Result<usize> {
    let run = [command_for(exe, false), command_for(exe, true)];
    let marker = [exe.to_string_lossy().into_owned()];
    let mut removed = 0;
    for (key, value, owned) in [
        (RUN_KEY, VALUE_NAME, &run[..]),
        (
            super::core_service::CLIENT_REGISTRY_KEY,
            super::core_service::CLIENT_REGISTRY_VALUE,
            &marker[..],
        ),
    ] {
        removed += usize::from(delete_owned_value(
            USERS,
            &format!(r"{sid}\{key}"),
            value,
            owned,
        )?);
    }
    Ok(removed)
}

/// Delete the string value `name` if its content is one of `owned`.
fn delete_owned_value(root: &Key, key: &str, name: &str, owned: &[String]) -> Result<bool> {
    // A value that cannot be read as a string was not written by TaskMan.
    let Ok(Some(existing)) = read_string(root, key, name) else {
        return Ok(false);
    };
    if !owned.iter().any(|own| own.eq_ignore_ascii_case(&existing)) {
        return Ok(false);
    }
    root.options()
        .access(KEY_SET_VALUE.0)
        .open(key)
        .and_then(|key| key.remove_value(name))
        .map_err(|error| TmError::platform("remove startup value", error.to_string()))?;
    Ok(true)
}

/// The string value `name`, or `None` when it or its key does not exist.
fn read_string(root: &Key, key: &str, name: &str) -> Result<Option<String>> {
    match registry::text(root, key, name) {
        Text::Absent => Ok(None),
        Text::Text(text) => Ok(Some(text)),
        Text::Unreadable => Err(TmError::platform(
            "RegQueryValueExW(Run)",
            "existing TRusty Task Man startup value is malformed or unreadable",
        )),
    }
}

fn registered_start_minimized(
    existing: &str,
    current: &std::path::Path,
    installed: &std::path::Path,
) -> Result<bool> {
    let current_visible = command_for(current, false);
    let current_hidden = command_for(current, true);
    let installed_visible = command_for(installed, false);
    let installed_hidden = command_for(installed, true);
    if existing.eq_ignore_ascii_case(&current_hidden)
        || existing.eq_ignore_ascii_case(&installed_hidden)
    {
        Ok(true)
    } else if existing.eq_ignore_ascii_case(&current_visible)
        || existing.eq_ignore_ascii_case(&installed_visible)
    {
        Ok(false)
    } else {
        Err(TmError::platform(
            "retarget TRusty Task Man autostart",
            "the existing Run value is not owned by this TRusty Task Man executable",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_command_quotes_path_and_optionally_hides() {
        let exe = std::path::Path::new(r"C:\Program Files\TaskMan\taskman.exe");
        assert_eq!(
            command_for(exe, false),
            r#""C:\Program Files\TaskMan\taskman.exe""#
        );
        assert_eq!(
            command_for(exe, true),
            r#""C:\Program Files\TaskMan\taskman.exe" --minimized-to-tray"#
        );
    }

    /// Uninstalling must take the installed program's startup entry along, and
    /// must leave one that starts a portable copy alone.
    #[test]
    fn only_a_value_naming_the_deleted_program_is_removed() {
        if crate::in_agent_sandbox() {
            eprintln!("skipping: requires registry/token access denied by agent sandbox");
            return;
        }
        let installed = std::path::Path::new(r"C:\Program Files\TaskMan\taskman.exe");
        let portable = std::path::Path::new(r"D:\Tools\taskman.exe");
        let owned = [command_for(installed, false), command_for(installed, true)];
        let key_path = format!(r"Software\TaskManTest-{}", std::process::id());
        let key = CURRENT_USER
            .options()
            .write()
            .create()
            .volatile()
            .open(&key_path)
            .expect("test key");
        let set = |command: &str| key.set_string(VALUE_NAME, command);
        let remove = || delete_owned_value(CURRENT_USER, &key_path, VALUE_NAME, &owned);
        let read = || read_string(CURRENT_USER, &key_path, VALUE_NAME);

        let missing = remove();
        let _ = set(&command_for(portable, true));
        let foreign = (remove(), read());
        let _ = set(&command_for(installed, true));
        let own = (remove(), read());
        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
        assert!(!missing.unwrap());
        assert!(!foreign.0.unwrap());
        assert_eq!(foreign.1.unwrap(), Some(command_for(portable, true)));
        assert!(own.0.unwrap());
        assert_eq!(own.1.unwrap(), None);
    }

    #[test]
    fn retarget_only_accepts_owned_commands() {
        let current = std::path::Path::new(r"C:\Users\me\Downloads\taskman.exe");
        let installed = std::path::Path::new(r"C:\Program Files\TaskMan\taskman.exe");
        assert!(
            !registered_start_minimized(&command_for(current, false), current, installed).unwrap()
        );
        assert!(
            registered_start_minimized(&command_for(installed, true), current, installed).unwrap()
        );
        assert!(
            registered_start_minimized(
                r#""C:\Other\taskman.exe" --minimized-to-tray"#,
                current,
                installed
            )
            .is_err()
        );
    }
}
