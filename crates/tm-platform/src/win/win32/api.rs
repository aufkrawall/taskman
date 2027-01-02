//! Win32 functions without a memory-safety precondition, as safe functions.
//!
//! See the parent module for the rule that admits a function here.

#![allow(non_snake_case)] // the Win32 names are the documentation

use windows::Win32::Foundation::{
    COLORREF, FILETIME, HANDLE, HWND, POINT, RECT, WAIT_EVENT, WIN32_ERROR,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, HBRUSH, HDC, HMONITOR, MONITOR_FROM_FLAGS, MONITORINFO,
    MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_TYPE};
use windows::Win32::System::SystemInformation::SYSTEM_INFO;
use windows::Win32::System::Threading::{
    IO_COUNTERS, PROCESS_CREATION_FLAGS, PROCESSOR_FEATURE_ID, THREAD_PRIORITY,
};
use windows::Win32::UI::Accessibility::HWINEVENTHOOK;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS, DPI_AWARENESS_CONTEXT};
use windows::Win32::UI::Shell::QUERY_USER_NOTIFICATION_STATE;
use windows::Win32::UI::WindowsAndMessaging::{
    GET_ANCESTOR_FLAGS, GET_WINDOW_CMD, HHOOK, HMENU, LAYERED_WINDOW_ATTRIBUTES_FLAGS, MSG,
    PEEK_MESSAGE_REMOVE_TYPE, QUEUE_STATUS_FLAGS, SET_WINDOW_POS_FLAGS, SHOW_WINDOW_CMD,
    SYSTEM_METRICS_INDEX, WINDOW_LONG_PTR_INDEX, WINDOW_MESSAGE_FILTER_ACTION,
};
use windows::core::{BOOL, GUID, PCWSTR, Result};

/// Define safe functions that forward to the Win32 function of the same name.
macro_rules! forward {
    ($($module:path { $(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)+ })+) => {
        $($(
            #[doc = concat!("`", stringify!($name), "`, see the module documentation.")]
            pub fn $name($($arg: $ty),*) $(-> $ret)? {
                // SAFETY: none of these functions has a memory-safety
                // precondition beyond valid pointers, and every pointer here
                // comes from a reference or a slice:
                // * Handles are indices that the kernel validates on each
                //   call. A stale or invalid one yields an error or acts on
                //   another object of this process, never on memory.
                // * Output references are written with exactly their type.
                unsafe {
                    use $module as win32;
                    win32::$name($($arg),*)
                }
            }
        )+)+
    };
}

