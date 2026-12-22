//! Optional Windows Task Manager replacement through Image File Execution
//! Options. The registry is the source of truth; config.ini never mirrors it.

use std::path::{Path, PathBuf};
use tm_core::error::{Result, TmError};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_NOTIFY, KEY_READ, KEY_WRITE, REG_NOTIFY_CHANGE_LAST_SET,
    REG_NOTIFY_CHANGE_NAME, REG_NOTIFY_THREAD_AGNOSTIC, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

const IFEO_TASKMGR: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe";
/// Parent of [`IFEO_TASKMGR`].
///
/// The watch below is armed on this key, not on `taskmgr.exe`: that subkey
/// only exists while SOME debugger is registered, so a notification armed on
/// it would be silently lost the moment the registration is removed - which
/// is exactly the transition that has to be noticed.
const IFEO_ROOT: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
const VALUE_DEBUGGER: &str = "Debugger";
pub const OWNER_MARKER: &str = "--taskmgr-replacement-launch";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Disabled,
    Enabled,
    /// Taskman owns the value, but it points at another executable location.
    Stale(String),
    /// Another product owns the IFEO debugger value. Never overwrite it.
    Conflict(String),
}

enum DebuggerValue {
    Absent,
    Text(String),
    Invalid,
}

pub fn state_for_exe(exe: &Path) -> State {
    let value = match read_debugger() {
        DebuggerValue::Absent => return State::Disabled,
        DebuggerValue::Text(value) => value,
        DebuggerValue::Invalid => {
            return State::Conflict(
                "the existing debugger registration is unreadable or malformed".into(),
            );
        }
    };
    if !is_owned_command(&value) {
        return State::Conflict(value);
    }
    let own = own_command_for(exe);
    if normalize_command(&value) == normalize_command(&own) {
        State::Enabled
    } else {
        State::Stale(value)
    }
}

/// Enable/disable directly. The caller must already be elevated when a write
/// is necessary. Existing third-party replacements are never overwritten or
/// deleted.
pub fn set_direct(enabled: bool) -> Result<()> {
    let exe =
        std::env::current_exe().map_err(|e| TmError::platform("current_exe", e.to_string()))?;
    set_direct_for_exe(enabled, &exe)
}

/// Whether TaskMan is currently configured as the system Task Manager replacement
/// in Image File Execution Options (IFEO).
pub fn is_replacement_enabled() -> bool {
    if let Ok(exe) = std::env::current_exe() {
        matches!(state_for_exe(&exe), State::Enabled | State::Stale(_))
    } else {
        false
    }
}

/// A registry-change notification on the IFEO tree.
///
/// Exists so the low-level keyboard hook can be installed only while TaskMan
/// really is the registered Task Manager replacement, without anybody polling
/// for it: an owner waits on the event this arms and re-reads the state when
/// it fires. Not `Send`; create and use it on one thread.
pub(crate) struct ReplacementWatch {
    key: HKEY,
}

impl ReplacementWatch {
    /// Open the IFEO root for change notifications, or `None` when this token
    /// may not read it. A caller that gets `None` falls back to asking
    /// periodically; nothing here is load-bearing for correctness.
    pub(crate) fn open() -> Option<Self> {
        let path = wstr(IFEO_ROOT);
        let mut key = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR::from_raw(path.as_ptr()),
                None,
                KEY_NOTIFY,
                &mut key,
            )
        };
        if opened.is_err() {
            tracing::debug!(error = opened.0, "cannot watch the IFEO key for changes");
            return None;
        }
        Some(Self { key })
    }

    /// Arm a one-shot notification that signals `event` on the next change
    /// anywhere under the IFEO key. Must be re-armed after every signal.
    ///
    /// `REG_NOTIFY_THREAD_AGNOSTIC` keeps the registration alive independently
    /// of the thread that made it; without it Windows tears the notification
    /// down when that thread exits, which turns a later re-arm into a wait
    /// that never completes.
    pub(crate) fn arm(&self, event: windows::Win32::Foundation::HANDLE) -> bool {
        let status = unsafe {
            RegNotifyChangeKeyValue(
                self.key,
                true,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC,
                Some(event),
                true,
            )
        };
        if status.is_err() {
            tracing::debug!(error = status.0, "cannot arm the IFEO change notification");
        }
        status.is_ok()
    }
}

impl Drop for ReplacementWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.key);
        }
    }
}

