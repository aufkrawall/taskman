//! Restart the interactive Windows Explorer shell.
//!
//! Windows Task Manager exposes Restart for `explorer.exe`, but this is not a
//! generic process restart: the replacement shell must be launched in the
//! interactive user's session. Keep the operation local to the GUI instead of
//! routing it through the LocalSystem core-service broker.

use tm_core::error::{Result, TmError};
use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading as th;

use super::win32::handle::{open_process, process_image_path};
use super::win32::{RawWin32, api};

/// Return the PID that owns the current interactive desktop's shell window
/// (`Progman` / `explorer.exe`), or `None` if no shell window is present.
pub fn shell_window_owner_pid() -> Option<u32> {
    use super::win32::api::{GetShellWindow, GetWindowThreadProcessId};
    let hwnd = GetShellWindow();
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    (pid > 4).then_some(pid)
}

fn ensure_explorer_image(process: HANDLE) -> Result<()> {
    let path = process_image_path(process, th::PROCESS_NAME_WIN32).map_err(|error| {
        TmError::platform(
            "QueryFullProcessImageNameW(restart Explorer)",
            error.to_string(),
        )
    })?;
    let explorer = std::path::Path::new(&path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"));
    if !explorer {
        return Err(TmError::platform(
            "restart Windows Explorer",
            "target is not explorer.exe",
        ));
    }
    Ok(())
}

/// Terminate one exact `explorer.exe` generation and start a replacement shell.
///
/// The creation time and executable image are both checked through the same
/// handle used to terminate the process. This preserves TaskMan's normal
/// PID-reuse safety and also makes a UI eligibility bug fail closed here.
pub fn restart(pid: u32, expected_start_epoch_s: Option<i64>) -> Result<()> {
    if pid <= 4 {
        return Err(TmError::platform(
            "restart Windows Explorer",
            "system process is protected",
        ));
    }
    let Some(expected) = expected_start_epoch_s.filter(|&s| s > 0) else {
        return Err(TmError::platform(
            "restart Windows Explorer",
            "verified shell process creation identity is required",
        ));
    };
    if shell_window_owner_pid() != Some(pid) {
        return Err(TmError::platform(
            "restart Windows Explorer",
            "target process does not own the current session shell window",
        ));
    }

    let access =
        th::PROCESS_TERMINATE | th::PROCESS_QUERY_LIMITED_INFORMATION | th::PROCESS_SYNCHRONIZE;
    let process = open_process(access, pid).map_err(|error| {
        if error.code() == ERROR_INVALID_PARAMETER.to_hresult() {
            TmError::ProcessNotFound { pid }
        } else {
            TmError::platform("OpenProcess(restart Explorer)", error.to_string())
        }
    })?;

    {
        let process = process.raw();
        let actual = super::process_ops::creation_epoch_from_handle(process);
        if !actual.is_some_and(|a| tm_core::model::creation_timestamps_match(expected, a)) {
            return Err(TmError::ProcessNotFound { pid });
        }
        if shell_window_owner_pid() != Some(pid) {
            return Err(TmError::platform(
                "restart Windows Explorer",
                "target process no longer owns the current session shell window",
            ));
        }

        // Use the existing machine-safety policy too. The already-open handle
        // pins the exact object that will be terminated, so this second PID
        // lookup cannot redirect the destructive operation to another process.
        super::process_ops::refuse_critical_process(pid)?;
        ensure_explorer_image(process)?;

        api::TerminateProcess(process, 1).map_err(|error| {
            TmError::platform("TerminateProcess(explorer.exe)", error.to_string())
        })?;

        // Do not deliberately create two shell generations. Wait until the
        // selected Explorer has actually exited before asking the user-session
        // shell to start its replacement.
        let wait = api::WaitForSingleObject(process, 10_000);
        if wait == WAIT_TIMEOUT {
            return Err(TmError::platform(
                "restart Windows Explorer",
                "timed out waiting for explorer.exe to exit",
            ));
        }
        if wait != WAIT_OBJECT_0 {
            return Err(TmError::platform(
                "WaitForSingleObject(restart Explorer)",
                std::io::Error::last_os_error().to_string(),
            ));
        }

        // IMPORTANT: launch locally under the GUI's interactive user token.
        // The core service runs as LocalSystem and must never own the new shell.
        super::process_ops::run_new_task("explorer.exe", false)
    }
}

#[cfg(test)]
mod tests {
    use super::restart;

    #[test]
    fn restart_rejects_missing_identity_or_non_shell_pid() {
        let current_pid = std::process::id();
        let missing = restart(current_pid, None).unwrap_err();
        assert!(
            format!("{missing}").contains("creation identity is required"),
            "the missing-identity gate must reject before any PID lookup: {missing}"
        );
        let wrong_pid = restart(current_pid, Some(1_700_000_000)).unwrap_err();
        assert!(
            format!("{wrong_pid}").contains("does not own the current session shell window"),
            "a non-shell pid must be rejected by the shell-window gate, not by a \
             seconds/ticks mismatch: {wrong_pid}"
        );
    }
}
