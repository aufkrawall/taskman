//! Native Windows 11 integrated title bar (`WM_NCCALCSIZE` + `WM_NCHITTEST` +
//! `DwmExtendFrameIntoClientArea`).
//!
//! Keeps native rounded corners, drop shadow, resize borders, Aero Snap, and
//! Windows 11 Snap Layouts (via `HTMAXBUTTON`), while extending the client
//! area to the very top edge so the app icon, title, search box, and caption
//! buttons all share a single seamless row.
//!
//! The caption buttons are painted by egui but hit-tested by Windows, and that
//! split is where the hover has to be careful:
//!
//! * A caption button is a *non-client* area, so none of its mouse messages
//!   reaches egui. A hover the app has to paint therefore needs its own wake
//!   (`Wake`), or the highlight waits for whatever repaints next.
//! * A caption button is also where the cursor *leaves* the window: the
//!   buttons sit in the top-right corner, so the way out of the window usually
//!   starts on one. Nothing else tells this window the cursor is gone — winit
//!   only tracks the client area, and `WM_NCMOUSEMOVE` is swallowed below, so
//!   `DefWindowProc` never registers for it either — hence the explicit
//!   `TrackMouseEvent(TME_NONCLIENT)` registration. Without it the last
//!   highlight stays painted (Close in red) and a half-finished press stays
//!   armed after the cursor is gone.
//! * The hover is resolved from the **cursor's current position**, never from
//!   the last shell message. A cached value outlives a hide or a minimize and
//!   is then painted into the first frame of the next show — the close button
//!   flashing red over a window nobody has moved the cursor into yet.
//! * Whether the frame is *active* is the same kind of non-client fact:
//!   `WM_NCACTIVATE` is what a native caption dims its title on, and egui's own
//!   focus flag is a poor stand-in (it is the thing `sync_foreground_focus`
//!   exists to repair, and it ignores a popup the window owns). The subclass
//!   records it and wakes the app on a change, so the title greys out as soon
//!   as another window takes over.
//!
//! The app's dialogs and menus can reach into the title bar in a small window.
//! The app publishes where they do ([`update_overlays`]), and those spots are
//! ordinary client area: whatever is painted on top gets the click.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABS_AUTOHIDE,
    APPBARDATA, DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClientRect, GetCursorPos, GetForegroundWindow, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTCLOSE, HTLEFT, HTMAXBUTTON, HTMINBUTTON, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, IsIconic, IsWindowVisible, IsZoomed, NCCALCSIZE_PARAMS, PostMessageW,
    SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME, SPI_SETWORKAREA, SW_MAXIMIZE, SW_MINIMIZE,
    SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetWindowPos, ShowWindow, WM_ACTIVATE, WM_CLOSE, WM_DISPLAYCHANGE, WM_NCACTIVATE,
    WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE,
    WM_NCMOUSEMOVE, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WindowFromPoint,
};
use windows::core::{s, w};

const SUBCLASS_ID: usize = 0x544D_5442; // "TMTB"

/// What a maximized window leaves free along an auto-hide taskbar, in pixels:
/// the width of the strip the hidden taskbar keeps on screen.
const AUTO_HIDE_STRIP: i32 = 2;

/// Called whenever the caption hover changes.
///
/// Expected to be something like `egui::Context::request_repaint`: thread-safe,
/// and safe to call while the app holds nothing.
type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionButton {
    Minimize = 1,
    Maximize = 2,
    Close = 3,
}