pub fn set_direct_for_exe(enabled: bool, exe: &Path) -> Result<()> {
    let current = state_for_exe(exe);
    if enabled {
        if let State::Conflict(value) = current {
            return Err(TmError::platform(
                "Task Manager replacement",
                format!("another debugger is already registered: {value}"),
            ));
        }
        validate_target(exe)?;
        write_debugger(&own_command_for(exe))
    } else {
        match current {
            State::Disabled => Ok(()),
            State::Enabled | State::Stale(_) => delete_debugger(),
            State::Conflict(value) => Err(TmError::platform(
                "Task Manager replacement",
                format!("refusing to remove another debugger: {value}"),
            )),
        }
    }
}

/// Full program removal must restore the built-in Task Manager before the
/// registered image is deleted. Other products and portable copies survive.
pub fn remove_for_deleted_exe(exe: &Path) -> Result<bool> {
    match read_debugger() {
        DebuggerValue::Text(value) if names_deleted_exe(&value, exe) => {
            delete_debugger()?;
            Ok(true)
        }
        DebuggerValue::Invalid => Err(TmError::platform(
            "Task Manager replacement cleanup",
            "cannot verify the IFEO registration; program files were not removed",
        )),
        _ => Ok(false),
    }
}

fn names_deleted_exe(value: &str, exe: &Path) -> bool {
    is_owned_command(value)
        && owned_path(value).is_some_and(|path| {
            normalize_command(path) == normalize_command(&exe.to_string_lossy())
        })
}

/// Reject registrations that would break the hotkey instead of serving it.
///
/// Every rejection here is a state in which pressing Ctrl+Shift+Esc does
/// NOTHING — not even open the built-in Task Manager, because Windows
/// launches the debugger command instead of taskmgr and gives up when that
/// fails. That makes these cheap checks worth doing before the write rather
/// than diagnosing them afterwards.
fn validate_target(exe: &Path) -> Result<()> {
    let name = exe
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name == "taskmgr.exe" {
        // The debugger of taskmgr.exe is itself launched through
        // CreateProcess, so an executable with that name would re-enter its
        // own registration forever.
        return Err(TmError::platform(
            "Task Manager replacement",
            "an executable named taskmgr.exe cannot replace the Task Manager",
        ));
    }
    let path = exe.to_string_lossy();
    if path.is_empty() || path.contains('"') {
        return Err(TmError::platform(
            "Task Manager replacement",
            "the executable path cannot be quoted as a debugger command",
        ));
    }
    if !exe.is_file() {
        return Err(TmError::platform(
            "Task Manager replacement",
            format!("{} is not an executable file", exe.display()),
        ));
    }
    Ok(())
}

fn own_command_for(exe: &Path) -> String {
    format!("\"{}\" {OWNER_MARKER}", exe.to_string_lossy())
}

fn is_owned_command(value: &str) -> bool {
    owned_path(value).is_some()
}

/// The executable a taskman-owned debugger command names.
fn owned_path(value: &str) -> Option<&str> {
    let quoted_path = value.trim().strip_suffix(OWNER_MARKER).map(str::trim_end)?;
    let path = quoted_path
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))?;
    (!path.is_empty() && !path.contains('"')).then_some(path)
}

/// Whether an owned registration names an executable that is no longer
/// there. Windows cannot launch a debugger that does not exist, so this is
/// the state in which the hotkey silently opens nothing at all — the one
/// stale case that has to be repaired rather than reported.
pub fn target_missing(value: &str) -> bool {
    owned_path(value).is_some_and(|path| !Path::new(path).is_file())
}

fn normalize_command(s: &str) -> String {
    s.trim().replace('/', "\\").to_lowercase()
}

fn system_task_manager_path() -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buffer = vec![0u16; 260];
    let mut len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if len == 0 {
        return Err(TmError::platform(
            "GetSystemDirectoryW",
            std::io::Error::last_os_error().to_string(),
        ));
    }
    if len >= buffer.len() {
        buffer.resize(len + 1, 0);
        len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        if len == 0 || len >= buffer.len() {
            return Err(TmError::platform(
                "GetSystemDirectoryW",
                "Windows returned an invalid system-directory length",
            ));
        }
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len])).join("Taskmgr.exe"))
}

/// Start the built-in Task Manager normally. The caller must ensure our IFEO
/// debugger entry is absent first; otherwise Windows will intentionally route
/// this launch back into TaskMan.
pub(crate) fn launch_native_task_manager_plain() -> Result<()> {
    let path = system_task_manager_path()?;
    let command = format!("\"{}\"", path.to_string_lossy());
    super::process_ops::run_new_task_probe(&command, false)
}

