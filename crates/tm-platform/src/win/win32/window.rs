//! Windows, their messages and the callbacks that enumerate or watch them.
//!
//! A message parameter can be a pointer that the receiver follows, so sending
//! an arbitrary message is not a safe operation. The functions here either fix
//! the parameters to zero or belong to one message whose parameters they build.

use std::ops::{ControlFlow, Deref, RangeInclusive};
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{
    ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateWindowExW, DestroyWindow, DispatchMessageW, EnableMenuItem,
    EnumChildWindows, EnumWindows, FindWindowExW, FindWindowW, GWL_EXSTYLE, GWL_STYLE,
    GetSystemMenu, HMENU, MF_BYCOMMAND, MF_ENABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG,
    PM_REMOVE, PostMessageW, PostThreadMessageW, RegisterWindowMessageW, SC_CLOSE, SC_MAXIMIZE,
    SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, SEND_MESSAGE_TIMEOUT_FLAGS, SendMessageTimeoutW,
    SendMessageW, SetWindowLongPtrW, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
    WINDOW_EX_STYLE, WINDOW_STYLE, WINEVENT_OUTOFCONTEXT, WM_SYSCOMMAND, WNDENUMPROC,
};
use windows::core::{BOOL, PCWSTR, Result};

use super::api::{
    CreatePopupMenu, DestroyMenu, GetMessageW, GetWindowLongPtrW, IsWindow, PeekMessageW,
    SetMenuDefaultItem, TranslateMessage,
};
use super::module::{Library, own_instance};
use super::wide;

/// Runs `visit` for one window. `state` is the `&mut F` that [`enumerate`]
/// passed on.
unsafe extern "system" fn visit_window<F: FnMut(HWND) -> ControlFlow<()>>(
    hwnd: HWND,
    state: LPARAM,
) -> BOOL {
    // SAFETY: `enumerate` passes a pointer to its closure, which nothing else
    // uses until the enumeration returns.
    let visit = unsafe { &mut *(state.0 as *mut F) };
    BOOL::from(visit(hwnd).is_continue())
}

fn enumerate<F: FnMut(HWND) -> ControlFlow<()>>(
    mut visit: F,
    run: impl FnOnce(WNDENUMPROC, LPARAM) -> bool,
) -> bool {
    run(Some(visit_window::<F>), LPARAM(&raw mut visit as isize))
}

/// `EnumWindows`: every top-level window, topmost first. Whether the walk
/// reached the end.
pub fn enum_windows(visit: impl FnMut(HWND) -> ControlFlow<()>) -> bool {
    enumerate(visit, |callback, state| {
        // SAFETY: the callback fits the state, and both are used only during
        // this call.
        unsafe { EnumWindows(callback, state) }.is_ok()
    })
}

/// `EnumChildWindows`: every descendant of `parent`.
pub fn enum_child_windows(parent: HWND, visit: impl FnMut(HWND) -> ControlFlow<()>) {
    enumerate(visit, |callback, state| {
        // SAFETY: as in `enum_windows`.
        unsafe { EnumChildWindows(Some(parent), callback, state) }.as_bool()
    });
}

/// `EnumDisplayMonitors`: the monitors of the desktop, or `None` when Windows
/// cannot list them.
pub fn monitors() -> Option<Vec<HMONITOR>> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _clip: *mut RECT,
        state: LPARAM,
    ) -> BOOL {
        // SAFETY: the state is the `Vec` below, which nothing else uses until
        // the enumeration returns.
        unsafe { &mut *(state.0 as *mut Vec<HMONITOR>) }.push(monitor);
        BOOL(1)
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    let state = LPARAM(&raw mut monitors as isize);
    // SAFETY: the callback fits the state, and both are used only during this
    // call.
    unsafe { EnumDisplayMonitors(None, None, Some(collect), state) }
        .as_bool()
        .then_some(monitors)
}

/// The arguments: hook, event, window, object, child, thread, time.
pub type WinEventHandler = extern "system" fn(HWINEVENTHOOK, u32, HWND, i32, i32, u32, u32);