forward! {
    windows::Win32::Foundation {
        fn GetLastError() -> WIN32_ERROR;
        fn SetLastError(code: WIN32_ERROR);
    }
    windows::Win32::Globalization {
        fn GetUserDefaultLocaleName(name: &mut [u16]) -> i32;
        fn GetUserDefaultUILanguage() -> u16;
    }
    windows::Win32::Graphics::Gdi {
        fn CreateCompatibleDC(dc: Option<HDC>) -> HDC;
        fn CreateSolidBrush(color: COLORREF) -> HBRUSH;
        fn FillRect(dc: HDC, rect: &RECT, brush: HBRUSH) -> i32;
        fn MonitorFromRect(rect: &RECT, flags: MONITOR_FROM_FLAGS) -> HMONITOR;
        fn MonitorFromWindow(hwnd: HWND, flags: MONITOR_FROM_FLAGS) -> HMONITOR;
        fn ClientToScreen(hwnd: HWND, point: &mut POINT) -> BOOL;
        fn ScreenToClient(hwnd: HWND, point: &mut POINT) -> BOOL;
    }
    windows::Win32::Storage::FileSystem {
        fn GetFileInformationByHandle(
            file: HANDLE, information: &mut BY_HANDLE_FILE_INFORMATION
        ) -> Result<()>;
        fn GetFileSizeEx(file: HANDLE, size: &mut i64) -> Result<()>;
        fn GetFileType(file: HANDLE) -> FILE_TYPE;
    }
    windows::Win32::System::Com {
        fn CoCreateGuid() -> Result<GUID>;
    }
    windows::Win32::System::Pipes {
        fn GetNamedPipeClientProcessId(pipe: HANDLE, pid: &mut u32) -> Result<()>;
        fn GetNamedPipeServerProcessId(pipe: HANDLE, pid: &mut u32) -> Result<()>;
    }
    windows::Win32::System::RemoteDesktop {
        fn ProcessIdToSessionId(pid: u32, session: &mut u32) -> Result<()>;
    }
    windows::Win32::System::SystemInformation {
        fn GetSystemDirectoryW(path: Option<&mut [u16]>) -> u32;
        fn GetSystemInfo(info: &mut SYSTEM_INFO);
        fn GetSystemWindowsDirectoryW(path: Option<&mut [u16]>) -> u32;
        fn GetTickCount64() -> u64;
        fn GetWindowsDirectoryW(path: Option<&mut [u16]>) -> u32;
    }
    windows::Win32::System::Threading {
        fn AttachThreadInput(from: u32, to: u32, attach: bool) -> BOOL;
        fn GetCurrentProcess() -> HANDLE;
        fn GetCurrentThread() -> HANDLE;
        fn GetCurrentThreadId() -> u32;
        fn GetExitCodeProcess(process: HANDLE, code: &mut u32) -> Result<()>;
        fn GetExitCodeThread(thread: HANDLE, code: &mut u32) -> Result<()>;
        fn GetPriorityClass(process: HANDLE) -> u32;
        fn GetProcessAffinityMask(
            process: HANDLE, process_mask: &mut usize, system_mask: &mut usize
        ) -> Result<()>;
        fn GetProcessDEPPolicy(process: HANDLE, flags: &mut u32, permanent: &mut BOOL) -> Result<()>;
        fn GetProcessHandleCount(process: HANDLE, count: &mut u32) -> Result<()>;
        fn GetProcessId(process: HANDLE) -> u32;
        fn GetProcessIdOfThread(thread: HANDLE) -> u32;
        fn GetProcessIoCounters(process: HANDLE, counters: &mut IO_COUNTERS) -> Result<()>;
        fn GetProcessTimes(
            process: HANDLE, creation: &mut FILETIME, exit: &mut FILETIME,
            kernel: &mut FILETIME, user: &mut FILETIME
        ) -> Result<()>;
        fn GetThreadTimes(
            thread: HANDLE, creation: &mut FILETIME, exit: &mut FILETIME,
            kernel: &mut FILETIME, user: &mut FILETIME
        ) -> Result<()>;
        fn IsProcessCritical(process: HANDLE, critical: &mut BOOL) -> Result<()>;
        fn IsProcessorFeaturePresent(feature: PROCESSOR_FEATURE_ID) -> BOOL;
        fn IsWow64Process(process: HANDLE, wow64: &mut BOOL) -> Result<()>;
        fn ReleaseMutex(mutex: HANDLE) -> Result<()>;
        fn ResetEvent(event: HANDLE) -> Result<()>;
        fn SetEvent(event: HANDLE) -> Result<()>;
        fn SetPriorityClass(process: HANDLE, class: PROCESS_CREATION_FLAGS) -> Result<()>;
        fn SetProcessAffinityMask(process: HANDLE, mask: usize) -> Result<()>;
        fn SetThreadPriority(thread: HANDLE, priority: THREAD_PRIORITY) -> Result<()>;
        fn TerminateProcess(process: HANDLE, code: u32) -> Result<()>;
        fn WaitForSingleObject(object: HANDLE, milliseconds: u32) -> WAIT_EVENT;
    }
    windows::Win32::System::WindowsProgramming {
        fn QueryThreadCycleTime(thread: HANDLE, cycles: &mut u64) -> Result<()>;
    }
    windows::Win32::System::Console {
        fn AttachConsole(process: u32) -> Result<()>;
    }
    windows::Win32::UI::Accessibility {
        fn UnhookWinEvent(hook: HWINEVENTHOOK) -> BOOL;
    }
    windows::Win32::UI::HiDpi {
        fn GetAwarenessFromDpiAwarenessContext(context: DPI_AWARENESS_CONTEXT) -> DPI_AWARENESS;
        fn GetDpiForWindow(hwnd: HWND) -> u32;
        fn GetSystemMetricsForDpi(index: SYSTEM_METRICS_INDEX, dpi: u32) -> i32;
        fn GetThreadDpiAwarenessContext() -> DPI_AWARENESS_CONTEXT;
        fn SetThreadDpiAwarenessContext(context: DPI_AWARENESS_CONTEXT) -> DPI_AWARENESS_CONTEXT;
    }
    windows::Win32::UI::Shell {
        fn SHQueryUserNotificationState() -> Result<QUERY_USER_NOTIFICATION_STATE>;
    }
    windows::Win32::UI::Input::KeyboardAndMouse {
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetFocus() -> HWND;
        fn SetFocus(hwnd: Option<HWND>) -> Result<HWND>;
    }
    windows::Win32::UI::WindowsAndMessaging {
        fn AllowSetForegroundWindow(pid: u32) -> Result<()>;
        fn BringWindowToTop(hwnd: HWND) -> Result<()>;
        fn CreatePopupMenu() -> Result<HMENU>;
        fn DeregisterShellHookWindow(hwnd: HWND) -> BOOL;
        fn DestroyMenu(menu: HMENU) -> Result<()>;
        fn GetAncestor(hwnd: HWND, flags: GET_ANCESTOR_FLAGS) -> HWND;
        fn GetClassNameW(hwnd: HWND, name: &mut [u16]) -> i32;
        fn GetClientRect(hwnd: HWND, rect: &mut RECT) -> Result<()>;
        fn GetCursorPos(point: &mut POINT) -> Result<()>;
        fn GetDesktopWindow() -> HWND;
        fn GetForegroundWindow() -> HWND;
        fn GetMessageW(message: &mut MSG, hwnd: Option<HWND>, first: u32, last: u32) -> BOOL;
        fn GetShellWindow() -> HWND;
        fn GetSystemMetrics(index: SYSTEM_METRICS_INDEX) -> i32;
        fn GetWindow(hwnd: HWND, command: GET_WINDOW_CMD) -> Result<HWND>;
        fn GetWindowLongPtrW(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> isize;
        fn GetWindowRect(hwnd: HWND, rect: &mut RECT) -> Result<()>;
        fn InternalGetWindowText(hwnd: HWND, text: &mut [u16]) -> i32;
        fn IsChild(parent: HWND, hwnd: HWND) -> BOOL;
        fn IsHungAppWindow(hwnd: HWND) -> BOOL;
        fn IsIconic(hwnd: HWND) -> BOOL;
        fn IsWindow(hwnd: Option<HWND>) -> BOOL;
        fn IsWindowVisible(hwnd: HWND) -> BOOL;
        fn IsZoomed(hwnd: HWND) -> BOOL;
        fn KillTimer(hwnd: Option<HWND>, id: usize) -> Result<()>;
        fn MsgWaitForMultipleObjects(
            handles: Option<&[HANDLE]>, all: bool, milliseconds: u32, wake: QUEUE_STATUS_FLAGS
        ) -> WAIT_EVENT;
        fn PeekMessageW(
            message: &mut MSG, hwnd: Option<HWND>, first: u32, last: u32,
            remove: PEEK_MESSAGE_REMOVE_TYPE
        ) -> BOOL;
        fn PostQuitMessage(code: i32);
        fn RegisterShellHookWindow(hwnd: HWND) -> BOOL;
        fn SetForegroundWindow(hwnd: HWND) -> BOOL;
        fn SetMenuDefaultItem(menu: HMENU, item: u32, by_position: u32) -> Result<()>;
        fn SetWindowPos(
            hwnd: HWND, after: Option<HWND>, x: i32, y: i32, width: i32, height: i32,
            flags: SET_WINDOW_POS_FLAGS
        ) -> Result<()>;
        fn ShowWindow(hwnd: HWND, command: SHOW_WINDOW_CMD) -> BOOL;
        fn ShowWindowAsync(hwnd: HWND, command: SHOW_WINDOW_CMD) -> BOOL;
        fn TranslateMessage(message: &MSG) -> BOOL;
        fn UnhookWindowsHookEx(hook: HHOOK) -> Result<()>;
        fn WindowFromPoint(point: POINT) -> HWND;
    }
}

/// `GetWindowThreadProcessId`: the thread, and through `pid` the process.
pub fn GetWindowThreadProcessId(hwnd: HWND, pid: Option<&mut u32>) -> u32 {
    let pid = pid.map(std::ptr::from_mut);
    // SAFETY: `pid` is absent or a live reference; the window is validated.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, pid) }
}

/// `ClipCursor`: confine the pointer to `rect`, or release it.
pub fn ClipCursor(rect: Option<&RECT>) -> Result<()> {
    let rect = rect.map(std::ptr::from_ref);
    // SAFETY: `rect` is absent or a live reference.
    unsafe { windows::Win32::UI::WindowsAndMessaging::ClipCursor(rect) }
}

/// `InvalidateRect`: mark `rect`, or the whole client area, for repainting.
pub fn InvalidateRect(hwnd: Option<HWND>, rect: Option<&RECT>, erase: bool) -> BOOL {
    let rect = rect.map(std::ptr::from_ref);
    // SAFETY: `rect` is absent or a live reference.
    unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, rect, erase) }
}

