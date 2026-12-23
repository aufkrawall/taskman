//! Per-user logon startup for the TaskMan GUI.
//!
//! This deliberately uses HKCU rather than Task Scheduler: it needs no
//! elevation and never creates a persistent high-privilege launch path.

use tm_core::error::{Result, TmError};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_USERS, KEY_READ, KEY_SET_VALUE, KEY_WRITE,
    REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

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
    let path = wstr(RUN_KEY);
    let name = wstr(VALUE_NAME);
    unsafe {
        let mut key = Default::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            None,
            &mut key,
            None,
        );
        if status.is_err() {
            return Err(TmError::platform(
                "RegCreateKeyExW(Run)",
                format!("{status:?}"),
            ));
        }
        let result = if enabled {
            let value = wstr(startup_command.as_deref().unwrap_or_default());
            let bytes = std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), value.len() * 2);
            let status = RegSetValueExW(
                key,
                PCWSTR::from_raw(name.as_ptr()),
                None,
                REG_SZ,
                Some(bytes),
            );
            if status.is_err() {
                Err(TmError::platform(
                    "RegSetValueExW(Run)",
                    format!("{status:?}"),
                ))
            } else {
                Ok(())
            }
        } else {
            let status = RegDeleteValueW(key, PCWSTR::from_raw(name.as_ptr()));
            if status.is_err() && status.0 != 2 {
                Err(TmError::platform(
                    "RegDeleteValueW(Run)",
                    format!("{status:?}"),
                ))
            } else {
                Ok(())
            }
        };
        let _ = RegCloseKey(key);
        result
    }
}

/// Preserve an existing TaskMan autostart preference while moving its command
/// from a portable/download path to the protected Program Files GUI.
pub fn retarget_if_registered(exe: &std::path::Path) -> Result<()> {
    let Some(existing) = read_string(HKEY_CURRENT_USER, RUN_KEY, VALUE_NAME)? else {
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
            HKEY_USERS,
            &format!(r"{sid}\{key}"),
            value,
            owned,
        )?);
    }
    Ok(removed)
}

/// Delete the string value `name` if its content is one of `owned`.
fn delete_owned_value(root: HKEY, key: &str, name: &str, owned: &[String]) -> Result<bool> {
    // A value that cannot be read as a string was not written by TaskMan.
    let Ok(Some(existing)) = read_string(root, key, name) else {
        return Ok(false);
    };
    if !owned.iter().any(|own| own.eq_ignore_ascii_case(&existing)) {
        return Ok(false);
    }
    let (path, name) = (wstr(key), wstr(name));
    let status = unsafe {
        let mut key = Default::default();
        let mut status = RegOpenKeyExW(
            root,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        );
        if status.is_ok() {
            status = RegDeleteValueW(key, PCWSTR::from_raw(name.as_ptr()));
            let _ = RegCloseKey(key);
        }
        status
    };
    if status.is_err() {
        return Err(TmError::platform(
            "remove startup value",
            format!("{status:?}"),
        ));
    }
    Ok(true)
}

/// The string value `name`, or `None` when it or its key does not exist.
fn read_string(root: HKEY, key: &str, name: &str) -> Result<Option<String>> {
    let path = wstr(key);
    let name = wstr(name);
    unsafe {
        let mut key = Default::default();
        let status = RegOpenKeyExW(
            root,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        );
        if status.0 == 2 {
            return Ok(None);
        }
        if status.is_err() {
            return Err(TmError::platform(
                "RegOpenKeyExW(Run)",
                format!("{status:?}"),
            ));
        }
        let mut kind = REG_SZ;
        let mut bytes = 0u32;
        let first = RegQueryValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut bytes),
        );
        if first.0 == 2 {
            let _ = RegCloseKey(key);
            return Ok(None);
        }
        if first.is_err()
            || kind != REG_SZ
            || !(2..=64 * 1024).contains(&bytes)
            || !bytes.is_multiple_of(2)
        {
            let _ = RegCloseKey(key);
            return Err(TmError::platform(
                "RegQueryValueExW(Run)",
                "existing TRusty Task Man startup value is malformed",
            ));
        }
        let mut data = vec![0u8; bytes as usize];
        let read = RegQueryValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            Some(&mut kind),
            Some(data.as_mut_ptr()),
            Some(&mut bytes),
        );
        let _ = RegCloseKey(key);
        if read.is_err()
            || kind != REG_SZ
            || bytes < 2
            || !bytes.is_multiple_of(2)
            || bytes as usize > data.len()
        {
            return Err(TmError::platform(
                "RegQueryValueExW(Run)",
                "could not read the existing TRusty Task Man startup value",
            ));
        }
        let units = data[..bytes as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect::<Vec<_>>();
        Ok(Some(String::from_utf16_lossy(&units)))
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

fn wstr(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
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
        use windows::Win32::System::Registry::{REG_OPTION_VOLATILE, RegDeleteKeyW};
        let installed = std::path::Path::new(r"C:\Program Files\TaskMan\taskman.exe");
        let portable = std::path::Path::new(r"D:\Tools\taskman.exe");
        let owned = [command_for(installed, false), command_for(installed, true)];
        let key_path = format!(r"Software\TaskManTest-{}", std::process::id());
        let path = wstr(&key_path);
        let mut key = HKEY::default();
        let created = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(path.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
        };
        assert!(created.is_ok(), "{created:?}");
        let set = |command: &str| {
            let (name, value) = (wstr(VALUE_NAME), wstr(command));
            let bytes = value
                .iter()
                .flat_map(|unit| unit.to_le_bytes())
                .collect::<Vec<_>>();
            unsafe {
                RegSetValueExW(
                    key,
                    PCWSTR::from_raw(name.as_ptr()),
                    None,
                    REG_SZ,
                    Some(&bytes),
                )
            }
        };
        let remove = || delete_owned_value(HKEY_CURRENT_USER, &key_path, VALUE_NAME, &owned);
        let read = || read_string(HKEY_CURRENT_USER, &key_path, VALUE_NAME);

        let missing = remove();
        let _ = set(&command_for(portable, true));
        let foreign = (remove(), read());
        let _ = set(&command_for(installed, true));
        let own = (remove(), read());
        unsafe {
            let _ = RegCloseKey(key);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR::from_raw(path.as_ptr()));
        }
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
