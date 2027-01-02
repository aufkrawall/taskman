//! Native window frame appearance: the caption Windows itself draws.
//!
//! The app owns everything below the caption but not the caption itself, so
//! the two only look like one surface if DWM is told what the app is painting.
//! Left alone, a dark UI sits under a light title bar with black glyphs.
//!
//! Everything here is a `DwmSetWindowAttribute` call. Attributes Windows does
//! not know are rejected with an HRESULT and ignored — which is the whole
//! compatibility story: `IMMERSIVE_DARK_MODE` needs Windows 10 1809, the color
//! attributes need Windows 11 22000, and `SYSTEMBACKDROP_TYPE` needs 22621.
//! Nothing branches on a build number; each call simply may or may not land.

use crate::win::win32::api::{
    InvalidateRect, IsIconic, IsWindowVisible, SetWindowPos, UnhookWinEvent,
};
use crate::win::win32::info::{set_window_attribute, window_attribute};
use crate::win::win32::module::Library;
use crate::win::win32::window::{Message, monitors, on_win_event};
use crate::win::win32::{Pod, wide};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_CLOAK, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWMWINDOWATTRIBUTE,
};
use windows::Win32::UI::Accessibility::HWINEVENTHOOK;
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, HWND_NOTOPMOST, HWND_TOPMOST, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER,
    WINEVENT_SKIPOWNPROCESS,
};

/// What the caption should look like, in the app's own terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleBar {
    /// Fill of the caption strip. Set this to the color the client area
    /// paints directly underneath it and the seam disappears.
    pub caption: [u8; 3],
    /// Caption text and the minimize/maximize/close glyphs.
    pub text: [u8; 3],
    /// The one-pixel window border.
    pub border: [u8; 3],
    /// Whether the app is running a dark theme. Drives the immersive-dark-mode
    /// flag, which is what colors the system menu and the hover/pressed
    /// highlights of the caption buttons — those are not covered by
    /// `DWMWA_TEXT_COLOR`.
    pub dark: bool,
    /// Ask DWM for the Windows 11 Mica material behind the window, honoring
    /// the user's "Transparency effects" setting. The caller passes the OR of
    /// all configured Mica areas (title bar, sidebar, page header, content
    /// area), already gated on the presentation path carrying per-pixel alpha.
    ///
    /// What this can and cannot do is worth being exact about. DWM composes
    /// the material BEHIND the window and it shows through wherever the
    /// window is transparent. While Mica is active the DWM frame is extended
    /// over the whole client area (sheet of glass, `MARGINS{-1,-1,-1,-1}`)
    /// so the material sits behind every panel: each opaque egui panel
    /// occludes it, each transparent one reveals it.
    ///
    /// When Mica is active ([`apply`] returns `true`), the caption colours
    /// are reset to `DWMWA_COLOR_DEFAULT` so DWM draws the material instead
    /// of a solid color. The caller must then paint the configured areas
    /// transparent — but only if the presentation path carries per-pixel
    /// alpha (DirectComposition), which the BitBlt fallback does not.
    pub backdrop: bool,
}

/// `DWMWA_SYSTEMBACKDROP_TYPE` value for Mica ("main window" material).
const DWMSBT_MAINWINDOW: i32 = 2;
/// ...and for "no backdrop", which is the pre-Windows-11 look.
const DWMSBT_NONE: i32 = 1;

/// `DWMWA_CAPTION_COLOR` / `DWMWA_TEXT_COLOR` / `DWMWA_BORDER_COLOR` value
/// that hands the color back to DWM's own choice. Set when Mica is active:
/// an explicit caption color would paint over the material.
const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;

/// COLORREF is 0x00BBGGRR — the reverse of the RGB order everywhere else, and
/// getting it wrong yields a plausible-looking wrong color rather than an
/// error, so it is converted in exactly one place (the presentation gate's
/// erase brush uses this too).
pub(super) fn colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF(u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16))
}

fn set_attr<T: Pod>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, value: &T) -> bool {
    set_window_attribute(hwnd, attr, value).is_ok()
}

/// Push `look` onto the window. Cheap enough to call whenever it changes;
/// callers must not call it every frame (each attribute triggers a frame
/// recomposition).
///
/// Returns whether the Mica backdrop actually took effect. `false` whenever
/// `look.backdrop` is off, the user disabled Windows' "Transparency effects",
/// or DWM rejected `DWMWA_SYSTEBACKDROP_TYPE` (Windows 10, or Windows 11
/// before 22621) — in all those cases the caption color applies as before and
/// the caller must paint the Mica areas opaque.
///
/// While Mica is active the DWM frame is extended over the whole client area
/// (sheet of glass) so the material shows through the transparent panels;
/// this function sets that extension through `set_mica_frame_extension` (a
/// no-op until the integrated title bar is installed).
pub fn apply(hwnd: isize, look: TitleBar) -> bool {
    let hwnd = HWND(hwnd as *mut std::ffi::c_void);

    let prev_dark = window_attribute::<windows::core::BOOL>(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE)
        .ok()
        .map(|b| b.as_bool());
    let prev_backdrop = window_attribute::<i32>(hwnd, DWMWA_SYSTEMBACKDROP_TYPE).ok();

    // Dark mode first: it repaints the caption, so setting it after the
    // colors would briefly show the system default over them.
    let dark = windows::core::BOOL::from(look.dark);
    set_attr(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark);

    // Ask for rounded corners explicitly rather than leaving them to the
    // system policy. Best-effort: Windows 10 rejects the attribute (ignored
    // here), and Windows 11 still squares the corners while maximized.
    set_attr(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND.0);

    // Mica only when the user asked for it AND Windows' own "Transparency
    // effects" switch is on — honoring that is an accessibility and battery
    // setting, and Windows' own apps drop their material when it is off.
    let want_mica = look.backdrop && transparency_effects_enabled();
    // When dark/light polarity flips while Mica is already active on a
    // DirectComposition window, re-setting `DWMSBT_MAINWINDOW` to the same
    // value can leave DWM compositing the previously cached light/dark Mica
    // backdrop until a minimize/restore tears it down. Bouncing through
    // `DWMSBT_NONE` forces DWM to rebuild the backdrop with the new polarity.
    let bounced_mica =
        want_mica && prev_backdrop == Some(DWMSBT_MAINWINDOW) && prev_dark != Some(look.dark);
    if bounced_mica {
        set_attr(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE);
    }
    let backdrop_set = set_attr(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &if want_mica {
            DWMSBT_MAINWINDOW
        } else {
            DWMSBT_NONE
        },
    );
    let mica_active = want_mica && backdrop_set;

    if mica_active {
        // Hand the caption colors back to DWM: an explicit color paints over
        // the material and defeats the whole effect. DWMWA_COLOR_DEFAULT is
        // 0xFFFFFFFF, which no opaque COLORREF can collide with.
        set_attr(hwnd, DWMWA_CAPTION_COLOR, &DWMWA_COLOR_DEFAULT);
        set_attr(hwnd, DWMWA_TEXT_COLOR, &DWMWA_COLOR_DEFAULT);
        set_attr(hwnd, DWMWA_BORDER_COLOR, &DWMWA_COLOR_DEFAULT);
    } else {
        set_attr(hwnd, DWMWA_CAPTION_COLOR, &colorref(look.caption));
        set_attr(hwnd, DWMWA_TEXT_COLOR, &colorref(look.text));
        set_attr(hwnd, DWMWA_BORDER_COLOR, &colorref(look.border));
    }

    // The frame extension, and DWM's own caption buttons out of the way.
    crate::win::titlebar::set_mica_frame_extension(mica_active);
    if bounced_mica && mica_active {
        if !crate::win::titlebar::is_active() {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        // Prompt a full-window present on the next frame so the retained
        // software/DirectComposition surface and DWM backdrop recompose in lockstep.
        invalidate_client_area(hwnd.0 as isize);
    }

    mica_active
}

/// Whether this Windows can draw the Mica material at all.
///
/// This is a capability probe, not a guarantee: `DWMWA_SYSTEMBACKDROP_TYPE`
/// needs Windows 11 22621 and is rejected with an HRESULT on anything older,
/// which is exactly what [`apply`] observes per window. The probe exists so
/// the UI can hide the Mica toggle on systems where it could never do
/// anything. It does not check the user's "Transparency effects" setting —
/// that is honored per-apply in [`apply`], not here.
pub fn supports_mica() -> bool {
    os_build_at_least(22621)
}

/// Whether the OS build is at least `min_build`, read from the kernel's own
/// version record rather than the compatibility-shimmed `GetVersionEx`.
/// Returns `false` when the version cannot be determined.
fn os_build_at_least(min_build: u32) -> bool {
    use crate::win::win32::module::Library;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    let Ok(ntdll) = Library::loaded("ntdll.dll") else {
        return false;
    };
    // SAFETY: the documented signature of RtlGetVersion.
    let Some(rtl_get_version) = (unsafe { ntdll.export::<RtlGetVersionFn>(c"RtlGetVersion") })
    else {
        return false;
    };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid, correctly sized OSVERSIONINFOW that
    // RtlGetVersion writes to.
    let status = unsafe { rtl_get_version(&mut info) };
    status >= 0 && info.dwBuildNumber >= min_build
}

static STRICT_TOPMOST_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static STRICT_TOPMOST_ENABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// The installed hooks, so they can be taken back down again and so an event
/// whose install failed is retried without disturbing the one that worked.
///
/// Stored as `(event, raw pointer value)`: `HWINEVENTHOOK` is not `Send`, and
/// these are only ever touched from the UI thread that installed them.
static STRICT_TOPMOST_HOOKS: std::sync::Mutex<Vec<(u32, isize)>> =
    std::sync::Mutex::new(Vec::new());

const OBJID_WINDOW_I32: i32 = 0;

fn reassert_strict_topmost() {
    use std::sync::atomic::Ordering;

    if !STRICT_TOPMOST_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let raw = STRICT_TOPMOST_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return;
    }
    // HWND_TOPMOST is also an insertion point. Reapplying it moves this
    // window to the front of the topmost band without stealing focus.
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_TOPMOST),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING,
    );
}