impl CaptionButton {
    fn code(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TitlebarLayout {
    /// Height of the unified top bar in egui points.
    pub bar_height: f32,
    /// Pixels per egui point (`ui.ctx().pixels_per_point()`), combining DPI
    /// scaling and the app's UI zoom factor.
    pub ppp: f32,
    /// `[min_x, min_y, max_x, max_y]` in egui point client coordinates.
    pub search_rect: Option<[f32; 4]>,
    pub min_btn: Option<[f32; 4]>,
    pub max_btn: Option<[f32; 4]>,
    pub close_btn: Option<[f32; 4]>,
}

/// Everything the subclass remembers about the window it is installed on.
struct State {
    hwnd: isize,
    wake: Option<Wake>,
    /// The geometry the app published on its last frame; `None` until then,
    /// when no caption button can be hit yet.
    layout: Option<TitlebarLayout>,
    /// Where dialogs and menus cover the title bar, as in [`TitlebarLayout`].
    overlays: Vec<[f32; 4]>,
    /// The caption button the last resolve found under the cursor — that is,
    /// what the app painted, and therefore what a change is measured against.
    hovered: u8,
    /// The caption button a non-client button-down started on.
    pressed: u8,
    /// A `WM_NCMOUSELEAVE` registration is outstanding. The system delivers it
    /// once and forgets the request, so it has to be renewed after each leave.
    leave_tracked: bool,
    /// The frame is the active one (`WM_NCACTIVATE`). `true` while nothing is
    /// installed, so a window without this title bar never looks inactive.
    active: bool,
}

impl State {
    const fn new() -> Self {
        State {
            hwnd: 0,
            wake: None,
            layout: None,
            overlays: Vec::new(),
            hovered: 0,
            pressed: 0,
            leave_tracked: false,
            active: true,
        }
    }

    /// Record the frame's activation; whether it differs from what was last
    /// recorded, which is what the app has to be woken for.
    fn set_active(&mut self, active: bool) -> bool {
        std::mem::replace(&mut self.active, active) != active
    }

    /// Whether a non-client mouse-leave registration has to be made now, and
    /// if so, consider it made: one request stays outstanding until it fires.
    fn take_leave_registration(&mut self) -> bool {
        !std::mem::replace(&mut self.leave_tracked, true)
    }

    /// The cursor left the non-client area (or the window): the hover is
    /// re-resolved by the caller, and a press that began on a button does not
    /// survive the cursor leaving it — releasing over a button later must not
    /// complete a click that started elsewhere. The registration is spent.
    fn nonclient_left(&mut self) {
        self.pressed = 0;
        self.leave_tracked = false;
    }
}

static INSTALLED: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State::new());

#[repr(C)]
struct Margins {
    cx_left_width: i32,
    cx_right_width: i32,
    cy_top_height: i32,
    cy_bottom_height: i32,
}

type DwmExtendFrameFn = unsafe extern "system" fn(HWND, *const Margins) -> i32;

fn dwm_extend_frame_fn() -> Option<DwmExtendFrameFn> {
    static FN: OnceLock<Option<DwmExtendFrameFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("dwmapi.dll")).ok()?;
        let proc = GetProcAddress(lib, s!("DwmExtendFrameIntoClientArea"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            DwmExtendFrameFn,
        >(proc))
    })
}

pub fn is_active() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

/// Whether the window's frame is the active one, as a native caption would
/// draw it: `false` while another window (or none) has the foreground.
pub fn window_active() -> bool {
    tm_core::sync::lock(&STATE).active
}

pub fn update_layout(layout: TitlebarLayout) {
    tm_core::sync::lock(&STATE).layout = Some(layout);
}

/// Publish the dialogs and menus that reach into the title bar, as
/// `[min_x, min_y, max_x, max_y]` in egui points.
pub fn update_overlays(overlays: Vec<[f32; 4]>) {
    tm_core::sync::lock(&STATE).overlays = overlays;
}

/// The caption button the cursor is over right now.
///
/// Resolved from the cursor instead of read back from the last
/// `WM_NCMOUSEMOVE`: the answer has to be true for the frame that asks, and a
/// value cached across a hide, a minimize or an activation change is how a
/// window comes back showing a button the cursor is nowhere near.
pub fn hovered_button() -> Option<CaptionButton> {
    let hwnd = tm_core::sync::lock(&STATE).hwnd;
    if hwnd == 0 {
        return None;
    }
    let hovered = resolve_hover(HWND(hwnd as *mut _));
    // What this frame paints is what the next change is measured against, so a
    // later message neither re-wakes for a value already on screen nor misses
    // one that is not.
    tm_core::sync::lock(&STATE).hovered = code_of(hovered);
    hovered
}

