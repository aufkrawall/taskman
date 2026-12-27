//! Taskbar environment probe and fullscreen / auto-hide suppression.

use super::PixelRect;
use super::identity::{
    is_desktop_shell_class, is_non_occluding_shell_host_window, is_transparent_overlay,
    is_window_cloaked,
};
#[cfg(test)]
use super::occlusion::scan_above_tray_in_band;
use super::occlusion::{PrecheckedOcclusion, scan_above_tray};
use super::zorder::is_window_above;
use crate::win::win32::api::{
    GetDesktopWindow, GetDpiForWindow, GetForegroundWindow, GetShellWindow, GetWindowLongPtrW,
    GetWindowRect, IsIconic, IsWindowVisible, MonitorFromWindow, SHQueryUserNotificationState,
};
use crate::win::win32::window::{find_child, taskbar_auto_hides};
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::Shell::{QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, WS_CAPTION, WS_MAXIMIZE};

#[derive(Clone, Copy)]
pub(super) struct TaskbarEnv {
    pub(super) tray_hwnd: HWND,
    pub(super) taskbar_rect: PixelRect,
    pub(super) tray_notify_rect: Option<PixelRect>,
    pub(super) dpi: u32,
}

pub(super) enum TaskbarEnvProbe {
    Ready {
        env: TaskbarEnv,
        prechecked_occlusion: Option<PrecheckedOcclusion>,
        topmost_tids: Vec<u32>,
    },
    Fullscreen {
        suppressor: Option<HWND>,
        fg_covers_monitor: bool,
    },
    Unavailable(&'static str),
}

pub(super) fn probe_taskbar_env(
    tray_hwnd: HWND,
    own_hwnd: HWND,
    occlusion_probe: Option<PixelRect>,
    excluded_tids: Option<&[u32]>,
) -> TaskbarEnvProbe {
    if tray_hwnd.0.is_null()
        || !IsWindowVisible(tray_hwnd).as_bool()
        || is_window_cloaked(tray_hwnd)
    {
        return TaskbarEnvProbe::Unavailable("tray_unavailable");
    }
    let mut tray_r = RECT::default();
    if GetWindowRect(tray_hwnd, &mut tray_r).is_err() {
        return TaskbarEnvProbe::Unavailable("tray_unavailable");
    }
    let taskbar_rect = PixelRect::from_win32(tray_r);
    if taskbar_rect.is_empty() {
        return TaskbarEnvProbe::Unavailable("tray_unavailable");
    }

    let monitor: HMONITOR = MonitorFromWindow(tray_hwnd, MONITOR_DEFAULTTOPRIMARY);
    let Some(mi) = crate::win::win32::api::GetMonitorInfoW(monitor) else {
        return TaskbarEnvProbe::Unavailable("monitor_unavailable");
    };
    let monitor_rect = PixelRect::from_win32(mi.rcMonitor);

    if is_taskbar_autohidden(taskbar_rect, monitor_rect) {
        return TaskbarEnvProbe::Unavailable("tray_autohidden");
    }

    let (fg_fs, fg_covers_monitor, fg_suppressor) =
        fullscreen_covering_monitor_state(monitor, monitor_rect, tray_hwnd, own_hwnd);
    if fg_covers_monitor {
        return TaskbarEnvProbe::Fullscreen {
            suppressor: fg_suppressor,
            fg_covers_monitor: true,
        };
    }

    let summary = scan_above_tray(
        tray_hwnd,
        own_hwnd,
        Some(monitor_rect),
        occlusion_probe,
        excluded_tids,
    );
    if let Some(above_suppressor) = summary.fullscreen_coverer {
        return TaskbarEnvProbe::Fullscreen {
            suppressor: Some(above_suppressor),
            fg_covers_monitor: false,
        };
    }
    if fg_fs {
        return TaskbarEnvProbe::Fullscreen {
            suppressor: fg_suppressor,
            fg_covers_monitor: false,
        };
    }

    let notify_hwnd = find_child(tray_hwnd, "TrayNotifyWnd");
    let tray_notify_rect = notify_hwnd.and_then(|h| {
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok()?;
        let pr = PixelRect::from_win32(r);
        (!pr.is_empty()).then_some(pr)
    });

    let dpi = GetDpiForWindow(tray_hwnd);
    let occlusion = summary.occlusion;
    let occluder_rects = Arc::new(summary.occluder_rects);
    TaskbarEnvProbe::Ready {
        env: TaskbarEnv {
            tray_hwnd,
            taskbar_rect,
            tray_notify_rect,
            dpi: if dpi == 0 { 96 } else { dpi },
        },
        prechecked_occlusion: occlusion_probe
            .zip(occlusion)
            .map(|(rect, check)| (rect, check, occluder_rects)),
        topmost_tids: summary.topmost_tids,
    }
}

pub(super) fn is_taskbar_autohidden(taskbar_rect: PixelRect, monitor_rect: PixelRect) -> bool {
    // Geometry first: `ABM_GETSTATE` is a synchronous cross-process message to
    // Explorer (~25 µs, and it waits on a hung Explorer). Only a taskbar that
    // actually looks slid away needs the auto-hide confirmation.
    if !taskbar_slid_offscreen(taskbar_rect, monitor_rect) {
        return false;
    }
    taskbar_auto_hides()
}

pub(super) fn taskbar_slid_offscreen(taskbar_rect: PixelRect, monitor_rect: PixelRect) -> bool {
    // When an auto-hide taskbar collapses, Windows leaves only a ~2 px sliver
    // inside the monitor edge.
    let vis_left = taskbar_rect.left.max(monitor_rect.left);
    let vis_top = taskbar_rect.top.max(monitor_rect.top);
    let vis_right = taskbar_rect.right.min(monitor_rect.right);
    let vis_bottom = taskbar_rect.bottom.min(monitor_rect.bottom);
    (vis_right - vis_left) <= 8 || (vis_bottom - vis_top) <= 8
}

fn fullscreen_covering_monitor_state(
    taskbar_monitor: HMONITOR,
    monitor_rect: PixelRect,
    tray_hwnd: HWND,
    own_hwnd: HWND,
) -> (bool, bool, Option<HWND>) {
    let fg = GetForegroundWindow();
    if fg.0.is_null() || fg == tray_hwnd || fg == own_hwnd {
        return (false, false, None);
    }
    let desktop = GetDesktopWindow();
    let shell = GetShellWindow();
    if fg == desktop || fg == shell {
        return (false, false, None);
    }
    if !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
        return (false, false, None);
    }
    if is_window_cloaked(fg) || is_transparent_overlay(fg) {
        return (false, false, None);
    }
    let fg_mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONULL);
    if fg_mon != taskbar_monitor {
        return (false, false, None);
    }
    if is_desktop_shell_class(fg) || is_non_occluding_shell_host_window(fg) {
        return (false, false, None);
    }
    let fg_style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
    let fg_covers = !is_captioned_maximized_style(fg_style) && {
        let mut fg_rect = RECT::default();
        GetWindowRect(fg, &mut fg_rect).is_ok()
            && PixelRect::from_win32(fg_rect).covers(monitor_rect)
    };
    if fg_covers {
        return (true, true, Some(fg));
    }
    // `SHQueryUserNotificationState` is session-global; only suppress when `fg`
    // is actually ordered above `tray_hwnd` on this monitor (avoiding false
    // hides from secondary-monitor D3D/presentations or post-exit QUNS lag).
    // The Z-order test runs first: it stops at the tray and is false for every
    // ordinary foreground window, which skips the costlier shell query.
    if is_window_above(fg, tray_hwnd)
        && let Ok(state) = SHQueryUserNotificationState()
        && (state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE)
    {
        return (true, false, Some(fg));
    }
    (false, false, None)
}