extern "system" fn strict_topmost_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    _event_hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND || id_object == OBJID_WINDOW_I32 {
        reassert_strict_topmost();
    }
}

/// Take the strict-topmost hooks back down.
///
/// Not merely tidy: these are SYSTEM-WIDE out-of-context hooks, so for as
/// long as they exist Windows marshals a matching event from EVERY process on
/// the desktop into this process's message queue. Leaving them installed
/// after the user turned always-on-top back off means paying that for a
/// callback that now returns immediately, for the rest of the session.
fn remove_strict_topmost_hooks() {
    let mut hooks = match STRICT_TOPMOST_HOOKS.lock() {
        Ok(hooks) => hooks,
        Err(poisoned) => poisoned.into_inner(),
    };
    for (_, raw) in hooks.drain(..) {
        let _ = UnhookWinEvent(HWINEVENTHOOK(raw as *mut std::ffi::c_void));
    }
}

/// Install the hooks that keep the window at the front of its band.
///
/// Only two events, and the choice is load-bearing. `EVENT_SYSTEM_FOREGROUND`
/// and `EVENT_OBJECT_SHOW` are the two that can actually put another window
/// above this one. `EVENT_OBJECT_REORDER` used to be here as well and was the
/// expensive mistake: it fires for z-order churn *inside* other processes'
/// windows — every list, tree, tab strip and toolbar in every running app —
/// and each one costs a cross-process marshal into this process before the
/// callback can decide it was uninteresting. Reasserting the band on
/// foreground changes and on newly shown windows covers the real cases.
fn install_strict_topmost_hooks() {
    let mut hooks = match STRICT_TOPMOST_HOOKS.lock() {
        Ok(hooks) => hooks,
        Err(poisoned) => poisoned.into_inner(),
    };
    for event in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_SHOW] {
        // Each event is installed or retried on its own. Returning early as
        // soon as one hook existed would turn a first success plus a second
        // failure into a session that never handles the missing event again.
        if hooks.iter().any(|(installed, _)| *installed == event) {
            continue;
        }
        let hook = on_win_event(
            event..=event,
            strict_topmost_event,
            0,
            WINEVENT_SKIPOWNPROCESS,
        );
        if hook.is_invalid() {
            tracing::warn!(event, "cannot install strict-topmost WinEvent hook");
        } else {
            hooks.push((event, hook.0 as isize));
        }
    }
}

/// Ask the patched winit to create the main window in window band 16 — the
/// band native Task Manager uses, which is above the Start menu (band 6).
///
/// The band can only be chosen at window creation (`SetWindowBand` fails with
/// `ERROR_ACCESS_DENIED` for existing windows), so this must run before the
/// GUI window exists. Call [`clear_topmost_band`] once it does, so child
/// processes launched by TaskMan do not inherit the setting.
pub fn request_topmost_band() {
    set_window_band(Some("16"));
}

/// Stop advertising the band to processes TaskMan launches.
pub fn clear_topmost_band() {
    set_window_band(None);
}

/// The variable through which the window library learns the band. Set through
/// Win32, whose environment functions lock against each other; the C runtime,
/// which `std::env::set_var` has to worry about, is not involved.
fn set_window_band(band: Option<&str>) {
    let band = band.map(wide);
    let value = band.as_ref().map_or(windows::core::PCWSTR::null(), |band| {
        windows::core::PCWSTR(band.as_ptr())
    });
    // SAFETY: the name is static, and `value` is null or a NUL-terminated
    // string that outlives the call.
    unsafe {
        let _ = windows::Win32::System::Environment::SetEnvironmentVariableW(
            windows::core::w!("TASKMAN_WINDOW_BAND"),
            value,
        );
    }
}