pub fn install(hwnd_raw: isize, wake: Wake) {
    if hwnd_raw == 0 || INSTALLED.load(Ordering::Relaxed) {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    let ok = unsafe { SetWindowSubclass(hwnd, Some(titlebar_subclass_proc), SUBCLASS_ID, 0) };
    if !ok.as_bool() {
        return;
    }
    INSTALLED.store(true, Ordering::Relaxed);
    {
        let mut state = tm_core::sync::lock(&STATE);
        state.hwnd = hwnd_raw;
        state.wake = Some(wake);
        // Nothing is hovered or pressed on a window that has just been
        // installed: both are facts about the cursor, re-resolved on the next
        // frame and on the next message.
        state.hovered = 0;
        state.pressed = 0;
        state.leave_tracked = false;
        // `WM_NCACTIVATE` only reports changes, and the window may already be
        // foreground (or not) by the time the subclass goes in.
        state.active = unsafe { GetForegroundWindow() } == hwnd;
    }

    // Extend the DWM frame 1 px into the top edge so Windows 11 keeps rounded
    // corners, drop shadow, and the subtle border around the client area.
    if let Some(extend) = dwm_extend_frame_fn() {
        let margins = Margins {
            cx_left_width: 0,
            cx_right_width: 0,
            cy_top_height: 1,
            cy_bottom_height: 0,
        };
        unsafe {
            let _ = extend(hwnd, &margins);
        }
    }

    recalculate_frame(hwnd);
}

/// Make Windows ask for the client area again (`WM_NCCALCSIZE`).
fn recalculate_frame(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
    }
}

/// The screen edges with an auto-hide taskbar on the monitor of `window`, as
/// `[left, top, right, bottom]`.
fn auto_hide_edges(window: &RECT) -> [bool; 4] {
    let mut data = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    // Synchronous messages to Explorer: without auto-hide it stays at one.
    if unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data) } as u32 & ABS_AUTOHIDE == 0 {
        return [false; 4];
    }
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let handle = unsafe { MonitorFromRect(window, MONITOR_DEFAULTTONEAREST) };
    if !unsafe { GetMonitorInfoW(handle, &mut monitor) }.as_bool() {
        return [false; 4];
    }
    [ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM].map(|edge| {
        data.uEdge = edge;
        data.rc = monitor.rcMonitor;
        unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) != 0 }
    })
}

/// The client area of a maximized window whose frame hangs over the work area
/// by `frame`.
///
/// With an auto-hide taskbar the work area is the whole monitor. Windows takes
/// a window without a native caption that covers all of it for a full-screen
/// one and keeps the taskbar behind it, so the taskbar never slides out.
/// Leaving a strip free at its edge prevents that.
fn maximized_client(window: RECT, frame: [i32; 2], auto_hide: [bool; 4]) -> RECT {
    let [left, top, right, bottom] =
        auto_hide.map(|hidden| if hidden { AUTO_HIDE_STRIP } else { 0 });
    RECT {
        left: window.left + frame[0] + left,
        top: window.top + frame[1] + top,
        right: window.right - frame[0] - right,
        bottom: window.bottom - frame[1] - bottom,
    }
}

fn hit_rect(rect: Option<[f32; 4]>, x: f32, y: f32) -> bool {
    rect.is_some_and(|[l, t, r, b]| x >= l && x <= r && y >= t && y <= b)
}

fn code_of(button: Option<CaptionButton>) -> u8 {
    button.map_or(0, CaptionButton::code)
}

fn hit_code_of(button: CaptionButton) -> u32 {
    match button {
        CaptionButton::Minimize => HTMINBUTTON,
        CaptionButton::Maximize => HTMAXBUTTON,
        CaptionButton::Close => HTCLOSE,
    }
}

fn btn_from_hit(hit: isize) -> u8 {
    match hit as u32 {
        HTMINBUTTON => CaptionButton::Minimize.code(),
        HTMAXBUTTON => CaptionButton::Maximize.code(),
        HTCLOSE => CaptionButton::Close.code(),
        _ => 0,
    }
}