fn launch_then_restore(original: &str) -> Result<()> {
    let launch = launch_native_task_manager_plain();
    let restore = write_debugger(original);
    match (launch, restore) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(launch), Ok(())) => Err(launch),
        (Ok(()), Err(restore)) => Err(TmError::platform(
            "Windows Task Manager",
            format!(
                "Task Manager was launched, but TRusty Task Man's interception could not be restored: {restore}"
            ),
        )),
        (Err(launch), Err(restore)) => Err(TmError::platform(
            "Windows Task Manager",
            format!(
                "launch failed: {launch}; restoring TRusty Task Man's interception also failed: {restore}"
            ),
        )),
    }
}

/// Elevated implementation of the native-Task-Manager escape hatch.
///
/// IFEO debugger selection happens synchronously during process creation. For
/// a TaskMan-owned registration, delete only that value, create Taskmgr.exe in
/// the interactive session, then restore the exact original debugger command
/// before returning. This is more reliable on Windows 11 than trying to use a
/// debug-created Taskmgr process as an IFEO bypass.
pub fn launch_native_task_manager_direct() -> Result<()> {
    match read_debugger() {
        DebuggerValue::Absent => launch_native_task_manager_plain(),
        DebuggerValue::Text(original) if is_owned_command(&original) => {
            delete_debugger()?;
            launch_then_restore(&original)
        }
        DebuggerValue::Text(value) => Err(TmError::platform(
            "Windows Task Manager",
            format!("another IFEO debugger is registered for Taskmgr.exe: {value}"),
        )),
        DebuggerValue::Invalid => Err(TmError::platform(
            "Windows Task Manager",
            "the Taskmgr.exe IFEO debugger registration is unreadable or malformed",
        )),
    }
}

/// Launch the built-in Windows Task Manager even while TaskMan owns the IFEO
/// replacement. A disabled registration needs no elevation. When the owned
/// HKLM value must be suspended, an elevated short-lived copy performs the
/// complete delete/launch/restore transaction and this call waits for its real
/// exit status, so the UI cannot report success merely because a helper was
/// spawned.
pub fn launch_native_task_manager() -> Result<()> {
    match read_debugger() {
        DebuggerValue::Absent => launch_native_task_manager_plain(),
        DebuggerValue::Text(value) if is_owned_command(&value) => {
            if super::process_ops::is_elevated() {
                return launch_native_task_manager_direct();
            }
            let exe = std::env::current_exe()
                .map_err(|error| TmError::platform("current_exe", error.to_string()))?;
            let command = format!("\"{}\" --native-taskmgr-helper", exe.to_string_lossy());
            super::process_ops::run_new_task_wait(
                &command,
                true,
                std::time::Duration::from_secs(30),
            )
        }
        DebuggerValue::Text(value) => Err(TmError::platform(
            "Windows Task Manager",
            format!("another IFEO debugger is registered for Taskmgr.exe: {value}"),
        )),
        DebuggerValue::Invalid => Err(TmError::platform(
            "Windows Task Manager",
            "the Taskmgr.exe IFEO debugger registration is unreadable or malformed",
        )),
    }
}

fn read_debugger() -> DebuggerValue {
    unsafe {
        let mut key = Default::default();
        let path = wstr(IFEO_TASKMGR);
        let opened = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        );
        if opened.0 == 2 {
            return DebuggerValue::Absent;
        }
        if opened.is_err() {
            return DebuggerValue::Invalid;
        }
        let name = wstr(VALUE_DEBUGGER);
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
            return DebuggerValue::Absent;
        }
        if first.is_err()
            || kind != REG_SZ
            || !(2..=64 * 1024).contains(&bytes)
            || !bytes.is_multiple_of(2)
        {
            let _ = RegCloseKey(key);
            return DebuggerValue::Invalid;
        }
        let mut data = vec![0u8; bytes as usize];
        let ok = RegQueryValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            Some(&mut kind),
            Some(data.as_mut_ptr()),
            Some(&mut bytes),
        )
        .is_ok();
        let _ = RegCloseKey(key);
        if !ok
            || kind != REG_SZ
            || bytes < 2
            || !bytes.is_multiple_of(2)
            || bytes as usize > data.len()
        {
            return DebuggerValue::Invalid;
        }
        let wide: Vec<u16> = data[..bytes as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .take_while(|&c| c != 0)
            .collect();
        DebuggerValue::Text(String::from_utf16_lossy(&wide))
    }
}