/// Keep TaskMan above the Windows shell as well as ordinary top-level windows.
///
/// The taskbar and ordinary topmost windows live in window band 1
/// (`ZBID_DESKTOP`), so reinserting at the front of that band keeps TaskMan
/// above them. The Start menu, search flyout and other immersive shell
/// surfaces live in band 6 (`ZBID_IMMERSIVE_MOBILE`), which no normal window
/// can outrank: `SetWindowBand` to a higher band fails with
/// ERROR_INVALID_PARAMETER (87) from a normal process, and UIAccess (band 2)
/// is still below 6. That is a Windows shell design boundary, not a missing
/// reassert — measured 2026-09-09 and recorded in `known-debt.md`. Do not try
/// to "fix" it with polling or by fighting the shell.
pub fn set_strict_topmost(hwnd: isize, enabled: bool) {
    use std::sync::atomic::Ordering;

    let native = HWND(hwnd as *mut std::ffi::c_void);
    if enabled {
        STRICT_TOPMOST_HWND.store(hwnd, Ordering::Release);
        STRICT_TOPMOST_ENABLED.store(true, Ordering::Release);
        install_strict_topmost_hooks();
        reassert_strict_topmost();
    } else {
        STRICT_TOPMOST_ENABLED.store(false, Ordering::Release);
        STRICT_TOPMOST_HWND.store(0, Ordering::Release);
        remove_strict_topmost_hooks();
        let _ = SetWindowPos(
            native,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING,
        );
    }
}

/// Hide or reveal a window at the COMPOSITOR, without changing whether
/// Windows considers it shown.
///
/// This exists to kill the white flash when the window comes back from the
/// tray. `ShowWindow(SW_HIDE)` drops the window's composed content, and a
/// hidden window receives no `WM_PAINT`, so there is no way to have a frame
/// ready before it appears: DWM composes the empty window first and the app's
/// first frame lands one beat later. Cloaking inverts the order — show the
/// window cloaked so it starts painting, then uncloak once a real frame has
/// been presented.
///
/// A cloaked window is still "visible" to Windows (it keeps its taskbar
/// button and its focus), which is exactly why this is used only for the
/// handful of frames around a restore and never as the tray-hide mechanism.
pub fn set_cloaked(hwnd: isize, cloaked: bool) {
    // While the presentation gate holds the window, revealing it is the gate's
    // decision and nobody else's: an uncloak here would compose exactly the
    // unpainted window the gate exists to prevent. Concealing is always
    // allowed — it can only make the window less visible.
    if !cloaked && super::present_gate::present_gate_held() {
        tracing::debug!(
            hwnd,
            "refusing to uncloak a window the presentation gate holds"
        );
        return;
    }
    set_cloaked_raw(hwnd, cloaked);
}

/// [`set_cloaked`] without the gate's veto, for the gate's own cloak calls and
/// for callers that have already consulted `present_gate::present_gate_held`.
///
/// Reports a refused attribute write instead of discarding it: a caller that
/// believed the window was cloaked would otherwise log a hold that DWM never
/// applied, and wait for a frame the compositor is not withholding.
pub(super) fn set_cloaked_raw(hwnd: isize, cloaked: bool) {
    let hwnd = HWND(hwnd as *mut std::ffi::c_void);
    let applied = set_attr(
        hwnd,
        DWMWA_CLOAK,
        &windows::core::BOOL::from(cloaked).0.cast_unsigned(),
    );
    if !applied {
        tracing::warn!(
            hwnd = hwnd.0 as isize,
            cloaked,
            "DWM refused the window cloak state"
        );
    }
}

/// Mark the whole client area of `hwnd` as needing a repaint, without erasing
/// it (`bErase = FALSE`).
///
/// This is the repair for every path that can cost the window its composed
/// content: a hide/show cycle drops it (`set_cloaked` documents this for
/// SW_HIDE), a cloak suspends composition, and a cloaked window still
/// receives WM_PAINT, whose BeginPaint erases the update region with the
/// presentation gate's background brush. The software renderer cannot see any
/// of that — `IsWindowVisible` stays true across a cloak, so its
/// `presented_while_visible` flag stays set and every present afterwards is
/// damage-only: the retained DIB holds the correct last frame, but nothing
/// re-blits the regions the cycle lost, and they stay background-coloured
/// until some unrelated damage (a hover) covers them.
///
/// Invalidating everything forces the next frame — a WM_PAINT always runs one
/// synchronously — to merge the full update rect into its present set and
/// re-blit the whole client area from the DIB. Because nothing is erased, a
/// frame that cannot run leaves the region invalid instead of destroying
/// more pixels, and the next frame that does run repaints it.
pub fn invalidate_client_area(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    // A null rect is the whole client area.
    let _ = InvalidateRect(Some(HWND(hwnd as *mut std::ffi::c_void)), None, false);
}

/// Whether DWM currently cloaks `hwnd` (by any party: this process's restore
/// cloak, a virtual-desktop switch, or the shell). `false` when it cannot be
/// read, so an unreadable answer never blocks an uncloak decision.
pub fn is_cloaked(hwnd: isize) -> bool {
    use windows::Win32::Graphics::Dwm::DWMWA_CLOAKED;

    window_attribute::<u32>(HWND(hwnd as *mut std::ffi::c_void), DWMWA_CLOAKED)
        .is_ok_and(|cloaked| cloaked != 0)
}

/// Fit `rect` (`[left, top, right, bottom]`, pixels) into `bounds` (the same
/// layout): the window never exceeds `bounds` and is moved so every edge, title
/// bar included, is inside it. Pure so the policy is testable without a second
/// monitor.
///
/// A degenerate `bounds` (a display stack that reports nothing usable) returns
/// `rect` untouched instead of panicking in `clamp` with `min > max`.
pub(crate) fn fit_rect_to_bounds(rect: [i32; 4], bounds: [i32; 4]) -> [i32; 4] {
    let bounds_w = bounds[2] - bounds[0];
    let bounds_h = bounds[3] - bounds[1];
    if bounds_w <= 0 || bounds_h <= 0 {
        return rect;
    }
    let w = (rect[2] - rect[0]).clamp(1, bounds_w);
    let h = (rect[3] - rect[1]).clamp(1, bounds_h);
    let left = rect[0].clamp(bounds[0], bounds[2] - w);
    let top = rect[1].clamp(bounds[1], bounds[3] - h);
    [left, top, left + w, top + h]
}

/// One monitor's full rectangle and work area, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MonitorArea {
    pub rect: [i32; 4],
    pub work: [i32; 4],
}

/// Enumerate the active monitors. Empty means Windows could not answer;
/// callers then fall back to the virtual-desktop rectangle.
fn monitor_areas() -> Vec<MonitorArea> {
    use crate::win::win32::api::GetMonitorInfoW;

    monitors()
        .unwrap_or_default()
        .into_iter()
        .filter_map(GetMonitorInfoW)
        .map(|info| MonitorArea {
            rect: [
                info.rcMonitor.left,
                info.rcMonitor.top,
                info.rcMonitor.right,
                info.rcMonitor.bottom,
            ],
            work: [
                info.rcWork.left,
                info.rcWork.top,
                info.rcWork.right,
                info.rcWork.bottom,
            ],
        })
        .collect()
}