/// A maximized window with a standard caption is not a fullscreen app, even
/// when its frame covers the whole monitor: with an auto-hide taskbar the work
/// area is the full monitor, so every maximized window's (border-inflated)
/// rect covers it. Windows keeps revealing the taskbar over such windows, so
/// the widget must not treat them as suppressors either.
pub(super) fn is_captioned_maximized_style(style: u32) -> bool {
    (style & WS_MAXIMIZE.0) != 0 && (style & WS_CAPTION.0) == WS_CAPTION.0
}

pub(super) fn fullscreen_above_result(
    saw_tray: bool,
    tray_band: Option<u32>,
    covered: bool,
) -> bool {
    // Windows 11 promotes `Shell_TrayWnd` into band 6 (`ZBID_IMMERSIVE_MOGO`)
    // when Start/Search opens, and `EnumWindows` omits immersive bands from
    // non-immersive callers; windows in bands above `tray_band` still cover it.
    covered && (saw_tray || tray_band.is_some_and(|band| band > 1))
}

#[cfg(test)]
pub(super) fn fullscreen_window_above_taskbar_in_band(
    monitor_rect: PixelRect,
    tray_hwnd: HWND,
    own_hwnd: HWND,
    tray_band: Option<u32>,
) -> Option<HWND> {
    scan_above_tray_in_band(
        tray_hwnd,
        own_hwnd,
        tray_band,
        Some(monitor_rect),
        None,
        None,
        false,
    )
    .0
    .fullscreen_coverer
}