/// The caption button covering `point`, given the client area, both in egui
/// points. A button under one of the `overlays` or inside the top resize strip
/// (`point[1] < top_resize_pt` on a non-maximized window) cannot be reached.
///
/// Pure on purpose: the hover must ask the question `WM_NCHITTEST` answers, or
/// the app paints a highlight on a spot Windows hands to the caption or resize
/// border. A point outside the client area hovers nothing — the cursor is over
/// another window or over the shell — which is what keeps a layout that is one
/// frame behind a resize, or a hover that survived a hide, from painting a
/// button the cursor is nowhere near.
fn caption_button_at(
    layout: &TitlebarLayout,
    overlays: &[[f32; 4]],
    client: [f32; 2],
    point: [f32; 2],
    top_resize_pt: f32,
) -> Option<CaptionButton> {
    let inside = point[0] >= 0.0
        && point[1] >= top_resize_pt
        && point[0] < client[0]
        && point[1] < client[1];
    if !inside || is_covered(overlays, point) {
        return None;
    }
    if hit_rect(layout.close_btn, point[0], point[1]) {
        return Some(CaptionButton::Close);
    }
    if hit_rect(layout.max_btn, point[0], point[1]) {
        return Some(CaptionButton::Maximize);
    }
    if hit_rect(layout.min_btn, point[0], point[1]) {
        return Some(CaptionButton::Minimize);
    }
    None
}

fn is_covered(overlays: &[[f32; 4]], point: [f32; 2]) -> bool {
    overlays
        .iter()
        .any(|rect| hit_rect(Some(*rect), point[0], point[1]))
}

/// What Windows is told is at `point` (`HT*`), inside the resize borders.
fn client_hit(
    layout: &TitlebarLayout,
    overlays: &[[f32; 4]],
    client: [f32; 2],
    point: [f32; 2],
) -> u32 {
    if let Some(button) = caption_button_at(layout, overlays, client, point, 0.0) {
        return hit_code_of(button);
    }
    let on_bar = point[1] >= 0.0 && point[1] < layout.bar_height;
    if on_bar && !is_covered(overlays, point) && !hit_rect(layout.search_rect, point[0], point[1]) {
        HTCAPTION
    } else {
        HTCLIENT
    }
}

/// Height of the top resize strip in physical pixels (0 when maximized).
fn top_resize_px(hwnd: HWND) -> i32 {
    if unsafe { IsZoomed(hwnd) }.as_bool() {
        0
    } else {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) }.max(4)
    }
}

/// Whether `hwnd` is the top-level window actually exposed to the pointer at
/// `screen_pt` (not covered by another application, menu or shell popup).
fn window_is_exposed_at(hwnd: HWND, screen_pt: POINT) -> bool {
    let hit = unsafe { WindowFromPoint(screen_pt) };
    !hit.0.is_null() && unsafe { GetAncestor(hit, GA_ROOT) } == hwnd
}

/// Pixels per egui point, falling back to the window DPI while the app has not
/// published a scale yet.
fn scale_for(hwnd: HWND, layout: &TitlebarLayout) -> f32 {
    if layout.ppp.is_finite() && layout.ppp > 0.0 {
        layout.ppp
    } else {
        unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0
    }
}

/// A client rect in egui points.
fn client_points(client: RECT, scale: f32) -> [f32; 2] {
    [client.right as f32 / scale, client.bottom as f32 / scale]
}

/// The caption button under the cursor, resolved from where the cursor really
/// is.
fn resolve_hover(hwnd: HWND) -> Option<CaptionButton> {
    let (layout, overlays) = {
        let state = tm_core::sync::lock(&STATE);
        (state.layout?, state.overlays.clone())
    };
    // A window the shell is not showing — hidden to the tray, minimized — has
    // nothing under the cursor, whatever the last mouse message claimed.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return None;
    }
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return None;
    }
    // Another window (or a shell popup such as Snap Layouts) sitting over the
    // corner owns the pointer: do not paint a ghost hover behind it.
    if !window_is_exposed_at(hwnd, point) {
        return None;
    }
    if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
        return None;
    }
    let mut client = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
        return None;
    }
    let scale = scale_for(hwnd, &layout);
    let top_resize_pt = top_resize_px(hwnd) as f32 / scale;
    caption_button_at(
        &layout,
        &overlays,
        client_points(client, scale),
        [point.x as f32 / scale, point.y as f32 / scale],
        top_resize_pt,
    )
}