/// `GetUpdateRect` without the optional outputs.
pub fn GetUpdateRect(hwnd: HWND, rect: Option<&mut RECT>, erase: bool) -> BOOL {
    let rect = rect.map(std::ptr::from_mut);
    // SAFETY: `rect` is absent or a live reference.
    unsafe { windows::Win32::Graphics::Gdi::GetUpdateRect(hwnd, rect, erase) }
}

/// `GetLayeredWindowAttributes`.
pub fn GetLayeredWindowAttributes(
    hwnd: HWND,
    key: Option<&mut COLORREF>,
    alpha: Option<&mut u8>,
    flags: Option<&mut LAYERED_WINDOW_ATTRIBUTES_FLAGS>,
) -> Result<()> {
    // SAFETY: every output is absent or a live reference of its own type.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetLayeredWindowAttributes(
            hwnd,
            key.map(std::ptr::from_mut),
            alpha.map(std::ptr::from_mut),
            flags.map(std::ptr::from_mut),
        )
    }
}

/// `ChangeWindowMessageFilterEx` without the optional result structure.
pub fn ChangeWindowMessageFilterEx(
    hwnd: HWND,
    message: u32,
    action: WINDOW_MESSAGE_FILTER_ACTION,
) -> Result<()> {
    // SAFETY: the only pointer argument is absent.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::ChangeWindowMessageFilterEx(
            hwnd, message, action, None,
        )
    }
}