/// `SetWinEventHook` for a handler in this process, called by the message loop
/// of the calling thread. `thread` 0 watches all threads.
pub fn on_win_event(
    events: RangeInclusive<u32>,
    handler: WinEventHandler,
    thread: u32,
    flags: u32,
) -> HWINEVENTHOOK {
    // SAFETY: the handler is a safe function that lives as long as the
    // process. Out of context, Windows calls it on this thread only.
    unsafe {
        SetWinEventHook(
            *events.start(),
            *events.end(),
            None,
            Some(handler),
            0,
            thread,
            flags | WINEVENT_OUTOFCONTEXT,
        )
    }
}

/// A message taken from the queue of this thread.
///
/// Only the queue can produce one: `DispatchMessageW` calls the address inside
/// a `WM_TIMER` message, so a message that safe code made up must not get there.
#[derive(Debug, Clone, Copy)]
pub struct Message(MSG);

impl Message {
    /// `GetMessageW`: wait for the next message. `None` ends the loop
    /// (`WM_QUIT`, or a failure).
    pub fn wait() -> Option<Self> {
        let mut msg = MSG::default();
        (GetMessageW(&mut msg, None, 0, 0).0 > 0).then_some(Self(msg))
    }

    /// `PeekMessageW`: take the next message if there is one.
    pub fn take() -> Option<Self> {
        let mut msg = MSG::default();
        PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE)
            .as_bool()
            .then_some(Self(msg))
    }

    /// `TranslateMessage` and `DispatchMessageW`.
    pub fn dispatch(self) {
        let _ = TranslateMessage(&self.0);
        // SAFETY: the message comes from the queue, so Windows has checked its
        // timer callback and its window.
        unsafe { DispatchMessageW(&self.0) };
    }
}

impl Deref for Message {
    type Target = MSG;

    fn deref(&self) -> &MSG {
        &self.0
    }
}

/// `PostMessageW` with both parameters zero.
pub fn post(hwnd: HWND, message: u32) -> Result<()> {
    // SAFETY: the parameters are zero, so there is no pointer to follow. Every
    // window procedure here checks for that before it uses one.
    unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) }
}

/// `PostThreadMessageW` with a number for the message loop of `thread`. No
/// window procedure sees it.
pub fn post_to_thread(thread: u32, message: u32, value: usize) -> Result<()> {
    // SAFETY: a thread message reaches only the loop of that thread, which gets
    // a number and a zero, never a pointer.
    unsafe { PostThreadMessageW(thread, message, WPARAM(value), LPARAM(0)) }
}

/// `SendMessageTimeoutW` with both parameters zero. `false` with the reason in
/// `GetLastError`.
pub fn send_with_timeout(
    hwnd: HWND,
    message: u32,
    flags: SEND_MESSAGE_TIMEOUT_FLAGS,
    milliseconds: u32,
) -> bool {
    let mut answer = 0usize;
    // SAFETY: as in `post`; `answer` receives one pointer-sized number.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            message,
            WPARAM(0),
            LPARAM(0),
            flags,
            milliseconds,
            Some(&mut answer),
        )
    };
    sent.0 != 0
}

/// `SendMessageW` with both parameters zero: the answer of the window.
pub fn send(hwnd: HWND, message: u32) -> isize {
    // SAFETY: as in `post`.
    unsafe { SendMessageW(hwnd, message, None, None) }.0
}

/// `RegisterWindowMessageW`: the number of a named message, 0 on failure.
pub fn register_message(name: &str) -> u32 {
    let name = wide(name);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
}

/// The main taskbar, or a null handle while Explorer has none.
pub fn taskbar() -> HWND {
    // SAFETY: the class name is a static string.
    unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), None) }.unwrap_or_default()
}

/// A direct child of `parent` with the window class `class`.
pub fn find_child(parent: HWND, class: &str) -> Option<HWND> {
    let class = wide(class);
    // SAFETY: `class` is NUL-terminated and outlives the call.
    unsafe { FindWindowExW(Some(parent), None, PCWSTR(class.as_ptr()), None) }
        .ok()
        .filter(|child| !child.is_invalid())
}

/// Whether the main taskbar hides itself. Waits for Explorer.
pub fn taskbar_auto_hides() -> bool {
    let mut data = appbar_data();
    // SAFETY: `data` is initialized and carries its size.
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data) };
    state as u32 & ABS_AUTOHIDE != 0
}

/// Whether an auto-hide taskbar sits at `edge` (`ABE_*`) of the monitor with
/// the rectangle `monitor`. Waits for Explorer.
pub fn has_auto_hide_bar(edge: u32, monitor: RECT) -> bool {
    let mut data = APPBARDATA {
        uEdge: edge,
        rc: monitor,
        ..appbar_data()
    };
    // SAFETY: as in `taskbar_auto_hides`.
    unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) != 0 }
}