fn rects_intersect(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

/// Squared gap between `rect` and `monitor`; zero when they intersect.
fn monitor_gap_sq(rect: [i32; 4], monitor: [i32; 4]) -> i64 {
    let dx = if rect[2] <= monitor[0] {
        monitor[0] - rect[2]
    } else if rect[0] >= monitor[2] {
        rect[0] - monitor[2]
    } else {
        0
    };
    let dy = if rect[3] <= monitor[1] {
        monitor[1] - rect[3]
    } else if rect[1] >= monitor[3] {
        rect[1] - monitor[3]
    } else {
        0
    };
    let (dx, dy) = (i64::from(dx), i64::from(dy));
    dx * dx + dy * dy
}

/// Fit `rect` so it is reachable on a real monitor.
///
/// A rect that intersects any monitor keeps the virtual-desktop rule: a
/// window deliberately spanning two monitors must not be shrunk. A rect in a
/// *hole* of a non-rectangular layout (monitor B of an A/B/C/D grid is gone)
/// intersects none, even though it is inside the virtual-screen bounding box;
/// it is moved onto the nearest monitor's work area instead of being left
/// invisible and unreachable.
pub(crate) fn fit_rect_to_monitors(
    rect: [i32; 4],
    monitors: &[MonitorArea],
    desktop: [i32; 4],
) -> [i32; 4] {
    if monitors.is_empty() {
        return fit_rect_to_bounds(rect, desktop);
    }
    if monitors
        .iter()
        .any(|monitor| rects_intersect(rect, monitor.rect))
    {
        return fit_rect_to_bounds(rect, desktop);
    }
    let nearest = monitors
        .iter()
        .min_by_key(|monitor| monitor_gap_sq(rect, monitor.rect))
        .expect("checked non-empty above");
    fit_rect_to_bounds(rect, nearest.work)
}

/// Move/shrink a normal (not minimized, not maximized) window so it is fully
/// inside the virtual desktop — the bounding box of every monitor, NOT the work
/// area of the monitor it happens to be nearest.
///
/// The distinction matters: a window deliberately spanning two monitors is
/// wider than either one, and fitting it into the nearest work area would
/// shrink it on every restore. Only a window that reaches outside the whole
/// desktop (an unplugged monitor, a resolution drop, a save from a layout that
/// no longer exists) is moved, and only one larger than the entire desktop is
/// shrunk. A window in a *hole* of a non-rectangular layout is outside every
/// monitor even though it is inside that bounding box, so it is fitted onto
/// the nearest monitor's work area instead (see [`fit_rect_to_monitors`]).
/// Returns whether the window was moved.
///
/// Safe to call from the UI thread; it never activates the window. It also
/// never touches the cloak, so it cannot reveal a window the
/// [`super::present_gate`] is holding: a held window is moved like any other.
pub fn ensure_window_on_screen(hwnd: isize) -> bool {
    use crate::win::win32::api::{GetSystemMetrics, GetWindowRect, IsZoomed};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SWP_NOACTIVATE, SWP_NOZORDER,
    };

    let Some(window) = live_window(hwnd) else {
        return false;
    };
    if IsIconic(window).as_bool() || IsZoomed(window).as_bool() {
        return false;
    }
    let mut rect = RECT::default();
    if GetWindowRect(window, &mut rect).is_err() {
        return false;
    }
    let (left, top) = (
        GetSystemMetrics(SM_XVIRTUALSCREEN),
        GetSystemMetrics(SM_YVIRTUALSCREEN),
    );
    let (width, height) = (
        GetSystemMetrics(SM_CXVIRTUALSCREEN),
        GetSystemMetrics(SM_CYVIRTUALSCREEN),
    );
    let desktop = [left, top, left + width.max(0), top + height.max(0)];
    let current = [rect.left, rect.top, rect.right, rect.bottom];
    let fitted = fit_rect_to_monitors(current, &monitor_areas(), desktop);
    if fitted == current {
        return false;
    }
    tracing::info!(
        ?current,
        ?fitted,
        ?desktop,
        "moving window back onto the screen"
    );
    SetWindowPos(
        window,
        None,
        fitted[0],
        fitted[1],
        fitted[2] - fitted[0],
        fitted[3] - fitted[1],
        SWP_NOZORDER | SWP_NOACTIVATE,
    )
    .is_ok()
}

/// Outer window position in physical screen pixels, `None` for a dead,
/// minimized or maximized window (whose rect is not the restore geometry).
pub fn window_outer_position_px(hwnd: isize) -> Option<[i32; 2]> {
    use crate::win::win32::api::{GetWindowRect, IsZoomed};
    use windows::Win32::Foundation::RECT;

    let window = live_window(hwnd)?;
    if IsIconic(window).as_bool() || IsZoomed(window).as_bool() {
        return None;
    }
    let mut rect = RECT::default();
    GetWindowRect(window, &mut rect).ok()?;
    Some([rect.left, rect.top])
}

/// Move the window to a physical-pixel position without resizing or
/// activating it. Used at startup instead of a logical position, which winit
/// would scale by the PRIMARY monitor's DPI whatever monitor it names.
pub fn set_window_outer_position_px(hwnd: isize, pos: [i32; 2]) {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER};

    let Some(window) = live_window(hwnd) else {
        return;
    };
    let _ = SetWindowPos(
        window,
        None,
        pos[0],
        pos[1],
        0,
        0,
        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

/// Last-resort visibility repair for a window that should be on screen:
/// uncloak it, restore it if iconic and show it if hidden. Deliberately
/// separate from [`force_foreground`], which must not uncloak because a
/// restore cloaks on purpose for a few frames.
///
/// It also must not undo a [`super::present_gate`] hold: that invisibility is
/// deliberate and ends with a presented frame, so uncloaking here would compose
/// the unpainted window the hold is waiting on. The window *state* is still
/// repaired; `present_gate::present_gate_release` is the one uncloak.
pub fn ensure_presentable(hwnd: isize) {
    use crate::win::win32::api::ShowWindowAsync;
    use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, SW_SHOW};

    let Some(window) = live_window(hwnd) else {
        return;
    };
    if !super::present_gate::present_gate_held() && is_cloaked(hwnd) {
        set_cloaked(hwnd, false);
    }
    if IsIconic(window).as_bool() {
        let _ = ShowWindowAsync(window, SW_RESTORE);
    } else if !IsWindowVisible(window).as_bool() {
        let _ = ShowWindowAsync(window, SW_SHOW);
    }
}

