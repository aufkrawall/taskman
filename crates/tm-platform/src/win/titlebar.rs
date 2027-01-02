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
//! * Maximize stays a *non-client* area (`HTMAXBUTTON` — the Windows 11 Snap
//!   Layouts flyout is keyed on it), so none of its mouse messages reaches
//!   egui and a hover the app has to paint needs its own wake (`Wake`), or the
//!   highlight waits for whatever repaints next. Minimize and Close hit-test
//!   as `HTCLIENT`: their clicks arrive as ordinary client messages, which the
//!   subclass answers itself and swallows before egui sees them. Advertising
//!   `HTMINBUTTON`/`HTCLOSE` is what told DWM native caption buttons exist at
//!   those rects, and DWM drew its own button chrome behind the transparent
//!   Mica strip — the ghosting.
//! * `WM_NCPAINT` goes to the default procedure **unmodified**. That call is
//!   what makes DWM treat the sides and the bottom as the invisible resize
//!   border: swallow the message, or hand over a clipped region, and DWM
//!   draws the outline and the Mica material around the whole window
//!   rectangle — a thick frame around the client area. Measured on screen,
//!   and independent of the `MARGINS`.
//! * The price of that call is that DWM also draws the native caption buttons,
//!   which show through a transparent strip. It draws them only for a window
//!   with `WS_SYSMENU`, so the style is off while Mica is on. The system menu
//!   goes with it, and the subclass shows it itself ([`show_system_menu`]).
//!   Without Mica the strip is opaque and hides them; the style stays.
//! * `WM_NCACTIVATE` is forwarded with `lParam = -1`, so the default procedure
//!   updates the active flag without repainting the caption on its own.
//! * A caption button is also where the cursor *leaves* the window: the
//!   buttons sit in the top-right corner, so the way out of the window usually
//!   starts on one. For the non-client areas nothing else tells this window
//!   the cursor is gone — winit only tracks the client area, and
//!   `WM_NCMOUSEMOVE` is swallowed below, so `DefWindowProc` never registers
//!   for it either — hence the explicit `TrackMouseEvent(TME_NONCLIENT)`
//!   registration; the client-area buttons are covered by `WM_MOUSELEAVE`.
//!   Without it the last highlight stays painted (Close in red) and a
//!   half-finished press stays armed after the cursor is gone.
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

use crate::win::win32::api::{
    ClientToScreen, GetAncestor, GetClientRect, GetCursorPos, GetDpiForWindow, GetForegroundWindow,
    GetMonitorInfoW, GetSystemMetricsForDpi, IsIconic, IsWindowVisible, IsZoomed, MonitorFromRect,
    ScreenToClient, SetWindowPos, ShowWindow, WindowFromPoint,
};
use crate::win::win32::module::Library;
use crate::win::win32::window::{
    change_style, has_auto_hide_bar, post, run_system_menu, suppress_nonclient_caption_drawing,
    system_menu, taskbar_auto_hides, track_mouse_leave,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, DefSubclassProc, RemoveWindowSubclass,
    SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTCLOSE,
    HTLEFT, HTMAXBUTTON, HTMINBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, NCCALCSIZE_PARAMS,
    SC_KEYMENU, SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME, SPI_SETWORKAREA, STYLESTRUCT,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, TPM_RIGHTBUTTON, WM_ACTIVATE, WM_CLOSE, WM_DISPLAYCHANGE,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_EXITSIZEMOVE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOVE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST,
    WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSEHOVER, WM_NCMOUSELEAVE,
    WM_NCMOUSEMOVE, WM_NCRBUTTONUP, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WM_STYLECHANGING,
    WM_SYSCOMMAND, WS_SYSMENU,
};

const SUBCLASS_ID: usize = 0x544D_5442; // "TMTB"

/// Undocumented uxtheme messages that make the default window procedure draw
/// the legacy GDI caption and frame; the `windows` crate does not expose them.
const WM_NCUAHDRAWCAPTION: u32 = 0x00AE;
const WM_NCUAHDRAWFRAME: u32 = 0x00AF;