fn appbar_data() -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    }
}

/// Ask for one mouse-leave message for the client area, or for the title bar
/// and the borders.
pub fn track_mouse_leave(hwnd: HWND, nonclient: bool) -> Result<()> {
    let mut request = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: if nonclient {
            TME_LEAVE | TME_NONCLIENT
        } else {
            TME_LEAVE
        },
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: `request` is initialized and carries its size.
    unsafe { TrackMouseEvent(&mut request) }
}

/// Set the extended styles. The previous ones, 0 on failure.
pub fn set_extended_style(hwnd: HWND, style: isize) -> isize {
    // SAFETY: this index holds flags. Only other indexes hold a pointer or the
    // window procedure.
    unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style) }
}

/// Make the popup menus of this process light or dark.
///
/// There is no supported API for this. Windows themes menus from a
/// PROCESS-wide preference that Explorer sets through two undocumented
/// uxtheme exports available by ordinal only: 135 `SetPreferredAppMode` and
/// 136 `FlushMenuThemes`. muda's `MenuTheme` is no substitute — it documents
/// itself as affecting the menu BAR of a window, not popup or context menus.
///
/// Everything here fails soft: a missing export or an older Windows simply
/// leaves the menu in its default (light) colors.
pub fn set_popup_menu_theme(dark: bool) {
    /// `PreferredAppMode`: 0 Default, 1 AllowDark, 2 ForceDark, 3 ForceLight.
    /// Force rather than allow, because the app's own theme setting may
    /// deliberately disagree with the system one.
    const FORCE_DARK: i32 = 2;
    const FORCE_LIGHT: i32 = 3;

    type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemes = unsafe extern "system" fn();
    static UXTHEME: OnceLock<Option<(SetPreferredAppMode, FlushMenuThemes)>> = OnceLock::new();
    let exports = *UXTHEME.get_or_init(|| {
        let uxtheme = Library::load_system("uxtheme.dll").ok()?;
        // SAFETY: undocumented, but the numbers and the signatures have not
        // changed since Windows 10 1903, and Explorer depends on them.
        unsafe { Some((uxtheme.export_ordinal(135)?, uxtheme.export_ordinal(136)?)) }
    });
    if let Some((set_preferred_app_mode, flush_menu_themes)) = exports {
        // SAFETY: the signatures are those above, and neither takes a pointer.
        unsafe {
            set_preferred_app_mode(if dark { FORCE_DARK } else { FORCE_LIGHT });
            flush_menu_themes();
        }
    }
}

/// Suppress the legacy GDI caption drawing on `hwnd` (`SetWindowThemeAttribute`
/// with `WTA_NONCLIENT`): no drawn caption, icon, system menu or mirrored help
/// button, so uxtheme never paints native chrome behind a strip the app draws
/// itself. The DWM-composed frame — borders, shadow, rounded corners — is not
/// affected; those are maintained from the default window procedure.
///
/// The attribute takes a `WTA_OPTIONS` struct — the flags and the mask of
/// flags to change — not a bare flags word: passing the `u32` alone, with its
/// own 4-byte size, made the call fail with `E_INVALIDARG` on every window, so
/// nothing was ever suppressed. Note the flags hide the title text and icon,
/// not the Min/Max/Close buttons; those stay off through the hit-test codes
/// and the clipped non-client paint in `win/titlebar.rs`.
///
/// Best-effort: returns whether Windows accepted the attribute; a window that
/// rejects it simply keeps its default non-client drawing.
pub fn suppress_nonclient_caption_drawing(hwnd: HWND) -> bool {
    use windows::Win32::UI::Controls::{
        SetWindowThemeAttribute, WTA_NONCLIENT, WTA_OPTIONS, WTNCA_NODRAWCAPTION, WTNCA_NODRAWICON,
        WTNCA_NOMIRRORHELP, WTNCA_NOSYSMENU,
    };
    let flags = WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON | WTNCA_NOSYSMENU | WTNCA_NOMIRRORHELP;
    let options = WTA_OPTIONS {
        dwFlags: flags,
        dwMask: flags,
    };
    // SAFETY: `options` is the `WTA_OPTIONS` struct the attribute takes, and
    // the size passed is its own.
    unsafe {
        SetWindowThemeAttribute(
            hwnd,
            WTA_NONCLIENT,
            std::ptr::from_ref(&options).cast(),
            std::mem::size_of_val(&options) as u32,
        )
        .is_ok()
    }
}