/// Raise `target` above everything in its band, including a lingering
/// `WS_EX_TOPMOST` borderless game window that a plain `HWND_TOP` cannot
/// outrank. Promotes through `HWND_TOPMOST` and, unless always-on-top is on,
/// demotes straight back so the window does not stay pinned.
fn raise_above_topmost(
    target: HWND,
    extra_flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS,
) {
    use std::sync::atomic::Ordering;
    let flags = SWP_NOMOVE | SWP_NOSIZE | extra_flags;
    let _ = SetWindowPos(target, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
    if !STRICT_TOPMOST_ENABLED.load(Ordering::Acquire) {
        let _ = SetWindowPos(target, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
    }
}

/// `hwnd` as a live window handle, or `None` for zero and stale handles.
fn live_window(hwnd: isize) -> Option<HWND> {
    if hwnd == 0 {
        return None;
    }
    let target = HWND(hwnd as *mut std::ffi::c_void);
    crate::win::win32::api::IsWindow(Some(target))
        .as_bool()
        .then_some(target)
}

/// Show, restore, raise and activate `hwnd` without merging anybody's input
/// queue. Safe from any thread.
///
/// On the thread that owns the window everything is synchronous, so the
/// window is up when this returns. From any other thread every call is POSTED
/// instead: a plain `ShowWindow`/`SetWindowPos` against another thread's
/// window waits, with no timeout, for that thread to answer — and the window
/// this is used on is TaskMan's own, whose UI thread is exactly what may be
/// wedged when somebody reaches for a task manager. A target already known
/// to be hung is left alone.
///
/// It cannot override the foreground lock, so over an exclusive-fullscreen
/// window it may flash the taskbar button instead of switching. The one
/// thread allowed to do more uses [`force_foreground_attached`].
///
/// It never touches the cloak: showing and raising a window the
/// [`super::present_gate`] holds is fine — the cloak survives both, and the
/// show it generates is exactly what the gate re-cloaks on and turns into a
/// frame request.
pub fn force_foreground(hwnd: isize) {
    use crate::win::win32::api::GetCurrentThreadId;
    use crate::win::win32::api::{GetWindowThreadProcessId, IsHungAppWindow};

    let Some(target) = live_window(hwnd) else {
        return;
    };
    if GetWindowThreadProcessId(target, None) == GetCurrentThreadId() {
        activate_owned(target);
    } else if !IsHungAppWindow(target).as_bool() {
        activate_foreign(target);
    }
}

/// Ensure `hwnd` owns the keyboard focus when it is the system foreground window.
///
/// On Windows, activating a window from the notification-area tray, via the taskbar,
/// or by clicking the native titlebar/drag area does not always dispatch `WM_SETFOCUS`
/// (e.g. restoring a minimized window causes `DefWindowProc(WM_ACTIVATE)` to skip `SetFocus`
/// because the window is still iconic at activation time). Without keyboard focus on the
/// Win32 window, winit's internal `is_focused` flag stays `false`, causing egui to report
/// `i.focused == false`. This leaves the focused text edit (the search bar) without its
/// accent focus ring and blinking caret even though keystrokes still reach it.
///
/// If our window is currently the foreground window, is visible/unminimized, and does
/// not hold Win32 focus on this thread, claiming focus dispatches `WM_SETFOCUS` and
/// synchronizes winit and egui focus state. Returns whether the window is currently the
/// active, unminimized foreground window.
pub fn sync_foreground_focus(hwnd: isize) -> bool {
    use crate::win::win32::api::{ClipCursor, GetForegroundWindow, IsIconic};
    use crate::win::win32::api::{GetFocus, SetFocus};

    let Some(target) = live_window(hwnd) else {
        return false;
    };
    let is_foreground = GetForegroundWindow() == target;
    if is_foreground && !IsIconic(target).as_bool() {
        if GetFocus() != target {
            let _ = SetFocus(Some(target));
        }
        let _ = ClipCursor(None);
        true
    } else {
        false
    }
}

/// [`force_foreground`] on the window's own thread: nothing here can wait on
/// anybody else.
fn activate_owned(target: HWND) {
    use crate::win::win32::api::SetFocus;
    use crate::win::win32::api::{BringWindowToTop, ClipCursor, SetForegroundWindow, ShowWindow};
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_TOP, SW_RESTORE, SW_SHOW, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    };

    let _ = ShowWindow(
        target,
        if IsIconic(target).as_bool() {
            SW_RESTORE
        } else {
            SW_SHOW
        },
    );
    let _ = SetWindowPos(
        target,
        Some(HWND_TOP),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
    );
    raise_above_topmost(target, SWP_NOACTIVATE);
    let _ = BringWindowToTop(target);
    let _ = SetForegroundWindow(target);
    let _ = SetFocus(Some(target));
    let _ = ClipCursor(None);

    type SwitchToThisWindow = unsafe extern "system" fn(HWND, windows::core::BOOL);
    let switch = Library::loaded("user32.dll")
        .ok()
        // SAFETY: the documented signature.
        .and_then(|user32| unsafe { user32.export::<SwitchToThisWindow>(c"SwitchToThisWindow") });
    if let Some(switch) = switch {
        // SAFETY: takes a handle and a flag.
        unsafe { switch(target, true.into()) };
    }
    let _ = ClipCursor(None);
}

/// [`force_foreground`] from a thread that does not own the window: the same
/// requests, queued to the owner instead of waited on.
///
/// `SwitchToThisWindow` is deliberately absent: it has no asynchronous form,
/// and everything it adds (restoring, raising) is already queued here.
fn activate_foreign(target: HWND) {
    use crate::win::win32::api::{ClipCursor, SetForegroundWindow, ShowWindowAsync};
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_TOP, SW_RESTORE, SW_SHOW, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    };

    let _ = ShowWindowAsync(
        target,
        if IsIconic(target).as_bool() {
            SW_RESTORE
        } else {
            SW_SHOW
        },
    );
    let _ = SetWindowPos(
        target,
        Some(HWND_TOP),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
    );
    raise_above_topmost(target, SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE);
    // Activating a window of another input queue queues the activation
    // to that queue; it does not wait for the owner to process it.
    let _ = SetForegroundWindow(target);
    let _ = ClipCursor(None);
}