fn write_debugger(value: &str) -> Result<()> {
    unsafe {
        let path = wstr(IFEO_TASKMGR);
        let mut key = Default::default();
        let status = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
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
                "RegCreateKeyExW(IFEO)",
                format!("{status:?}"),
            ));
        }
        let name = wstr(VALUE_DEBUGGER);
        let wide = wstr(value);
        let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
        let status = RegSetValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            REG_SZ,
            Some(bytes),
        );
        let _ = RegCloseKey(key);
        if status.is_err() {
            Err(TmError::platform(
                "RegSetValueExW(IFEO)",
                format!("{status:?}"),
            ))
        } else {
            Ok(())
        }
    }
}

fn delete_debugger() -> Result<()> {
    unsafe {
        let path = wstr(IFEO_TASKMGR);
        let mut key = Default::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_READ | KEY_WRITE,
            &mut key,
        )
        .is_err()
        {
            return Ok(());
        }
        let name = wstr(VALUE_DEBUGGER);
        let status = RegDeleteValueW(key, PCWSTR::from_raw(name.as_ptr()));
        let _ = RegCloseKey(key);
        // ERROR_FILE_NOT_FOUND: already disabled.
        if status.is_err() && status.0 != 2 {
            Err(TmError::platform(
                "RegDeleteValueW(IFEO)",
                format!("{status:?}"),
            ))
        } else {
            Ok(())
        }
    }
}

fn wstr(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_only_clears_the_owned_registration_for_the_deleted_image() {
        let exe = Path::new(r"C:\Program Files\TaskMan\taskman.exe");
        assert!(names_deleted_exe(&own_command_for(exe), exe));
        assert!(names_deleted_exe(
            &own_command_for(Path::new(r"c:\program files\taskman\TASKMAN.EXE")),
            exe
        ));
        assert!(!names_deleted_exe(
            &own_command_for(Path::new(r"C:\Portable\taskman.exe")),
            exe
        ));
        assert!(!names_deleted_exe(r"C:\Other\debugger.exe", exe));
    }

    #[test]
    fn owner_marker_survives_paths_with_spaces() {
        let path = Path::new(r"C:\Program Files\Taskman\taskman.exe");
        let own = own_command_for(path);
        assert_eq!(
            own,
            "\"C:\\Program Files\\Taskman\\taskman.exe\" --taskmgr-replacement-launch"
        );
        assert!(own.contains(OWNER_MARKER));
        assert_eq!(normalize_command(&own), normalize_command(&own));
    }

    /// A registration Windows cannot launch takes the built-in Task Manager
    /// down with it, so these are refused before the write.
    #[test]
    fn a_registration_that_would_break_the_hotkey_is_refused() {
        let own_exe = std::env::current_exe().expect("test executable");
        assert!(validate_target(&own_exe).is_ok());
        assert!(validate_target(&own_exe.with_file_name("TaskMgr.exe")).is_err());
        assert!(validate_target(&own_exe.with_file_name("nothing-here.exe")).is_err());
        assert!(validate_target(Path::new(r#"C:\dir\we"ird.exe"#)).is_err());
    }

    #[test]
    fn a_missing_registered_executable_is_detected() {
        let own_exe = std::env::current_exe().expect("test executable");
        assert!(!target_missing(&own_command_for(&own_exe)));
        assert!(target_missing(&own_command_for(
            &own_exe.with_file_name("gone.exe")
        )));
        // Someone else's debugger is never ours to judge.
        assert!(!target_missing(r"C:\nowhere\procexp64.exe"));
    }

    #[test]
    fn native_task_manager_path_comes_from_the_windows_system_directory() {
        let path = system_task_manager_path().expect("Windows system directory");
        assert!(path.is_absolute());
        assert!(
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("taskmgr.exe"))
        );
    }

    #[test]
    fn unrelated_debugger_is_not_owned() {
        assert!(!is_owned_command(r"C:\Sysinternals\procexp64.exe"));
        assert!(!is_owned_command(&format!(
            r#""C:\Sysinternals\procexp64.exe" {OWNER_MARKER} --extra"#
        )));
        assert!(is_owned_command(&own_command_for(Path::new(
            r"C:\Program Files\TaskMan\taskman.exe"
        ))));
    }

    #[test]
    fn replacement_enabled_matches_current_exe_state() {
        let own_exe = std::env::current_exe().expect("test executable");
        let expected = matches!(state_for_exe(&own_exe), State::Enabled | State::Stale(_));
        assert_eq!(is_replacement_enabled(), expected);
    }
}