/// Re-resolve the hover and wake the app when the answer changed.
///
/// The wake is what makes the buttons react: a caption button is a non-client
/// area, so the only thing that would otherwise repaint a hover change is an
/// unrelated frame, and the highlight then trails the cursor by up to whatever
/// the app repaints next.
fn refresh_hover(hwnd: HWND) {
    if tm_core::sync::lock(&STATE).hwnd != hwnd.0 as isize {
        return;
    }
    let current = resolve_hover(hwnd);
    let wake = {
        let mut state = tm_core::sync::lock(&STATE);
        let code = code_of(current);
        if state.hovered == code {
            return;
        }
        state.hovered = code;
        state.wake.clone()
    };
    tracing::debug!(button = code_of(current), "caption button hover changed");
    if let Some(wake) = wake {
        wake();
    }
}

/// Record the frame's activation and wake the app when it changed, so the
/// title is repainted dimmed (or restored) instead of waiting for whatever
/// repaints next.
fn set_active(hwnd: HWND, active: bool) {
    let wake = {
        let mut state = tm_core::sync::lock(&STATE);
        if state.hwnd != hwnd.0 as isize || !state.set_active(active) {
            return;
        }
        state.wake.clone()
    };
    tracing::debug!(active, "window activation changed");
    if let Some(wake) = wake {
        wake();
    }
}

/// Drop the hover and the press because the window is going off screen: during
/// `WM_SHOWWINDOW` for a hide the window still counts as visible, so resolving
/// would keep the button the cursor happens to still be over and paint it into
/// the first frame after the next show.
fn forget_hover() {
    let mut state = tm_core::sync::lock(&STATE);
    state.hovered = 0;
    state.pressed = 0;
}

/// Ask for a `WM_NCMOUSELEAVE` for the cursor's current visit to the
/// non-client area (a no-op while one is outstanding).
fn track_nonclient_leave(hwnd: HWND) {
    if !tm_core::sync::lock(&STATE).take_leave_registration() {
        return;
    }
    let mut request = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE | TME_NONCLIENT,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    if let Err(error) = unsafe { TrackMouseEvent(&mut request) } {
        // No registration exists: try again on the next non-client move
        // rather than believing a leave is coming.
        tm_core::sync::lock(&STATE).leave_tracked = false;
        tracing::debug!(%error, "cannot track non-client mouse leave");
    }
}