/// Take the foreground for `hwnd` over a fullscreen application by merging
/// input queues with the foreground thread for activation.
///
/// Under standard foreground-lock rules a background process cannot steal the
/// foreground, and over an exclusive or borderless fullscreen game a plain
/// `SetForegroundWindow` is dropped or only flashes the taskbar button.
/// Attaching to the FOREGROUND thread bypasses this restriction, allowing
/// the hotkey worker to raise TaskMan over a fullscreen game.
///
/// ## Input queue merge rules
///
/// `AttachThreadInput` merges input queues, and threads that share an input
/// queue stop responding together. The merge is held to the minimum duration
/// needed for activation under these rules:
///
/// * **Only from a thread that pumps its own message queue.** The hotkey
///   worker does and is the only caller; the launcher's startup thread and
///   the UI thread inside `update()` do not.
/// * **The foreground thread is merged with both the worker and target threads.**
///   Windows requires the thread that owns `target` to have foreground rights
///   when `SetForegroundWindow(target)` is called. Both are attached for the
///   activation, and detached immediately once the foreground transition
///   completes (or after a bounded deadline).
/// * **The worker pumps its messages while waiting for the foreground transition.**
///   Windows delivers `WM_ACTIVATE` asynchronously; the worker polls
///   `GetForegroundWindow() == target` with `MsgWaitForMultipleObjects` and
///   pumps so no messages stall.
/// * **A hung target cancels everything**, and a hung foreground window
///   cancels the merge: joining a queue that is not being pumped is how one
///   stuck application takes the desktop's input with it.
/// * **A minimized target is refused.** Activating it hands it the foreground
///   without showing it — Windows does not restore a window it activates —
///   and the call that restores it afterwards is the UI's own. The caller
///   activates once the UI has restored the window.
/// * **Cursor clipping is cleared.** 3D fullscreen games confine the cursor
///   via `ClipCursor`; activating TaskMan unclips the cursor so mouse clicks
///   and movement are unconfined.
///
/// Returns whether `SetForegroundWindow` reported success or `target` became foreground.
pub fn force_foreground_attached(hwnd: isize) -> bool {
    use crate::win::win32::api::{AttachThreadInput, GetCurrentThreadId};
    use crate::win::win32::api::{
        ClipCursor, GetForegroundWindow, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
        MsgWaitForMultipleObjects, SetForegroundWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::QS_ALLINPUT;

    let Some(target) = live_window(hwnd) else {
        return false;
    };
    if IsHungAppWindow(target).as_bool() || IsIconic(target).as_bool() {
        return false;
    }
    let current = GetCurrentThreadId();
    let target_thread = GetWindowThreadProcessId(target, None);
    let foreground = GetForegroundWindow();
    let foreground_thread = if foreground.0.is_null() || IsHungAppWindow(foreground).as_bool() {
        None
    } else {
        let tid = GetWindowThreadProcessId(foreground, None);
        if tid == 0 { None } else { Some(tid) }
    };
    let partner = merge_partner(current, target_thread, foreground_thread);
    let mut attached_worker = false;
    let mut attached_target = false;
    if partner != 0 {
        attached_worker = AttachThreadInput(current, partner, true).as_bool();
        if target_thread != 0 && target_thread != partner {
            attached_target = AttachThreadInput(target_thread, partner, true).as_bool();
        }
    }
    let activated = SetForegroundWindow(target).as_bool();
    let _ = ClipCursor(None);

    if attached_worker || attached_target {
        let deadline = crate::win::win32::api::GetTickCount64() + 60;
        while crate::win::win32::api::GetTickCount64() < deadline {
            if GetForegroundWindow() == target {
                break;
            }
            let remaining = deadline.saturating_sub(crate::win::win32::api::GetTickCount64());
            let timeout = u32::try_from(remaining).unwrap_or(5).min(5);
            let _ = MsgWaitForMultipleObjects(None, false, timeout, QS_ALLINPUT);
            while let Some(msg) = Message::take() {
                msg.dispatch();
            }
        }
        if attached_target {
            let _ = AttachThreadInput(target_thread, partner, false);
        }
        if attached_worker {
            let _ = AttachThreadInput(current, partner, false);
        }
    }
    let _ = ClipCursor(None);

    activated || GetForegroundWindow() == target
}

/// The one thread [`force_foreground_attached`] may merge with, or 0 for none.
///
/// Only a live foreground thread qualifies (`None` covers "no foreground
/// window" and "foreground window hung"), and never this thread — merging a
/// queue with itself is a no-op the detach would then have to guess about —
/// nor the target's: when the target's thread already holds the foreground
/// there is no lock to get past.
fn merge_partner(current: u32, target: u32, foreground: Option<u32>) -> u32 {
    match foreground {
        Some(thread) if thread != 0 && thread != current && thread != target => thread,
        _ => 0,
    }
}

/// Whether the user has Windows' "Transparency effects" turned on.
///
/// Honoring it is not decoration: it is an accessibility and battery setting,
/// and Windows' own apps drop their material when it is off. Unreadable
/// registry state counts as "on", matching the Windows default.
pub fn transparency_effects_enabled() -> bool {
    use super::win32::registry;
    registry::dword(
        registry::CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "EnableTransparency",
    )
    .is_none_or(|value| value != 0)
}

/// Windows system accent color read from the current user's personalization
/// settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemAccent {
    /// Base accent RGB (the color shown in Windows Settings -> Colors and used
    /// in Light mode).
    pub base: [u8; 3],
    /// Windows' pre-computed `AccentLight2` shade (used in Dark mode), present
    /// when `Explorer\Accent\AccentPalette` matches `base`.
    pub light2: Option<[u8; 3]>,
}

/// Parse `DWM\AccentColor` (0xAABBGGRR), fallback `DWM\ColorizationColor`
/// (0xAARRGGBB), and `Explorer\Accent\AccentPalette` (8 RGBA slots where slot
/// 1 is `AccentLight2` and slot 3 is the base `Accent`) into a [`SystemAccent`].
fn parse_system_accent(
    dwm_accent: Option<u32>,
    dwm_colorization: Option<u32>,
    palette: Option<&[u8]>,
) -> Option<SystemAccent> {
    let palette_slot = |idx: usize| -> Option<[u8; 3]> {
        let off = idx * 4;
        let bytes = palette?;
        (bytes.len() >= off + 3).then(|| [bytes[off], bytes[off + 1], bytes[off + 2]])
    };
    let palette_base = palette_slot(3);
    let base = dwm_accent
        .map(|raw| [raw as u8, (raw >> 8) as u8, (raw >> 16) as u8])
        .or(palette_base)
        .or_else(|| dwm_colorization.map(|raw| [(raw >> 16) as u8, (raw >> 8) as u8, raw as u8]))?;
    // Only trust `AccentPalette`'s `AccentLight2` slot when the palette's own
    // base slot matches the active DWM accent color (guards against stale
    // palette entries during color transitions or third-party theme writes).
    let light2 = if palette_base == Some(base) {
        palette_slot(1)
    } else {
        None
    };
    Some(SystemAccent { base, light2 })
}