/// Undocumented: the taskbar asks for the system menu with it (Shift +
/// right-click on the button), the screen position in `lParam`.
const WM_POPUPSYSTEMMENU: u32 = 0x0313;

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
    /// Mica is on: the window goes without `WS_SYSMENU`, whoever sets styles.
    hide_native_buttons: bool,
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
            hide_native_buttons: false,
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

/// Bumped whenever Windows broadcasts a colorization or personalization change
/// (`WM_DWMCOLORIZATIONCOLORCHANGED` / `WM_SETTINGCHANGE`), so the app can
/// re-read the system accent color without polling the registry every frame.
static SYSTEM_ACCENT_GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn system_accent_generation() -> u64 {
    SYSTEM_ACCENT_GENERATION.load(Ordering::Acquire)
}

fn note_system_accent_change() {
    SYSTEM_ACCENT_GENERATION.fetch_add(1, Ordering::AcqRel);
    let wake = tm_core::sync::lock(&STATE).wake.clone();
    if let Some(wake) = wake {
        wake();
    }
}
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
    *FN.get_or_init(|| {
        let dwmapi = Library::load_system("dwmapi.dll").ok()?;
        // SAFETY: the documented signature.
        unsafe { dwmapi.export(c"DwmExtendFrameIntoClientArea") }
    })
}

pub fn is_active() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

/// Extend the DWM frame into the client area and keep DWM's own caption
/// buttons out of the Mica strip (see the module documentation).
///
/// With Mica the frame covers the whole client area (`-1` on every edge), so
/// the material shows wherever the app paints transparent. Without it the
/// margins shrink to a 1 px top edge, which keeps the rounded corners.
///
/// Call when the Mica state changes. No-op while the integrated title bar is
/// not installed.
pub fn set_mica_frame_extension(mica_active: bool) {
    let hwnd_raw = {
        let mut state = tm_core::sync::lock(&STATE);
        if state.hwnd == 0 {
            return;
        }
        state.hide_native_buttons = mica_active;
        state.hwnd
    };
    let hwnd = HWND(hwnd_raw as *mut _);
    change_style(hwnd, WS_SYSMENU, !mica_active);
    if let Some(extend) = dwm_extend_frame_fn() {
        let margins = if mica_active {
            Margins {
                cx_left_width: -1,
                cx_right_width: -1,
                cy_top_height: -1,
                cy_bottom_height: -1,
            }
        } else {
            Margins {
                cx_left_width: 0,
                cx_right_width: 0,
                cy_top_height: 1,
                cy_bottom_height: 0,
            }
        };
        // SAFETY: reads `margins`, which has the layout of `MARGINS`.
        let _ = unsafe { extend(hwnd, &margins) };
    }
    recalculate_frame(hwnd);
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
    // SAFETY: the procedure has the documented signature, lives as long as the
    // process and ignores its reference data.
    let ok = unsafe { SetWindowSubclass(hwnd, Some(titlebar_subclass_proc), SUBCLASS_ID, 0) };
    if !ok.as_bool() {
        return;
    }
    // Defensively keep uxtheme from drawing the legacy GDI caption (caption,
    // icon, sysmenu, mirrored help) behind the egui-painted strip. The
    // DWM-composed frame itself is untouched and keeps its rounded corners.
    if !suppress_nonclient_caption_drawing(hwnd) {
        tracing::debug!("uxtheme rejected the non-client caption suppression");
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
        state.active = GetForegroundWindow() == hwnd;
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
        // SAFETY: reads `margins`, which has the layout of `MARGINS`.
        let _ = unsafe { extend(hwnd, &margins) };
    }

    recalculate_frame(hwnd);
}