#[cfg(test)]
pub(super) fn is_fullscreen_window_above_taskbar_in_band(
    monitor_rect: PixelRect,
    tray_hwnd: HWND,
    own_hwnd: HWND,
    tray_band: Option<u32>,
) -> bool {
    fullscreen_window_above_taskbar_in_band(monitor_rect, tray_hwnd, own_hwnd, tray_band).is_some()
}

#[cfg(test)]
pub(super) fn is_fullscreen_window_above_taskbar(
    monitor_rect: PixelRect,
    tray_hwnd: HWND,
    own_hwnd: HWND,
) -> bool {
    scan_above_tray(tray_hwnd, own_hwnd, Some(monitor_rect), None, None)
        .fullscreen_coverer
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::taskbar_monitor::test_support::{create_test_window, destroy_test_window};
    use crate::win::taskbar_monitor::test_support::{rect, z_order_test_lock};
    use crate::win::win32::api::{SetWindowPos, ShowWindow};
    use crate::win::win32::info::set_window_attribute;
    use crate::win::win32::window::set_extended_style;

    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, HWND_TOPMOST, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::BOOL;

    #[test]
    fn autohide_sliver_detection_hides_widget() {
        let monitor = PixelRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let collapsed = PixelRect {
            left: 0,
            top: 1078,
            right: 1920,
            bottom: 1080,
        };
        let expanded = PixelRect {
            left: 0,
            top: 1032,
            right: 1920,
            bottom: 1080,
        };
        assert!(taskbar_slid_offscreen(collapsed, monitor));
        assert!(!taskbar_slid_offscreen(expanded, monitor));
    }

    #[test]
    fn fullscreen_covers_check_matches_exact_or_oversized_windows() {
        let monitor = PixelRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let maximized = PixelRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let borderless_fs = PixelRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(!maximized.covers(monitor));
        assert!(borderless_fs.covers(monitor));
    }

    #[test]
    fn fullscreen_above_taskbar_stays_detected_under_alt_tab_and_ignores_cloaked_or_transparent() {
        let _zorder = z_order_test_lock();
        use windows::Win32::Graphics::Dwm::DWMWA_CLOAK;
        use windows::Win32::UI::WindowsAndMessaging::HWND_TOP;

        let mock_monitor = rect(-10_000, -10_000, -9_900, -9_900);

        let make_win = |ex_style, x: i32, y: i32, w: i32, h: i32| {
            create_test_window(ex_style, [x, y, w, h], None)
        };

        let mock_tray = make_win(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            -10_000,
            -9_940,
            100,
            40,
        );
        let mock_fullscreen = make_win(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            -10_000,
            -10_000,
            100,
            100,
        );
        // Smaller centered overlay simulating the Windows Alt+Tab switcher above both.
        let mock_switcher = make_win(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            -9_980,
            -9_980,
            60,
            60,
        );

        let _ = ShowWindow(mock_fullscreen, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(mock_tray, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(mock_switcher, SW_SHOWNOACTIVATE);
        // Normal desktop: tray is TOPMOST above fullscreen/normal windows; switcher alone
        // does not cover the monitor.
        let _ = SetWindowPos(
            mock_tray,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            mock_switcher,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        assert!(
            !is_fullscreen_window_above_taskbar(mock_monitor, mock_tray, HWND::default()),
            "taskbar above normal windows with Alt+Tab dialog on top must remain visible"
        );

        // Fullscreen game active and user holds Alt+Tab: taskbar stays demoted behind
        // mock_fullscreen while mock_switcher sits on top of both.
        let _ = SetWindowPos(
            mock_tray,
            Some(windows::Win32::UI::WindowsAndMessaging::HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            mock_fullscreen,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        assert!(
            is_fullscreen_window_above_taskbar(mock_monitor, mock_tray, HWND::default()),
            "fullscreen window behind Alt+Tab switcher and above demoted taskbar must hide widget"
        );

        // If the fullscreen window is click-through transparent, it must not suppress the widget.
        let orig_ex = GetWindowLongPtrW(mock_fullscreen, GWL_EXSTYLE);
        set_extended_style(
            mock_fullscreen,
            orig_ex | (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize,
        );

        assert!(
            !is_fullscreen_window_above_taskbar(mock_monitor, mock_tray, HWND::default()),
            "click-through transparent overlay must not suppress taskbar monitor"
        );
        set_extended_style(mock_fullscreen, orig_ex);

        assert!(is_fullscreen_window_above_taskbar(
            mock_monitor,
            mock_tray,
            HWND::default()
        ));

        // If the fullscreen window is cloaked (e.g. another virtual desktop), ignore it.
        let cloak_on = BOOL::from(true);
        if set_window_attribute(mock_fullscreen, DWMWA_CLOAK, &cloak_on).is_ok() {
            assert!(
                !is_fullscreen_window_above_taskbar(mock_monitor, mock_tray, HWND::default()),
                "cloaked fullscreen window must not suppress taskbar monitor"
            );
            let cloak_off = BOOL::from(false);
            let _ = set_window_attribute(mock_fullscreen, DWMWA_CLOAK, &cloak_off);
        }

        // Hiding the fullscreen window restores visibility.
        let _ = ShowWindow(mock_fullscreen, SW_HIDE);
        assert!(!is_fullscreen_window_above_taskbar(
            mock_monitor,
            mock_tray,
            HWND::default()
        ));

        destroy_test_window(mock_switcher);
        destroy_test_window(mock_fullscreen);
        destroy_test_window(mock_tray);
    }

    #[test]
    fn maximized_captioned_windows_are_not_fullscreen_suppressors() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_BORDER, WS_OVERLAPPEDWINDOW};
        assert!(is_captioned_maximized_style(
            (WS_OVERLAPPEDWINDOW | WS_MAXIMIZE).0
        ));
        assert!(!is_captioned_maximized_style(WS_OVERLAPPEDWINDOW.0));
        assert!(
            !is_captioned_maximized_style((WS_POPUP | WS_MAXIMIZE).0),
            "borderless fullscreen apps may be maximized popups"
        );
        assert!(
            !is_captioned_maximized_style((WS_POPUP | WS_BORDER | WS_MAXIMIZE).0),
            "a border alone is not a caption"
        );
        // Why the rect test alone is wrong: with an auto-hide taskbar the work
        // area is the monitor, so a maximized frame (inflated by its borders)
        // covers the whole monitor although the taskbar still reveals over it.
        let monitor = rect(0, 0, 1920, 1080);
        assert!(rect(-8, -8, 1928, 1088).covers(monitor));
    }
}