/// Set or clear bits of the window's `GWL_STYLE`.
pub fn change_style(hwnd: HWND, bits: WINDOW_STYLE, on: bool) {
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
    let bits = bits.0 as isize;
    let wanted = if on { style | bits } else { style & !bits };
    if wanted != style {
        // SAFETY: the style is a set of flags, not a pointer.
        let _ = unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, wanted) };
    }
}

/// The window's own system menu. Windows answers only while the window has
/// `WS_SYSMENU`; the menu itself outlives the style.
pub fn system_menu(hwnd: HWND) -> Option<HMENU> {
    // SAFETY: takes a handle and a flag; the menu stays the window's.
    let menu = unsafe { GetSystemMenu(hwnd, false) };
    (!menu.is_invalid()).then_some(menu)
}

/// Show `menu`, from [`system_menu`], at a screen position and post the chosen
/// command to the window.
pub fn run_system_menu(hwnd: HWND, menu: HMENU, at: POINT, flags: u32, maximized: bool) {
    for (command, enabled) in [
        (SC_RESTORE, maximized),
        (SC_MOVE, !maximized),
        (SC_SIZE, !maximized),
        (SC_MINIMIZE, true),
        (SC_MAXIMIZE, !maximized),
        (SC_CLOSE, true),
    ] {
        let state = if enabled { MF_ENABLED } else { MF_GRAYED };
        // SAFETY: takes a menu handle and numbers.
        let _ = unsafe { EnableMenuItem(menu, command, MF_BYCOMMAND | state) };
    }
    let _ = SetMenuDefaultItem(menu, SC_CLOSE, 0);
    let flags = TPM_RETURNCMD.0 | flags;
    // SAFETY: takes handles and numbers; the area to keep free is absent.
    let chosen = unsafe { TrackPopupMenuEx(menu, flags, at.x, at.y, hwnd, None) }.0;
    if chosen != 0 {
        // SAFETY: a system command carries numbers; no pointer is involved.
        let _ = unsafe {
            PostMessageW(
                Some(hwnd),
                WM_SYSCOMMAND,
                WPARAM(chosen as usize),
                LPARAM(0),
            )
        };
    }
}

/// A context menu whose entries answer with their number.
pub struct PopupMenu(HMENU);

impl PopupMenu {
    pub fn new() -> Result<Self> {
        CreatePopupMenu().map(Self)
    }

    /// Append an entry with the number `id`, which must not be 0: that means
    /// "nothing chosen".
    pub fn add(&self, id: u32, text: &str) {
        let text = wide(text);
        // SAFETY: `text` is NUL-terminated and copied by the call.
        let _ = unsafe { AppendMenuW(self.0, MF_STRING, id as usize, PCWSTR(text.as_ptr())) };
    }

    pub fn add_separator(&self) {
        // SAFETY: a separator has no text.
        let _ = unsafe { AppendMenuW(self.0, MF_SEPARATOR, 0, PCWSTR::null()) };
    }

    /// Draw the entry `id` as the default one.
    pub fn set_default(&self, id: u32) {
        let _ = SetMenuDefaultItem(self.0, id, 0);
    }

    /// Show the menu and wait for a choice: its number, or 0.
    pub fn choose(&self, owner: HWND, flags: u32, at: POINT) -> i32 {
        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON).0 | flags;
        // SAFETY: takes handles and numbers; the area to keep free is absent.
        unsafe { TrackPopupMenuEx(self.0, flags, at.x, at.y, owner, None) }.0
    }
}

impl Drop for PopupMenu {
    fn drop(&mut self) {
        let _ = DestroyMenu(self.0);
    }
}

/// What [`OwnedWindow::create`] makes; the program itself is the instance.
#[derive(Default)]
pub struct WindowSpec<'a> {
    pub class: &'a str,
    pub title: &'a str,
    pub ex_style: WINDOW_EX_STYLE,
    pub style: WINDOW_STYLE,
    /// Left, top, width and height.
    pub place: [i32; 4],
    /// The owner of a popup, the parent of a child window.
    pub owner: Option<HWND>,
}