fn execute_caption_button(hwnd: HWND, btn: u8) {
    unsafe {
        match btn {
            1 => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            2 => {
                if IsZoomed(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                }
            }
            3 => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn titlebar_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    _ref_data: usize,
) -> LRESULT {
    match msg {
        WM_NCCALCSIZE if wparam.0 != 0 => {
            let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            let frame_x = unsafe {
                GetSystemMetricsForDpi(SM_CXFRAME, dpi)
                    + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
            };
            let frame_y = unsafe {
                GetSystemMetricsForDpi(SM_CYFRAME, dpi)
                    + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
            };

            let r = &mut params.rgrc[0];
            if unsafe { IsZoomed(hwnd) }.as_bool() {
                *r = maximized_client(*r, [frame_x, frame_y], auto_hide_edges(r));
            } else {
                // Keep native left/right/bottom resize borders, drop the top caption.
                r.left += frame_x;
                r.right -= frame_x;
                r.bottom -= frame_y;
            }
            return LRESULT(0);
        }
        WM_NCHITTEST => {
            // Windows asks this question about the cursor, so it is also the
            // moment the hover can have changed. Refreshing here (and waking on
            // a change) is what keeps a caption button's highlight on the
            // button the cursor is actually over.
            refresh_hover(hwnd);

            let def = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            // Preserve native edge resizing corners/sides first.
            match def.0 as u32 {
                HTLEFT | HTRIGHT | HTTOPLEFT | HTTOPRIGHT | HTBOTTOMLEFT | HTBOTTOMRIGHT
                | HTBOTTOM => return def,
                _ => {}
            }

            let sx = (lparam.0 as i16) as i32;
            let sy = ((lparam.0 >> 16) as i16) as i32;
            let mut pt = POINT { x: sx, y: sy };
            let _ = unsafe { ScreenToClient(hwnd, &mut pt) };

            let mut client = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut client) };
            let (layout, overlays) = {
                let state = tm_core::sync::lock(&STATE);
                (state.layout.unwrap_or_default(), state.overlays.clone())
            };
            let scale = scale_for(hwnd, &layout);
            let lx = pt.x as f32 / scale;
            let ly = pt.y as f32 / scale;

            let resize_px = top_resize_px(hwnd);
            if resize_px > 0 && pt.y >= 0 && pt.y < resize_px {
                if pt.x < resize_px * 2 {
                    return LRESULT(HTTOPLEFT as isize);
                }
                if pt.x >= client.right - resize_px * 2 {
                    return LRESULT(HTTOPRIGHT as isize);
                }
                return LRESULT(HTTOP as isize);
            }

            let hit = client_hit(&layout, &overlays, client_points(client, scale), [lx, ly]);
            return LRESULT(hit as isize);
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE
            if (msg == WM_DISPLAYCHANGE || wparam.0 as u32 == SPI_SETWORKAREA.0)
                && unsafe { IsZoomed(hwnd) }.as_bool() =>
        {
            // The taskbar may have started or stopped hiding itself, or moved
            // to another edge, without the window changing its size.
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            recalculate_frame(hwnd);
            return result;
        }
        WM_NCMOUSEMOVE => {
            // The message carries the button, the cursor is the truth.
            refresh_hover(hwnd);
            track_nonclient_leave(hwnd);
            // Keep Win32 from painting legacy button glyphs on top.
            return LRESULT(0);
        }
        WM_NCMOUSELEAVE => {
            tm_core::sync::lock(&STATE).nonclient_left();
            refresh_hover(hwnd);
            return LRESULT(0);
        }
        WM_SHOWWINDOW => {
            // A show is where a hover left over from the previous one would be
            // painted, so it is resolved again before anything is drawn.
            if wparam.0 == 0 {
                forget_hover();
            } else {
                refresh_hover(hwnd);
            }
        }
        WM_NCACTIVATE => {
            // Observed only: the default handling still runs below.
            set_active(hwnd, wparam.0 != 0);
        }
        WM_ACTIVATE | WM_SIZE => {
            // Activation and geometry changes can put another (or no) button
            // under a cursor that has not moved.
            refresh_hover(hwnd);
        }
        WM_NCLBUTTONDOWN => {
            let btn = btn_from_hit(wparam.0 as isize);
            if btn != 0 {
                tm_core::sync::lock(&STATE).pressed = btn;
                return LRESULT(0);
            }
        }
        WM_NCLBUTTONUP => {
            let btn = btn_from_hit(wparam.0 as isize);
            let pressed = {
                let mut state = tm_core::sync::lock(&STATE);
                std::mem::take(&mut state.pressed)
            };
            if btn != 0 && btn == pressed {
                execute_caption_button(hwnd, btn);
                // The action changes what the cursor is over — a minimize ends
                // the hover outright — so the highlight is resolved again
                // instead of being left as the pre-click one.
                refresh_hover(hwnd);
                return LRESULT(0);
            }
        }
        WM_NCDESTROY => {
            let _ =
                unsafe { RemoveWindowSubclass(hwnd, Some(titlebar_subclass_proc), SUBCLASS_ID) };
            INSTALLED.store(false, Ordering::Relaxed);
            let mut state = tm_core::sync::lock(&STATE);
            if state.hwnd == hwnd.0 as isize {
                *state = State::new();
            }
        }
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: [f32; 2] = [1038.0, 800.0];

    fn layout() -> TitlebarLayout {
        TitlebarLayout {
            bar_height: 42.0,
            ppp: 1.0,
            search_rect: Some([300.0, 5.0, 800.0, 37.0]),
            min_btn: Some([900.0, 0.0, 946.0, 42.0]),
            max_btn: Some([946.0, 0.0, 992.0, 42.0]),
            close_btn: Some([992.0, 0.0, 1038.0, 42.0]),
        }
    }

    #[test]
    fn each_caption_button_hit_tests_to_itself() {
        let layout = layout();
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [920.0, 21.0], 0.0),
            Some(CaptionButton::Minimize)
        );
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [970.0, 21.0], 0.0),
            Some(CaptionButton::Maximize)
        );
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1010.0, 21.0], 0.0),
            Some(CaptionButton::Close)
        );
    }

    #[test]
    fn top_resize_strip_does_not_hover_caption_buttons() {
        let layout = layout();
        // On a restored window, the top resize strip belongs to HTTOP/HTTOPRIGHT.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1010.0, 2.0], 4.0),
            None
        );
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1010.0, 4.0], 4.0),
            Some(CaptionButton::Close)
        );
        // When maximized (`top_resize_pt == 0.0`), the very top pixel is Close.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1010.0, 0.0], 0.0),
            Some(CaptionButton::Close)
        );
    }

    #[test]
    fn the_caption_strip_and_the_search_box_are_not_buttons() {
        let layout = layout();
        // Drag region between the title and the buttons.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [200.0, 21.0], 0.0),
            None
        );
        // Inside the search box, which is a client area.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [500.0, 21.0], 0.0),
            None
        );
        // Below the bar.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1000.0, 60.0], 0.0),
            None
        );
    }

    /// Regression: in a small window a dialog reaches into the title bar. Its
    /// close button dragged the window, or hit the app's own Close button.
    #[test]
    fn a_dialog_over_the_title_bar_gets_its_clicks() {
        let layout = layout();
        let dialog = [[100.0, 5.0, 1020.0, 700.0]];
        for covered in [[200.0, 21.0], [500.0, 21.0], [1010.0, 21.0]] {
            assert_eq!(client_hit(&layout, &dialog, CLIENT, covered), HTCLIENT);
            assert_eq!(
                caption_button_at(&layout, &dialog, CLIENT, covered, 0.0),
                None
            );
        }
        // Beside the dialog the title bar works as before.
        for (point, hit) in [
            ([50.0, 21.0], HTCAPTION),
            ([200.0, 2.0], HTCAPTION),
            ([1030.0, 21.0], HTCLOSE),
            ([50.0, 60.0], HTCLIENT),
        ] {
            assert_eq!(client_hit(&layout, &dialog, CLIENT, point), hit);
        }
        assert_eq!(client_hit(&layout, &[], CLIENT, [200.0, 21.0]), HTCAPTION);
        assert_eq!(client_hit(&layout, &[], CLIENT, [500.0, 21.0]), HTCLIENT);
        assert_eq!(client_hit(&layout, &[], CLIENT, [1010.0, 21.0]), HTCLOSE);
    }

    /// A maximized window fills the work area, but leaves the edge of an
    /// auto-hide taskbar free: covering the monitor would lock the taskbar out.
    #[test]
    fn a_maximized_window_leaves_the_edge_of_an_auto_hide_taskbar_free() {
        let window = RECT {
            left: -8,
            top: -8,
            right: 1928,
            bottom: 1088,
        };
        let client = |edges| {
            let r = maximized_client(window, [8, 8], edges);
            [r.left, r.top, r.right, r.bottom]
        };
        assert_eq!(client([false; 4]), [0, 0, 1920, 1080]);
        assert_eq!(client([false, false, false, true]), [0, 0, 1920, 1078]);
        assert_eq!(client([true, false, false, false]), [2, 0, 1920, 1080]);
        assert_eq!(client([false, true, false, false]), [0, 2, 1920, 1080]);
        assert_eq!(client([false, false, true, false]), [0, 0, 1918, 1080]);
    }

    /// A mouse-leave registration is spent when it fires, and the way out of
    /// the window starts on a caption button: without a fresh registration per
    /// visit the last hover stays painted and the press stays armed.
    #[test]
    fn each_nonclient_visit_registers_for_exactly_one_leave() {
        let mut state = State::new();
        assert!(state.take_leave_registration(), "first move registers");
        assert!(
            !state.take_leave_registration(),
            "further moves while one is outstanding do not"
        );
        state.nonclient_left();
        assert!(
            state.take_leave_registration(),
            "the next visit registers again"
        );
    }

    #[test]
    fn activation_reports_only_real_changes() {
        let mut state = State::new();
        assert!(
            state.active,
            "a window without this title bar is never dimmed"
        );
        assert!(!state.set_active(true));
        assert!(state.set_active(false));
        assert!(!state.set_active(false));
        assert!(state.set_active(true));
    }

    /// The title greys out because the subclass hears `WM_NCACTIVATE`: the
    /// recorded state follows it, and the app is woken exactly when it changes.
    #[test]
    fn deactivating_the_frame_is_recorded_and_wakes_the_app_once() {
        use std::sync::atomic::AtomicUsize;
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        struct Destroy(HWND);
        impl Drop for Destroy {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let module = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Titlebar activation"),
                WS_POPUP,
                0,
                0,
                200,
                100,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        }
        .expect("test window");
        let _destroy = Destroy(hwnd);

        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        install(
            hwnd.0 as isize,
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert!(is_active(), "the subclass is installed");
        // A hidden test window is not the foreground window.
        assert!(!window_active());

        let send = |active: usize| unsafe {
            SendMessageW(hwnd, WM_NCACTIVATE, Some(WPARAM(active)), Some(LPARAM(0)));
        };
        send(1);
        assert!(window_active());
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        send(1);
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "no change, no wake");
        send(0);
        assert!(!window_active());
        assert_eq!(wakes.load(Ordering::SeqCst), 2);

        drop(_destroy);
        assert!(!is_active());
        assert!(window_active(), "nothing installed is never dimmed");
    }

    #[test]
    fn leaving_the_nonclient_area_drops_a_press_that_began_on_a_button() {
        let mut state = State::new();
        state.pressed = CaptionButton::Close.code();
        state.nonclient_left();
        assert_eq!(state.pressed, 0);
    }

    /// The regression this module's hover tracking exists for: a window that
    /// comes back while the cursor is somewhere else must not paint the button
    /// it was hovering when it was last on screen. The cursor is outside the
    /// client area, so nothing is hovered, however plausible the stored
    /// geometry looks.
    #[test]
    fn a_cursor_outside_the_client_area_hovers_nothing() {
        let layout = layout();
        // Over the taskbar, below the window.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1010.0, 900.0], 0.0),
            None
        );
        // Above the window.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1010.0, -4.0], 0.0),
            None
        );
        // Right of the window, where the old layout still has a close rect.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1100.0, 21.0], 0.0),
            None
        );
        // Exactly on the bottom edge, which is outside.
        assert_eq!(
            caption_button_at(&layout, &[], CLIENT, [1010.0, CLIENT[1]], 0.0),
            None
        );
    }

    /// The published geometry is one frame behind a resize, so it can still
    /// describe buttons a smaller window no longer has.
    #[test]
    fn geometry_from_a_larger_window_cannot_hover_outside_the_current_one() {
        let layout = layout();
        let shrunk = [900.0, 800.0];
        assert_eq!(
            caption_button_at(&layout, &[], shrunk, [1010.0, 21.0], 0.0),
            None
        );
        assert_eq!(
            caption_button_at(&layout, &[], shrunk, [870.0, 21.0], 0.0),
            None
        );
    }

    /// A window covered by another at a screen point is not exposed there, so
    /// repaints while another window is in front cannot paint a ghost hover.
    #[test]
    fn an_occluded_window_is_not_exposed_at_the_covered_point() {
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_TOPMOST, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP,
        };

        struct Destroy(HWND);
        impl Drop for Destroy {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let module = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let make = |x: i32, y: i32| {
            unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("Titlebar occlusion"),
                    WS_POPUP,
                    x,
                    y,
                    80,
                    80,
                    None,
                    None,
                    Some(HINSTANCE(module.0)),
                    None,
                )
            }
            .expect("test window")
        };
        let back = Destroy(make(40, 40));
        let front = Destroy(make(40, 40));
        unsafe {
            let _ = ShowWindow(back.0, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(front.0, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(front.0, Some(HWND_TOPMOST), 40, 40, 80, 80, SWP_NOACTIVATE);
        }
        let point = POINT { x: 80, y: 80 };
        assert!(!window_is_exposed_at(back.0, point));
    }
}