/// Read the current Windows accent color from the user's registry hive.
/// Returns `None` if no accent color value is present or readable.
pub fn system_accent_color() -> Option<SystemAccent> {
    use super::win32::registry;
    let dwm = r"Software\Microsoft\Windows\DWM";
    let accent = registry::dword(registry::CURRENT_USER, dwm, "AccentColor");
    let colorization = registry::dword(registry::CURRENT_USER, dwm, "ColorizationColor");
    let palette = registry::bytes(
        registry::CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent",
        "AccentPalette",
    );
    parse_system_accent(accent, colorization, palette.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::win32::window::{OwnedWindow, WindowSpec};

    /// COLORREF is byte-reversed against every other color in this codebase.
    /// A wrong order produces a believable colour, not a failure, so it is
    /// pinned: pure red must set the LOW byte.
    #[test]
    fn colorref_is_bgr_ordered() {
        assert_eq!(colorref([0xff, 0x00, 0x00]).0, 0x0000_00ff);
        assert_eq!(colorref([0x00, 0xff, 0x00]).0, 0x0000_ff00);
        assert_eq!(colorref([0x00, 0x00, 0xff]).0, 0x00ff_0000);
        assert_eq!(colorref([0x19, 0x1a, 0x1b]).0, 0x001b_1a19);
    }

    #[test]
    fn parse_system_accent_decodes_abgr_argb_and_palette() {
        // Default Windows 11 blue: DWM AccentColor = 0xFFD47800 (ABGR) -> #0078D4.
        let mut palette = [0u8; 32];
        // Slot 1 = AccentLight2 (#4CC2FF)
        palette[4..7].copy_from_slice(&[0x4c, 0xc2, 0xff]);
        // Slot 3 = Accent (#0078D4)
        palette[12..15].copy_from_slice(&[0x00, 0x78, 0xd4]);
        assert_eq!(
            parse_system_accent(Some(0xFF_D4_78_00), None, Some(&palette)),
            Some(SystemAccent {
                base: [0x00, 0x78, 0xd4],
                light2: Some([0x4c, 0xc2, 0xff]),
            })
        );
        // Stale palette whose slot 3 disagrees with DWM AccentColor must not
        // supply a mismatched light2 shade.
        assert_eq!(
            parse_system_accent(Some(0xFF_23_11_E8), None, Some(&palette)),
            Some(SystemAccent {
                base: [0xe8, 0x11, 0x23],
                light2: None,
            })
        );
        // Fallback to ColorizationColor (ARGB: 0xC4_10_89_3E -> #10893E).
        assert_eq!(
            parse_system_accent(None, Some(0xC4_10_89_3E), None),
            Some(SystemAccent {
                base: [0x10, 0x89, 0x3e],
                light2: None,
            })
        );
        assert_eq!(parse_system_accent(None, None, None), None);
    }

    /// Reads a real registry value; it must answer without panicking and the
    /// Windows default (on) must survive a missing value.
    #[test]
    fn transparency_preference_is_readable() {
        let _ = transparency_effects_enabled();
    }

    /// The Mica capability probe must answer without panicking on any
    /// Windows, and agree with the build number it reads.
    #[test]
    fn mica_capability_probe_is_consistent() {
        let supported = supports_mica();
        // On the Windows 11 dev host this is true; on Windows 10 or older
        // Windows 11 it is false. Either way it must not panic, and the
        // build check must agree with itself.
        assert_eq!(supported, os_build_at_least(22621));
        // A build check against a version older than any supported Windows
        // must always pass; one against a far-future build must always fail.
        assert!(os_build_at_least(1));
        assert!(!os_build_at_least(u32::MAX));
    }

    /// DWMWA_COLOR_DEFAULT must be the documented 0xFFFFFFFF — the value that
    /// hands caption colors back to DWM. A typo here would set an explicit
    /// near-white caption instead of resetting it.
    #[test]
    fn dwm_color_default_is_the_documented_sentinel() {
        assert_eq!(DWMWA_COLOR_DEFAULT, 0xFFFF_FFFF);
        // It must not collide with any color colorref() can produce: those
        // always have a zero high byte (COLORREF is 0x00BBGGRR).
        assert_ne!(DWMWA_COLOR_DEFAULT, colorref([0xff, 0xff, 0xff]).0);
        assert_eq!(colorref([0xff, 0xff, 0xff]).0, 0x00ff_ffff);
    }

    /// `apply` reports Mica active only when the backdrop attribute was
    /// actually accepted. On a real window on Windows 11 22621+ with
    /// transparency effects on, the backdrop call succeeds; the return value
    /// must reflect that. On older Windows it must report false.
    #[test]
    fn apply_reports_mica_active_only_when_backdrop_lands() {
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: windows::Win32::UI::WindowsAndMessaging::WS_POPUP,
            place: [0, 0, 64, 64],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();

        let look = TitleBar {
            caption: [0x20, 0x20, 0x20],
            text: [0xff, 0xff, 0xff],
            border: [0x20, 0x20, 0x20],
            dark: true,
            backdrop: true,
        };
        let mica = apply(hwnd.0 as isize, look);
        // The answer must match the capability probe AND the user's
        // transparency preference: all three are required.
        let expected = supports_mica() && transparency_effects_enabled();
        assert_eq!(
            mica,
            expected,
            "mica={mica} but supports_mica={} and transparency={}",
            supports_mica(),
            transparency_effects_enabled()
        );

        // With backdrop off, apply must always report false regardless of
        // capability.
        let no_mica = apply(
            hwnd.0 as isize,
            TitleBar {
                backdrop: false,
                ..look
            },
        );
        assert!(!no_mica, "backdrop=false must never report mica_active");
    }

    /// Regression: switching Dark -> Light -> Dark while Mica is active must
    /// keep `DWMWA_USE_IMMERSIVE_DARK_MODE` and `DWMWA_SYSTEMBACKDROP_TYPE`
    /// synchronized at every step.
    #[test]
    fn apply_keeps_dark_mode_and_mica_in_sync_across_theme_switches() {
        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: windows::Win32::UI::WindowsAndMessaging::WS_POPUP,
            place: [0, 0, 64, 64],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();
        let expected_mica = supports_mica() && transparency_effects_enabled();

        let dark_look = TitleBar {
            caption: [0x19, 0x19, 0x19],
            text: [0xff, 0xff, 0xff],
            border: [0x19, 0x19, 0x19],
            dark: true,
            backdrop: true,
        };
        let light_look = TitleBar {
            caption: [0xf3, 0xf3, 0xf3],
            text: [0x1a, 0x1a, 0x1a],
            border: [0xf3, 0xf3, 0xf3],
            dark: false,
            backdrop: true,
        };

        for look in [dark_look, light_look, dark_look] {
            let mica = apply(hwnd.0 as isize, look);
            assert_eq!(mica, expected_mica);
            if let Ok(dark_attr) =
                window_attribute::<windows::core::BOOL>(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE)
            {
                assert_eq!(dark_attr.as_bool(), look.dark);
            }
            if expected_mica
                && let Ok(bt) = window_attribute::<i32>(hwnd, DWMWA_SYSTEMBACKDROP_TYPE)
            {
                assert_eq!(bt, DWMSBT_MAINWINDOW);
            }
        }
    }

    /// A minimized window must not be activated: Windows would hand it the
    /// foreground without showing it, and the UI's restore afterwards has no
    /// right to take the foreground back from a fullscreen game — the hotkey
    /// then left a minimized TaskMan behind the game. The window is never
    /// shown, so nothing appears on the desktop while this runs.
    #[test]
    fn a_minimized_window_is_never_activated() {
        use crate::win::win32::api::GetForegroundWindow;
        use windows::Win32::UI::WindowsAndMessaging::{WS_MINIMIZE, WS_POPUP};

        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_POPUP | WS_MINIMIZE,
            place: [0, 0, 16, 16],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();
        assert!(IsIconic(hwnd).as_bool());
        assert!(!force_foreground_attached(hwnd.0 as isize));
        // The invariant is that the minimized window itself never becomes the
        // foreground — NOT that the foreground is unchanged across the call:
        // on a shared desktop (the CI runner, or parallel tests in this very
        // process calling SetForegroundWindow on their own windows) something
        // else may take the foreground at any moment, and that is not this
        // bug. Asserting equality with a previously read foreground window is
        // what made this test flaky on CI.
        assert_ne!(GetForegroundWindow(), hwnd);
    }

    #[test]
    fn force_foreground_handles_zero_and_invalid_hwnd() {
        // Zero or invalid HWND must gracefully return without panicking.
        force_foreground(0);
        force_foreground(0x12345);
        force_foreground_attached(0);
        force_foreground_attached(0x12345);
    }

    #[test]
    fn sync_foreground_focus_handles_zero_invalid_and_minimized_hwnd() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_MINIMIZE, WS_POPUP};

        assert!(!sync_foreground_focus(0));
        assert!(!sync_foreground_focus(0x12345));

        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_POPUP | WS_MINIMIZE,
            place: [0, 0, 16, 16],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();
        assert!(!sync_foreground_focus(hwnd.0 as isize));
    }

    /// Fullscreen games often confine the mouse cursor with `ClipCursor`.
    /// Activating TaskMan must release the clip so the mouse can reach the entire window.
    #[test]
    fn force_foreground_clears_cursor_clipping() {
        use crate::win::win32::api::ClipCursor;
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{GetClipCursor, WS_POPUP};

        let window = OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            style: WS_POPUP,
            place: [0, 0, 16, 16],
            ..Default::default()
        })
        .expect("test window");
        let hwnd = window.hwnd();

        let small = RECT {
            left: 10,
            top: 10,
            right: 50,
            bottom: 50,
        };
        let _ = ClipCursor(Some(&small));
        let mut clipped = RECT::default();
        // SAFETY: writes one rectangle.
        let _ = unsafe { GetClipCursor(&mut clipped) };
        assert_eq!(clipped, small);

        force_foreground(hwnd.0 as isize);

        let mut after = RECT::default();
        // SAFETY: as above.
        let _ = unsafe { GetClipCursor(&mut after) };
        assert_ne!(after, small);

        let _ = ClipCursor(None);
    }

    /// The work-area fit is the policy behind every "window is off screen"
    /// repair, so each way a layout can go wrong is pinned.
    #[test]
    fn fit_rect_keeps_windows_fully_inside_the_desktop() {
        let desktop = [0, 0, 1920, 1040];
        // Already inside: untouched.
        assert_eq!(
            fit_rect_to_bounds([100, 100, 900, 700], desktop),
            [100, 100, 900, 700]
        );
        // A window deliberately spanning two monitors is WIDER than one monitor
        // but still inside the desktop, so it must not be shrunk.
        assert_eq!(
            fit_rect_to_bounds([0, 100, 3840, 900], [0, 0, 3840, 1040]),
            [0, 100, 3840, 900]
        );
        // On a monitor that was unplugged (far right): pulled back in, size kept.
        assert_eq!(
            fit_rect_to_bounds([3000, 200, 3800, 800], desktop),
            [1120, 200, 1920, 800]
        );
        // Negative coordinates of a monitor that no longer exists.
        assert_eq!(
            fit_rect_to_bounds([-1900, -50, -1100, 550], desktop),
            [0, 0, 800, 600]
        );
        // Larger than the whole (shrunken) desktop: shrunk to it.
        assert_eq!(
            fit_rect_to_bounds([50, 50, 2250, 1450], [0, 0, 1280, 720]),
            [0, 0, 1280, 720]
        );
        // Hanging off the bottom: title bar and bottom edge both visible.
        assert_eq!(
            fit_rect_to_bounds([10, 900, 810, 1500], desktop),
            [10, 440, 810, 1040]
        );
        // Offset desktop (secondary monitor left of the primary).
        assert_eq!(
            fit_rect_to_bounds([-100, 10, 700, 610], [-1920, 0, 0, 1040]),
            [-800, 10, 0, 610]
        );
        // A display stack that reports nothing usable must not panic in `clamp`
        // (this runs on the UI thread, right where the repair was meant to help).
        assert_eq!(
            fit_rect_to_bounds([10, 20, 900, 700], [0, 0, 0, 0]),
            [10, 20, 900, 700]
        );
        assert_eq!(
            fit_rect_to_bounds([10, 20, 900, 700], [100, 100, 50, 50]),
            [10, 20, 900, 700]
        );
    }

    fn area(rect: [i32; 4], work: [i32; 4]) -> MonitorArea {
        MonitorArea { rect, work }
    }

    /// Regression: a non-rectangular monitor layout has a hole inside the
    /// virtual-screen bounding box. A window saved into that hole intersects
    /// no monitor and used to satisfy the bounding-box fit, so it was never
    /// moved and could not be reached.
    #[test]
    fn fit_rect_moves_a_window_out_of_a_layout_hole() {
        let monitors = [
            area([0, 0, 1920, 1080], [0, 0, 1920, 1040]),
            area([0, 1080, 1920, 2160], [0, 1080, 1920, 2120]),
            area([1920, 1080, 3840, 2160], [1920, 1080, 3840, 2120]),
        ];
        let desktop = [0, 0, 3840, 2160];
        let in_hole = [2000, 200, 2600, 800];
        assert!(
            !monitors
                .iter()
                .any(|monitor| rects_intersect(in_hole, monitor.rect)),
            "the fixture must sit in the hole"
        );
        let fitted = fit_rect_to_monitors(in_hole, &monitors, desktop);
        assert_ne!(fitted, in_hole);
        assert!(
            monitors
                .iter()
                .any(|monitor| rects_intersect(fitted, monitor.rect)),
            "the repaired window must be on a real monitor: {fitted:?}"
        );
        assert!(fitted[0] >= desktop[0] && fitted[2] <= desktop[2]);
        assert!(fitted[1] >= desktop[1] && fitted[3] <= desktop[3]);
    }

    /// A window deliberately spanning two real monitors is not in a hole and
    /// must keep its geometry.
    #[test]
    fn fit_rect_leaves_a_monitor_spanning_window_alone() {
        let monitors = [
            area([0, 0, 1920, 1080], [0, 0, 1920, 1040]),
            area([1920, 0, 3840, 1080], [1920, 0, 3840, 1040]),
        ];
        let spanning = [0, 100, 3840, 900];
        assert_eq!(
            fit_rect_to_monitors(spanning, &monitors, [0, 0, 3840, 1080]),
            spanning
        );
    }

    /// No monitor list (Windows could not answer) keeps the old virtual-box
    /// behavior rather than doing nothing.
    #[test]
    fn fit_rect_without_monitors_uses_the_virtual_desktop() {
        assert_eq!(
            fit_rect_to_monitors([3000, 200, 3800, 800], &[], [0, 0, 1920, 1040]),
            fit_rect_to_bounds([3000, 200, 3800, 800], [0, 0, 1920, 1040])
        );
    }

    #[test]
    fn screen_repairs_ignore_dead_handles() {
        assert!(!ensure_window_on_screen(0));
        assert!(!ensure_window_on_screen(0x12345));
        assert_eq!(window_outer_position_px(0), None);
        set_window_outer_position_px(0x12345, [0, 0]);
        ensure_presentable(0);
        assert!(!is_cloaked(0));
    }

    /// The merge partner is only ever a live foreign foreground thread.
    /// When the target already owns the foreground, no merge is needed.
    #[test]
    fn merge_partner_is_only_ever_a_live_foreign_foreground_thread() {
        const CURRENT: u32 = 10;
        const TARGET: u32 = 20;
        const GAME: u32 = 30;
        assert_eq!(merge_partner(CURRENT, TARGET, Some(GAME)), GAME);
        assert_eq!(
            merge_partner(CURRENT, TARGET, Some(TARGET)),
            0,
            "the target's own thread must never be merged with"
        );
        assert_eq!(merge_partner(CURRENT, TARGET, Some(CURRENT)), 0);
        assert_eq!(
            merge_partner(CURRENT, TARGET, None),
            0,
            "no (or a hung) foreground window means no merge"
        );
        assert_eq!(merge_partner(CURRENT, TARGET, Some(0)), 0);
    }
}