/// `SetTimer` that posts `WM_TIMER`. The variant with a callback is left out:
/// it calls an address the caller supplies.
pub fn SetTimer(hwnd: Option<HWND>, id: usize, milliseconds: u32) -> usize {
    // SAFETY: there is no callback, so the timer only posts messages.
    unsafe { windows::Win32::UI::WindowsAndMessaging::SetTimer(hwnd, id, milliseconds, None) }
}

/// `GetMonitorInfoW` for the plain [`MONITORINFO`].
///
/// The structure carries its own size, so the caller never gets to set it.
pub fn GetMonitorInfoW(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `cbSize` matches the structure that is written.
    unsafe { windows::Win32::Graphics::Gdi::GetMonitorInfoW(monitor, &mut info) }
        .as_bool()
        .then_some(info)
}

/// `GetMonitorInfoW` for the structure that also names the device.
pub fn GetMonitorInfoExW(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `cbSize` announces the larger structure, and the pointer covers
    // all of it.
    unsafe { windows::Win32::Graphics::Gdi::GetMonitorInfoW(monitor, (&raw mut info).cast()) }
        .as_bool()
        .then_some(info)
}

/// The current mode of a display device named by [`GetMonitorInfoExW`], or of
/// the primary one.
pub fn current_display_settings(device: Option<&[u16; 32]>) -> Option<DEVMODEW> {
    if device.is_some_and(|name| !name.contains(&0)) {
        return None;
    }
    let name = device.map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr()));
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `name` is null or NUL-terminated (checked above), and `mode`
    // carries its own size.
    unsafe {
        windows::Win32::Graphics::Gdi::EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode)
    }
    .as_bool()
    .then_some(mode)
}