/// Make Windows ask for the client area again (`WM_NCCALCSIZE`).
fn recalculate_frame(hwnd: HWND) {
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

/// The screen edges with an auto-hide taskbar on the monitor of `window`, as
/// `[left, top, right, bottom]`.
fn auto_hide_edges(window: &RECT) -> [bool; 4] {
    // Synchronous messages to Explorer: without auto-hide it stays at one.
    if !taskbar_auto_hides() {
        return [false; 4];
    }
    let handle = MonitorFromRect(window, MONITOR_DEFAULTTONEAREST);
    let Some(monitor) = GetMonitorInfoW(handle) else {
        return [false; 4];
    };
    [ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM]
        .map(|edge| has_auto_hide_bar(edge, monitor.rcMonitor))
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

/// The hit-test code `WM_NCHITTEST` answers for a caption button.
///
/// Minimize and Close read as ordinary client area: `HTMINBUTTON`/`HTCLOSE`
/// tell DWM native caption buttons exist at those rects, and it draws its own
/// button chrome behind the transparent Mica strip — the ghosting. Their
/// clicks are handled by the subclass as client messages (see
/// [`client_btn_at`]). Maximize keeps `HTMAXBUTTON`: the Windows 11 Snap
/// Layouts flyout is keyed on it.
fn hit_code_of(button: CaptionButton) -> u32 {
    match button {
        CaptionButton::Minimize | CaptionButton::Close => HTCLIENT,
        CaptionButton::Maximize => HTMAXBUTTON,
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
    if IsZoomed(hwnd).as_bool() {
        0
    } else {
        let dpi = GetDpiForWindow(hwnd).max(96);
        GetSystemMetricsForDpi(SM_CYFRAME, dpi).max(4)
    }
}

/// Whether `hwnd` is the top-level window actually exposed to the pointer at
/// `screen_pt` (not covered by another application, menu or shell popup).
fn window_is_exposed_at(hwnd: HWND, screen_pt: POINT) -> bool {
    let hit = WindowFromPoint(screen_pt);
    !hit.0.is_null() && GetAncestor(hit, GA_ROOT) == hwnd
}

/// Pixels per egui point, falling back to the window DPI while the app has not
/// published a scale yet.
fn scale_for(hwnd: HWND, layout: &TitlebarLayout) -> f32 {
    if layout.ppp.is_finite() && layout.ppp > 0.0 {
        layout.ppp
    } else {
        GetDpiForWindow(hwnd).max(96) as f32 / 96.0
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
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return None;
    }
    let mut point = POINT::default();
    if GetCursorPos(&mut point).is_err() {
        return None;
    }
    // Another window (or a shell popup such as Snap Layouts) sitting over the
    // corner owns the pointer: do not paint a ghost hover behind it.
    if !window_is_exposed_at(hwnd, point) {
        return None;
    }
    if !ScreenToClient(hwnd, &mut point).as_bool() {
        return None;
    }
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client).is_err() {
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

/// The caption button under a client-area mouse message (`WM_LBUTTON*`),
/// resolved from the message's own client coordinates.
///
/// Minimize and Close hit-test as `HTCLIENT` (see [`hit_code_of`]), so their
/// presses and releases arrive here instead of as non-client messages. The
/// subclass acts on them and swallows them: egui paints the buttons but must
/// never see a click on one.
fn client_btn_at(hwnd: HWND, lparam: LPARAM) -> u8 {
    let (layout, overlays) = {
        let state = tm_core::sync::lock(&STATE);
        match state.layout {
            Some(layout) => (layout, state.overlays.clone()),
            None => return 0,
        }
    };
    let sx = (lparam.0 as i16) as i32;
    let sy = ((lparam.0 >> 16) as i16) as i32;
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client).is_err() {
        return 0;
    }
    let scale = scale_for(hwnd, &layout);
    let top_resize_pt = top_resize_px(hwnd) as f32 / scale;
    code_of(caption_button_at(
        &layout,
        &overlays,
        client_points(client, scale),
        [sx as f32 / scale, sy as f32 / scale],
        top_resize_pt,
    ))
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
    if let Err(error) = track_mouse_leave(hwnd, true) {
        // No registration exists: try again on the next non-client move
        // rather than believing a leave is coming.
        tm_core::sync::lock(&STATE).leave_tracked = false;
        tracing::debug!(%error, "cannot track non-client mouse leave");
    }
}

fn execute_caption_button(hwnd: HWND, btn: u8) {
    {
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
                let _ = post(hwnd, WM_CLOSE);
            }
            _ => {}
        }
    }
}

/// The signed coordinates packed into a mouse message's `lParam`.
fn point_of(lparam: LPARAM) -> POINT {
    POINT {
        x: i32::from(lparam.0 as i16),
        y: i32::from((lparam.0 >> 16) as i16),
    }
}

/// Show the system menu the default procedure cannot show for a window without
/// `WS_SYSMENU`, at a screen position or below the title bar's left end.
/// `false` when Windows can do it itself.
fn show_system_menu(hwnd: HWND, at: Option<POINT>) -> bool {
    // Windows hands the menu out only to a window with the style. It keeps
    // working without, so the style is there for the question alone.
    let menu = {
        let mut state = tm_core::sync::lock(&STATE);
        if !state.hide_native_buttons {
            return false;
        }
        state.hide_native_buttons = false;
        drop(state);
        change_style(hwnd, WS_SYSMENU, true);
        let menu = system_menu(hwnd);
        tm_core::sync::lock(&STATE).hide_native_buttons = true;
        change_style(hwnd, WS_SYSMENU, false);
        menu
    };
    let Some(menu) = menu else {
        return false;
    };
    let at = at.unwrap_or_else(|| {
        let layout = tm_core::sync::lock(&STATE).layout.unwrap_or_default();
        let mut corner = POINT {
            x: 0,
            y: (layout.bar_height * scale_for(hwnd, &layout)) as i32,
        };
        let _ = ClientToScreen(hwnd, &mut corner);
        corner
    });
    run_system_menu(hwnd, menu, at, TPM_RIGHTBUTTON.0, IsZoomed(hwnd).as_bool());
    true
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
        WM_NCCALCSIZE if wparam.0 != 0 && lparam.0 != 0 => {
            // SAFETY: with a nonzero `wParam` Windows passes its own
            // `NCCALCSIZE_PARAMS`, which nothing else uses during the message.
            let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
            let dpi = GetDpiForWindow(hwnd).max(96);
            let frame_x = GetSystemMetricsForDpi(SM_CXFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            let frame_y = GetSystemMetricsForDpi(SM_CYFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);

            let r = &mut params.rgrc[0];
            if IsZoomed(hwnd).as_bool() {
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

            // SAFETY: the message goes on exactly as Windows delivered it.
            let def = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            // Preserve native edge resizing corners/sides first.
            match def.0 as u32 {
                HTLEFT | HTRIGHT | HTTOPLEFT | HTTOPRIGHT | HTBOTTOMLEFT | HTBOTTOMRIGHT
                | HTBOTTOM => return def,
                _ => {}
            }

            let mut pt = point_of(lparam);
            let _ = ScreenToClient(hwnd, &mut pt);

            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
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
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            note_system_accent_change();
        }
        WM_SETTINGCHANGE => {
            // Accent color, transparency effects, or immersive theme settings
            // broadcast `WM_SETTINGCHANGE` (e.g. "ImmersiveColorSet").
            note_system_accent_change();
            if wparam.0 as u32 == SPI_SETWORKAREA.0 && IsZoomed(hwnd).as_bool() {
                // SAFETY: as above.
                let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
                recalculate_frame(hwnd);
                return result;
            }
        }
        WM_DISPLAYCHANGE if IsZoomed(hwnd).as_bool() => {
            // The taskbar may have started or stopped hiding itself, or moved
            // to another edge, without the window changing its size.
            // SAFETY: as above.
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
        WM_MOUSELEAVE => {
            // The cursor left the client area — from a client-area caption
            // button (Minimize/Close) that can be straight off the window,
            // where no button-up will ever arrive. Drop the press and
            // re-resolve the hover. The message itself still goes on below:
            // winit needs it for its own leave tracking.
            tm_core::sync::lock(&STATE).pressed = 0;
            refresh_hover(hwnd);
        }
        WM_NCMOUSEHOVER | WM_NCLBUTTONDBLCLK if btn_from_hit(wparam.0 as isize) != 0 => {
            // Native hot-tracking and double-click handling would paint or act
            // on caption buttons the app owns.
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
            // Record the activation for the app's own dimming, then forward
            // with `lParam = -1`: that updates the active flag Windows keeps
            // internally WITHOUT letting the default procedure repaint the
            // native caption synchronously. With the original lParam that
            // repaint runs outside `WM_NCPAINT` — straight over the strip
            // egui paints — which is the doubled buttons seen while dragging
            // the window. The frame itself (borders, shadow, rounded
            // corners) stays with DWM either way.
            set_active(hwnd, wparam.0 != 0);
            // SAFETY: the message goes on with the activation flag and the
            // no-repaint lParam; no pointer is involved.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, LPARAM(-1)) };
        }
        WM_STYLECHANGING if wparam.0 as i32 == GWL_STYLE.0 && lparam.0 != 0 => {
            // winit writes the whole style whenever one of its own flags
            // changes (maximize, show, topmost) and would bring it back.
            if tm_core::sync::lock(&STATE).hide_native_buttons {
                // SAFETY: Windows passes its own `STYLESTRUCT`, which nothing
                // else uses during the message.
                let styles = unsafe { &mut *(lparam.0 as *mut STYLESTRUCT) };
                styles.styleNew &= !WS_SYSMENU.0;
            }
        }
        WM_NCRBUTTONUP if wparam.0 as u32 == HTCAPTION => {
            if show_system_menu(hwnd, Some(point_of(lparam))) {
                return LRESULT(0);
            }
        }
        WM_POPUPSYSTEMMENU => {
            if show_system_menu(hwnd, Some(point_of(lparam))) {
                return LRESULT(0);
            }
        }
        WM_SYSCOMMAND if wparam.0 as u32 & 0xFFF0 == SC_KEYMENU && lparam.0 == ' ' as isize => {
            // Alt+Space.
            if show_system_menu(hwnd, None) {
                return LRESULT(0);
            }
        }
        WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME => {
            // Undocumented uxtheme messages that make the default procedure
            // draw the legacy GDI caption/frame. Swallowed: the strip is
            // DWM-composed and egui paints it, and native GDI chrome behind
            // the transparent Mica material is the ghosting.
            return LRESULT(0);
        }
        WM_ACTIVATE | WM_SIZE | WM_MOVE | WM_EXITSIZEMOVE => {
            // Activation and geometry changes can put another (or no) button
            // under a cursor that has not moved.
            refresh_hover(hwnd);
        }
        WM_NCLBUTTONDOWN => {
            let btn = btn_from_hit(wparam.0 as isize);
            // A new press supersedes any armed one.
            tm_core::sync::lock(&STATE).pressed = btn;
            if btn != 0 {
                return LRESULT(0);
            }
        }
        WM_NCLBUTTONUP => {
            let btn = btn_from_hit(wparam.0 as isize);
            let pressed = {
                let mut state = tm_core::sync::lock(&STATE);
                std::mem::take(&mut state.pressed)
            };
            if btn != 0 {
                if btn == pressed {
                    execute_caption_button(hwnd, btn);
                    // The action changes what the cursor is over — a minimize
                    // ends the hover outright — so the highlight is resolved
                    // again instead of being left as the pre-click one.
                    refresh_hover(hwnd);
                }
                // A release over a caption button never falls through to
                // DefWindowProc: its native handling paints the button chrome.
                return LRESULT(0);
            }
        }
        WM_LBUTTONDOWN => {
            // Minimize/Close are HTCLIENT now, so their presses arrive as
            // ordinary client messages. Answer them here and swallow them:
            // egui paints the buttons and must not see the click.
            let btn = client_btn_at(hwnd, lparam);
            tm_core::sync::lock(&STATE).pressed = btn;
            if btn != 0 {
                return LRESULT(0);
            }
        }
        WM_LBUTTONUP => {
            let btn = client_btn_at(hwnd, lparam);
            let pressed = {
                let mut state = tm_core::sync::lock(&STATE);
                std::mem::take(&mut state.pressed)
            };
            if pressed != 0 {
                if btn != 0 && btn == pressed {
                    execute_caption_button(hwnd, btn);
                    refresh_hover(hwnd);
                }
                // The press this release belongs to was swallowed at
                // button-down, so egui never saw it and must not see the
                // release either. When `pressed == 0`, the press belonged to
                // the client (for example, dragging a scrollbar up over the
                // caption buttons), so the release MUST fall through to winit
                // or mouse capture and scrolling stay stuck.
                return LRESULT(0);
            }
        }
        WM_LBUTTONDBLCLK if client_btn_at(hwnd, lparam) != 0 => {
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            // SAFETY: removes what `install` added, on the thread of the window.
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
    // SAFETY: as above.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that publish to or install into the global `STATE` take this lock
    /// so they cannot interleave: a window destroyed mid-test resets the whole
    /// state, including another test's published layout.
    static STATE_TEST_LOCK: Mutex<()> = Mutex::new(());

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
            ([1030.0, 21.0], HTCLIENT),
            ([50.0, 60.0], HTCLIENT),
        ] {
            assert_eq!(client_hit(&layout, &dialog, CLIENT, point), hit);
        }
        assert_eq!(client_hit(&layout, &[], CLIENT, [200.0, 21.0]), HTCAPTION);
        assert_eq!(client_hit(&layout, &[], CLIENT, [500.0, 21.0]), HTCLIENT);
        assert_eq!(client_hit(&layout, &[], CLIENT, [1010.0, 21.0]), HTCLIENT);
    }

    /// Minimize and Close must not be advertised as native caption buttons:
    /// those codes are what made DWM draw its own button chrome behind the
    /// transparent Mica strip. Maximize keeps `HTMAXBUTTON` — the Snap Layouts
    /// flyout is keyed on it — and the bar itself stays a drag region.
    #[test]
    fn only_maximize_is_advertised_as_a_native_caption_button() {
        let layout = layout();
        assert_eq!(client_hit(&layout, &[], CLIENT, [920.0, 21.0]), HTCLIENT);
        assert_eq!(client_hit(&layout, &[], CLIENT, [970.0, 21.0]), HTMAXBUTTON);
        assert_eq!(client_hit(&layout, &[], CLIENT, [1010.0, 21.0]), HTCLIENT);
        assert_eq!(client_hit(&layout, &[], CLIENT, [200.0, 21.0]), HTCAPTION);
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
        use crate::win::win32::window::{OwnedWindow, WindowSpec};
        use std::sync::atomic::AtomicUsize;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WS_EX_TOOLWINDOW, WS_POPUP};

        let _serial = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            ex_style: WS_EX_TOOLWINDOW,
            style: WS_POPUP,
            place: [0, 0, 200, 100],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();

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

        // SAFETY: the message carries a flag and no pointer.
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

        drop(window);
        assert!(!is_active());
        assert!(window_active(), "nothing installed is never dimmed");
    }

    /// Minimize and Close hit-test as `HTCLIENT`, so their clicks arrive as
    /// client-area messages and the subclass answers them from the message
    /// coordinates. This pins that resolution; the press/release routing in
    /// the window procedure itself is GUI-only (no headless harness for it).
    #[test]
    fn client_area_clicks_resolve_to_the_painted_buttons() {
        use crate::win::win32::window::{OwnedWindow, WindowSpec};
        use windows::Win32::UI::WindowsAndMessaging::WS_POPUP;

        let _serial = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_POPUP,
            place: [0, 0, 400, 200],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();

        update_layout(TitlebarLayout {
            bar_height: 50.0,
            ppp: 1.0,
            search_rect: None,
            min_btn: Some([300.0, 20.0, 330.0, 50.0]),
            max_btn: Some([330.0, 20.0, 360.0, 50.0]),
            close_btn: Some([360.0, 20.0, 390.0, 50.0]),
        });
        let at = |x: i32, y: i32| client_btn_at(hwnd, LPARAM(((y << 16) | x) as isize));
        assert_eq!(at(315, 35), CaptionButton::Minimize.code());
        assert_eq!(at(345, 35), CaptionButton::Maximize.code());
        assert_eq!(at(375, 35), CaptionButton::Close.code());
        // Plain client area, and the top resize strip, hit no button.
        assert_eq!(at(100, 100), 0);
        assert_eq!(at(375, 1), 0);
        // A dialog covering a button takes its clicks.
        update_overlays(vec![[360.0, 20.0, 390.0, 50.0]]);
        assert_eq!(at(375, 35), 0);
        update_overlays(Vec::new());
    }

    /// With Mica, DWM draws its caption buttons behind the strip for a window
    /// with `WS_SYSMENU`. winit rewrites the whole style on every flag change,
    /// so the style has to stay off whoever sets it, and the system menu has
    /// to be reachable without it.
    #[test]
    fn mica_keeps_the_sysmenu_style_off_and_gives_it_back() {
        use crate::win::win32::api::GetWindowLongPtrW;
        use crate::win::win32::window::{OwnedWindow, WindowSpec};
        use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;

        let _serial = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_OVERLAPPEDWINDOW,
            place: [0, 0, 400, 200],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();
        let has_style = || GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_SYSMENU.0 != 0;

        install(hwnd.0 as isize, Arc::new(|| {}));
        set_mica_frame_extension(true);
        assert!(!has_style());
        change_style(hwnd, WS_SYSMENU, true);
        assert!(!has_style(), "a later style write must not bring it back");

        set_mica_frame_extension(false);
        assert!(has_style(), "without Mica Windows shows the menu itself");
    }

    /// Regression: `WM_NCPAINT` answered without the default procedure, or
    /// with a clipped region, makes DWM draw a thick frame around the client
    /// area. The message has to arrive there with the region Windows sent.
    #[test]
    fn nonclient_paint_reaches_the_default_procedure_unmodified() {
        use crate::win::win32::window::{OwnedWindow, WindowSpec};
        use std::sync::atomic::AtomicUsize;
        use windows::Win32::UI::WindowsAndMessaging::{
            SendMessageW, WM_NCPAINT, WS_OVERLAPPEDWINDOW,
        };

        static REGION: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn below(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
            _id: usize,
            _data: usize,
        ) -> LRESULT {
            if msg == WM_NCPAINT {
                REGION.store(wparam.0, Ordering::SeqCst);
            }
            // SAFETY: the message goes on exactly as it arrived.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }

        let _serial = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_OVERLAPPEDWINDOW,
            place: [0, 0, 400, 200],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();
        // Installed first, so it runs after the title bar.
        // SAFETY: the procedure has the documented signature and is static.
        assert!(unsafe { SetWindowSubclass(hwnd, Some(below), 1, 0) }.as_bool());
        install(hwnd.0 as isize, Arc::new(|| {}));
        for mica in [true, false] {
            set_mica_frame_extension(mica);
            REGION.store(0, Ordering::SeqCst);
            // SAFETY: 1 stands for the whole frame; no region is passed.
            unsafe { SendMessageW(hwnd, WM_NCPAINT, Some(WPARAM(1)), Some(LPARAM(0))) };
            assert_eq!(REGION.load(Ordering::SeqCst), 1, "mica: {mica}");
        }
        // SAFETY: removes what was added above, on the same thread.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(below), 1) };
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
        use crate::win::win32::window::{OwnedWindow, WindowSpec};
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_TOPMOST, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        let make = || {
            OwnedWindow::create(&WindowSpec {
                class: "STATIC",
                ex_style: WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                style: WS_POPUP,
                place: [40, 40, 80, 80],
                ..Default::default()
            })
            .expect("test window")
        };
        let back = make();
        let front = make();
        let _ = ShowWindow(back.hwnd(), SW_SHOWNOACTIVATE);
        let _ = ShowWindow(front.hwnd(), SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            front.hwnd(),
            Some(HWND_TOPMOST),
            40,
            40,
            80,
            80,
            SWP_NOACTIVATE,
        );
        let point = POINT { x: 80, y: 80 };
        assert!(!window_is_exposed_at(back.hwnd(), point));
    }

    /// Regression: dragging a client control (such as the right-edge
    /// scrollbar) up onto the Close/Minimize/Maximize caption buttons and
    /// releasing there used to swallow `WM_LBUTTONUP` because `btn != 0` even
    /// though `pressed == 0`, leaving winit's mouse capture and egui's scroll
    /// drag permanently stuck.
    #[test]
    fn client_drag_released_over_caption_button_reaches_underlying_proc() {
        use crate::win::win32::window::{OwnedWindow, WindowSpec};
        use std::sync::atomic::AtomicUsize;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WS_OVERLAPPEDWINDOW};

        static LBUTTONUP_COUNT: AtomicUsize = AtomicUsize::new(0);
        static CLOSE_COUNT: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn below(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
            _id: usize,
            _data: usize,
        ) -> LRESULT {
            if msg == WM_LBUTTONUP {
                LBUTTONUP_COUNT.fetch_add(1, Ordering::SeqCst);
            } else if msg == WM_CLOSE {
                CLOSE_COUNT.fetch_add(1, Ordering::SeqCst);
                return LRESULT(0);
            }
            // SAFETY: the message goes on exactly as it arrived.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }

        let _serial = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_OVERLAPPEDWINDOW,
            place: [0, 0, 400, 200],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();
        // SAFETY: static subclass installed below the titlebar subclass.
        assert!(unsafe { SetWindowSubclass(hwnd, Some(below), 2, 0) }.as_bool());
        install(hwnd.0 as isize, Arc::new(|| {}));
        update_layout(TitlebarLayout {
            bar_height: 50.0,
            ppp: 1.0,
            search_rect: None,
            min_btn: Some([300.0, 20.0, 330.0, 50.0]),
            max_btn: Some([330.0, 20.0, 360.0, 50.0]),
            close_btn: Some([360.0, 20.0, 390.0, 50.0]),
        });
        update_overlays(Vec::new());

        let pt = |x: i32, y: i32| LPARAM(((y << 16) | (x & 0xFFFF)) as isize);
        LBUTTONUP_COUNT.store(0, Ordering::SeqCst);
        CLOSE_COUNT.store(0, Ordering::SeqCst);

        // Press in the client area (scrollbar), release over the Close button.
        // SAFETY: valid test window handle and client coordinates.
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(375, 120)));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(375, 35)));
        }
        assert_eq!(
            LBUTTONUP_COUNT.load(Ordering::SeqCst),
            1,
            "client drag released over Close must reach winit/egui"
        );
        assert_eq!(
            CLOSE_COUNT.load(Ordering::SeqCst),
            0,
            "releasing a client drag over Close must not close the window"
        );

        // Press on Minimize, release in the client area: swallowed, since
        // button-down was swallowed too.
        // SAFETY: valid test window handle and client coordinates.
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(315, 35)));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(100, 120)));
        }
        assert_eq!(
            LBUTTONUP_COUNT.load(Ordering::SeqCst),
            1,
            "abandoned caption-button press must still swallow its release"
        );

        // SAFETY: removes what was added above, on the same thread.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(below), 2) };
    }

    #[test]
    fn dwm_colorization_change_bumps_accent_generation_and_wakes() {
        use crate::win::win32::window::{OwnedWindow, WindowSpec};
        use std::sync::atomic::AtomicUsize;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WS_OVERLAPPEDWINDOW};

        let _serial = STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_OVERLAPPEDWINDOW,
            place: [0, 0, 400, 200],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();
        let wakes = Arc::new(AtomicUsize::new(0));
        install(
            hwnd.0 as isize,
            Arc::new({
                let wakes = wakes.clone();
                move || {
                    wakes.fetch_add(1, Ordering::SeqCst);
                }
            }),
        );
        let before = system_accent_generation();
        // SAFETY: valid test window handle.
        unsafe {
            SendMessageW(
                hwnd,
                WM_DWMCOLORIZATIONCOLORCHANGED,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        assert!(system_accent_generation() > before);
        assert!(wakes.load(Ordering::SeqCst) >= 1);
    }
}