/// A window that is destroyed with its owner. It cannot leave the thread that
/// created it, the only one allowed to destroy it.
#[derive(Debug)]
pub struct OwnedWindow(HWND);

impl OwnedWindow {
    pub fn create(spec: &WindowSpec) -> Result<Self> {
        let class = wide(spec.class);
        let title = wide(spec.title);
        let [left, top, width, height] = spec.place;
        // SAFETY: both strings are NUL-terminated and outlive the call. The
        // creation parameter is null, which every window class accepts.
        unsafe {
            CreateWindowExW(
                spec.ex_style,
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                spec.style,
                left,
                top,
                width,
                height,
                spec.owner,
                None,
                Some(own_instance()),
                None,
            )
        }
        .map(Self)
    }

    pub fn hwnd(&self) -> HWND {
        self.0
    }

    /// Give up ownership; somebody else destroys the window.
    pub fn into_raw(self) -> HWND {
        std::mem::ManuallyDrop::new(self).0
    }
}

impl Drop for OwnedWindow {
    fn drop(&mut self) {
        // Its owner may have taken the window down already.
        if IsWindow(Some(self.0)).as_bool() {
            // SAFETY: this value created the window on this thread and is the
            // only one that destroys it.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::win32::api::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{WM_APP, WM_TIMER, WS_CHILD, WS_POPUP};

    fn window(style: WINDOW_STYLE, owner: Option<HWND>) -> OwnedWindow {
        OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style,
            place: [0, 0, 10, 10],
            owner,
            ..Default::default()
        })
        .expect("window")
    }

    #[test]
    fn enumeration_sees_windows_and_stops_on_request() {
        let popup = window(WS_POPUP, None);
        let mut seen = false;
        assert!(enum_windows(|hwnd| {
            seen |= hwnd == popup.hwnd();
            ControlFlow::Continue(())
        }));
        assert!(seen);

        let mut visited = 0;
        assert!(!enum_windows(|_| {
            visited += 1;
            ControlFlow::Break(())
        }));
        assert_eq!(visited, 1);

        let child = window(WS_CHILD, Some(popup.hwnd()));
        let mut children = Vec::new();
        enum_child_windows(popup.hwnd(), |hwnd| {
            children.push(hwnd);
            ControlFlow::Continue(())
        });
        assert_eq!(children, [child.hwnd()]);
    }

    /// The owner takes its windows down with it; the handle of the owned one
    /// must then be left alone.
    #[test]
    fn a_window_destroyed_by_its_owner_is_not_destroyed_again() {
        let owner = window(WS_POPUP, None);
        let owned = window(WS_POPUP, Some(owner.hwnd()));
        let hwnd = owned.hwnd();
        drop(owner);
        assert!(!IsWindow(Some(hwnd)).as_bool());
        drop(owned);
    }

    #[test]
    fn posted_thread_messages_arrive_in_order() {
        while Message::take().is_some() {}
        let thread = GetCurrentThreadId();
        post_to_thread(thread, WM_APP + 1, 7).expect("post");
        post_to_thread(thread, WM_APP + 2, 0).expect("post");
        let first = Message::take().expect("first message");
        assert_eq!((first.message, first.wParam.0), (WM_APP + 1, 7));
        first.dispatch();
        assert_eq!(Message::take().map(|msg| msg.message), Some(WM_APP + 2));
        // A timer message without a callback only reaches the window.
        post(window(WS_POPUP, None).hwnd(), WM_TIMER).expect("post");
    }

    /// Regression: `SetWindowThemeAttribute(WTA_NONCLIENT)` reads a
    /// `WTA_OPTIONS` struct (flags plus mask), not a bare flags word — the
    /// 4-byte `u32` the call used to be given failed with `E_INVALIDARG`
    /// every time, so the legacy GDI caption was never actually suppressed.
    #[test]
    fn nonclient_caption_suppression_is_accepted() {
        use windows::Win32::UI::Controls::IsThemeActive;
        use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;

        // SAFETY: takes no arguments and has no preconditions.
        if !unsafe { IsThemeActive() }.as_bool() {
            // Classic theme: there are no theme attributes to set.
            return;
        }
        let window = window(WS_OVERLAPPEDWINDOW, None);
        assert!(suppress_nonclient_caption_drawing(window.hwnd()));
    }
}
