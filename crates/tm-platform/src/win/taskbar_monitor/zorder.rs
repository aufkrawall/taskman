//! Window bands (`CreateWindowInBand` / `GetWindowBand`) and band-1 Z-order
//! repair relative to `Shell_TrayWnd`.

use super::hooks::{IN_ELEVATED_BAND, LIVE_HWND, LIVE_TRAY_HWND};
use super::identity::is_window_cloaked;
use crate::win::win32::api::{
    GetWindow, GetWindowLongPtrW, IsWindowVisible, SetWindowPos, ShowWindow,
};
use crate::win::win32::module::Library;
use crate::win::win32::window::enum_windows;
use std::ops::ControlFlow;
use std::sync::OnceLock;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GWL_EXSTYLE, HMENU, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SW_HIDE,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOSIZE,
    WS_EX_TOPMOST,
};
use windows::core::{BOOL, PCWSTR};

// Native Task Manager's band (`ZBID_SYSTEM_TOOLS`), strictly above
// `Shell_TrayWnd` in band 1 (`ZBID_DESKTOP`) without Explorer ownership.
pub(super) const TASKBAR_MONITOR_BAND: u32 = 16;

pub(super) struct ZOrderScan {
    pub(super) target: HWND,
    pub(super) anchor: HWND,
    pub(super) saw_target: bool,
    pub(super) saw_anchor: bool,
}

pub(super) fn is_window_above(target: HWND, anchor: HWND) -> bool {
    let mut scan = ZOrderScan {
        target,
        anchor,
        saw_target: false,
        saw_anchor: false,
    };
    enum_windows(|hwnd| {
        if hwnd == scan.anchor {
            scan.saw_anchor = true;
            return ControlFlow::Break(());
        }
        scan.saw_target |= hwnd == scan.target;
        ControlFlow::Continue(())
    });
    scan.saw_anchor && scan.saw_target
}

pub(super) struct TaskbarZOrder {
    pub(super) tray: HWND,
    pub(super) widget: HWND,
    pub(super) topmost: bool,
    pub(super) tray_band: Option<u32>,
    pub(super) predecessor: Option<HWND>,
    pub(super) saw_tray: bool,
    pub(super) saw_widget: bool,
    pub(super) visible_after_widget: bool,
}

fn visit_taskbar_z_order(scan: &mut TaskbarZOrder, hwnd: HWND) -> ControlFlow<()> {
    if hwnd == scan.tray {
        scan.saw_tray = true;
        return ControlFlow::Break(());
    }
    if hwnd == scan.widget {
        scan.saw_widget = true;
    } else if IsWindowVisible(hwnd).as_bool()
        && !is_window_cloaked(hwnd)
        && ((GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0) == scan.topmost
        && (scan.tray_band.is_none() || window_band(hwnd) == scan.tray_band)
    {
        scan.predecessor = Some(hwnd);
        scan.visible_after_widget |= scan.saw_widget;
    }
    ControlFlow::Continue(())
}

pub(super) fn hide_and_demote_widget(hwnd: HWND) {
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_NOTOPMOST),
        0,
        0,
        0,
        0,
        SWP_NOMOVE
            | SWP_NOSIZE
            | SWP_NOACTIVATE
            | SWP_NOOWNERZORDER
            | SWP_NOSENDCHANGING
            | SWP_HIDEWINDOW,
    );
    let _ = ShowWindow(hwnd, SW_HIDE);
}

/// Keeps `widget_hwnd` above `tray_hwnd`, never climbing in front of visible
/// popup menus, tray flyouts, or other programs' topmost windows, and never
/// remaining pinned as `TOPMOST` if Explorer itself was demoted behind a
/// fullscreen window.
pub(super) fn ensure_just_above_taskbar(widget_hwnd: HWND, tray_hwnd: HWND) -> bool {
    let tray_topmost = (GetWindowLongPtrW(tray_hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
    let widget_topmost =
        (GetWindowLongPtrW(widget_hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING;

    if !crate::win::win32::api::IsWindow(Some(tray_hwnd)).as_bool() {
        hide_and_demote_widget(widget_hwnd);
        return false;
    }
    let prev = GetWindow(tray_hwnd, GW_HWNDPREV).unwrap_or_default();
    if prev == widget_hwnd && widget_topmost == tray_topmost {
        return true;
    }
    // Hidden bookkeeping windows (e.g. ForegroundStaging) may be inaccessible
    // insertion anchors. They have no visible content to preserve. Enumerate
    // without a fixed cap, and retain ordering below every visible peer instead.
    let mut scan = TaskbarZOrder {
        tray: tray_hwnd,
        widget: widget_hwnd,
        topmost: tray_topmost,
        tray_band: window_band(tray_hwnd),
        predecessor: None,
        saw_tray: false,
        saw_widget: false,
        visible_after_widget: false,
    };
    enum_windows(|hwnd| visit_taskbar_z_order(&mut scan, hwnd));
    if !scan.saw_tray {
        hide_and_demote_widget(widget_hwnd);
        return false;
    }
    if scan.saw_widget && !scan.visible_after_widget && widget_topmost == tray_topmost {
        return true;
    }
    // At the top of the selected band use its marker; never inherit another
    // band's predecessor. No operation changes Explorer's own window or owner.
    let insert_after = if let Some(predecessor) = scan.predecessor {
        predecessor
    } else if tray_topmost {
        HWND_TOPMOST
    } else if widget_topmost {
        HWND_NOTOPMOST
    } else {
        HWND_TOP
    };
    match SetWindowPos(widget_hwnd, Some(insert_after), 0, 0, 0, 0, flags) {
        Ok(()) => true,
        Err(error) => {
            // An inaccessible predecessor (e.g. a higher-integrity window) is not
            // permission to raise above it. Hide and demote only our own popup.
            let was_visible = IsWindowVisible(widget_hwnd).as_bool();
            hide_and_demote_widget(widget_hwnd);
            if was_visible {
                tracing::warn!(%error, "cannot position taskbar monitor; keeping it hidden");
            }
            false
        }
    }
}

/// Repair a taskbar raise in its WinEvent delivery, before posting any heavier
/// work. Only already visible popups participate; fullscreen/auto-hide checks
/// and all rendering remain in refresh. Keeping immediately above the tray also
/// preserves the order below windows that Explorer itself sits behind.
pub(super) fn repair_visible_taskbar_order(widget_hwnd: HWND, tray_hwnd: HWND) {
    if !widget_hwnd.0.is_null()
        && !tray_hwnd.0.is_null()
        && IsWindowVisible(widget_hwnd).as_bool()
        && IsWindowVisible(tray_hwnd).as_bool()
    {
        ensure_just_above_taskbar(widget_hwnd, tray_hwnd);
    }
}

pub(super) fn repair_live_taskbar_order() {
    use std::sync::atomic::Ordering;
    if IN_ELEVATED_BAND.load(Ordering::Acquire) {
        return;
    }
    let widget = LIVE_HWND.load(Ordering::Acquire);
    let tray = LIVE_TRAY_HWND.load(Ordering::Acquire);
    repair_visible_taskbar_order(
        HWND(widget as *mut std::ffi::c_void),
        HWND(tray as *mut std::ffi::c_void),
    );
}

pub(super) type CreateWindowInBandFn = unsafe extern "system" fn(
    u32,
    PCWSTR,
    PCWSTR,
    u32,
    i32,
    i32,
    i32,
    i32,
    HWND,
    HMENU,
    HINSTANCE,
    *const std::ffi::c_void,
    u32,
) -> HWND;
pub(super) type GetWindowBandFn = unsafe extern "system" fn(HWND, *mut u32) -> BOOL;

#[derive(Clone, Copy)]
pub(super) struct BandExports {
    pub(super) create_in_band: Option<CreateWindowInBandFn>,
    pub(super) get_band: Option<GetWindowBandFn>,
}

pub(super) fn band_exports() -> BandExports {
    static EXPORTS: OnceLock<BandExports> = OnceLock::new();
    *EXPORTS.get_or_init(|| {
        let Ok(user32) = Library::loaded("user32.dll") else {
            return BandExports {
                create_in_band: None,
                get_band: None,
            };
        };
        // SAFETY: undocumented, but the signatures have not changed since
        // Windows 8: `CreateWindowInBand` is `CreateWindowExW` plus the band,
        // and `GetWindowBand` writes one number.
        unsafe {
            BandExports {
                create_in_band: user32.export(c"CreateWindowInBand"),
                get_band: user32.export(c"GetWindowBand"),
            }
        }
    })
}

pub(super) fn window_band(hwnd: HWND) -> Option<u32> {
    let get_band = band_exports().get_band?;
    let mut band = 0u32;
    // SAFETY: writes one number to `band`; the handle is validated.
    let ok = unsafe { get_band(hwnd, &mut band) };
    ok.as_bool().then_some(band)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::taskbar_monitor::test_support::{
        DpiContextGuard, TestWindows, create_topmost_test_window, rect, z_order_test_lock,
    };
    use crate::win::taskbar_monitor::test_support::{
        create_test_window, destroy_test_window, elevated_monitor_window, monitor_window,
    };
    use crate::win::win32::com;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;
    use windows::Win32::UI::WindowsAndMessaging::{
        SW_SHOWNOACTIVATE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    #[test]
    fn z_order_check_handles_more_than_128_intervening_windows() {
        let _zorder = z_order_test_lock();
        let mut windows = TestWindows(Vec::new());
        for _ in 0..162 {
            let hwnd = monitor_window();
            // Each window goes directly behind the one before. Raising each to
            // `HWND_TOP` instead does not order them: where that puts a
            // background program's window depends on the foreground window.
            let behind = windows.0.last().copied().unwrap_or(HWND_TOP);
            windows.0.push(hwnd);
            SetWindowPos(
                hwnd,
                Some(behind),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        let top = windows.0[0];
        let bottom = *windows.0.last().unwrap();
        assert!(is_window_above(top, bottom));
        assert!(!is_window_above(bottom, top));
        assert!(!is_window_above(top, top));
    }

    #[test]
    fn widget_stays_above_taskbar_and_below_menus_and_topmost_windows() {
        let _zorder = z_order_test_lock();

        let make_win = |ex_style, owner: Option<HWND>| {
            create_test_window(ex_style, [-200, -200, 10, 10], owner)
        };

        let mock_tray = make_win(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, None);
        let mock_menu = make_win(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, None);
        let widget = make_win(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            None,
        );

        let _ = ShowWindow(mock_tray, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(widget, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(mock_menu, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            mock_menu,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );

        // Both initial placement and steady-state ticks must keep the unowned widget
        // above mock_tray while keeping mock_menu on top.
        ensure_just_above_taskbar(widget, mock_tray);
        assert!(is_window_above(widget, mock_tray));
        assert!(is_window_above(mock_menu, widget));

        ensure_just_above_taskbar(widget, mock_tray);
        assert!(is_window_above(widget, mock_tray));
        assert!(is_window_above(mock_menu, widget));

        destroy_test_window(widget);
        destroy_test_window(mock_menu);
        destroy_test_window(mock_tray);
    }

    #[test]
    fn widget_demotes_with_taskbar_behind_fullscreen_and_restores_on_exit() {
        let _zorder = z_order_test_lock();

        let make_win = |ex_style, owner: Option<HWND>| {
            create_test_window(ex_style, [-200, -200, 10, 10], owner)
        };

        let mock_tray = make_win(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, None);
        let mock_fullscreen = make_win(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, None);
        let mock_menu = make_win(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, None);
        // Match production: no ownership or input-queue attachment to Explorer.
        let widget = make_win(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, None);

        let _ = ShowWindow(mock_fullscreen, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(mock_tray, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(widget, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(mock_menu, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            mock_menu,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );

        ensure_just_above_taskbar(widget, mock_tray);
        assert!(is_window_above(widget, mock_tray));
        assert!(is_window_above(mock_menu, widget));

        // Simulate Explorer demoting Shell_TrayWnd, then process its shell event.
        // Only our window may be repositioned; Explorer remains in the normal band.
        let _ = SetWindowPos(
            mock_tray,
            Some(mock_fullscreen),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        ensure_just_above_taskbar(widget, mock_tray);
        let widget_ex = GetWindowLongPtrW(widget, GWL_EXSTYLE) as u32;
        assert_eq!(
            widget_ex & WS_EX_TOPMOST.0,
            0,
            "widget must not stay TOPMOST when taskbar itself was demoted"
        );
        assert_eq!(
            GetWindowLongPtrW(mock_tray, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0,
            0
        );
        assert!(
            is_window_above(mock_fullscreen, widget),
            "widget must sit behind normal-band fullscreen window when taskbar is demoted"
        );

        // Simulate exiting fullscreen: Shell_TrayWnd re-enters TOPMOST band.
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
            mock_menu,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        ensure_just_above_taskbar(widget, mock_tray);
        assert!(is_window_above(widget, mock_tray));
        assert!(is_window_above(mock_menu, widget));

        destroy_test_window(widget);
        destroy_test_window(mock_menu);
        destroy_test_window(mock_fullscreen);
        destroy_test_window(mock_tray);
    }

    #[test]
    fn elevated_band_window_stays_above_activated_tray_without_z_order_repair() {
        let _zorder = z_order_test_lock();
        com::ensure(COINIT_MULTITHREADED);
        let tray = create_topmost_test_window();
        let (hwnd, in_elevated_band) = elevated_monitor_window();
        let _windows = TestWindows(vec![tray, hwnd]);

        assert!(
            GetWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::GW_OWNER)
                .unwrap_or_default()
                .0
                .is_null(),
            "elevated-band widget must remain unowned"
        );
        if in_elevated_band {
            assert_eq!(window_band(hwnd), Some(TASKBAR_MONITOR_BAND));
        } else {
            assert_ne!(window_band(hwnd), Some(TASKBAR_MONITOR_BAND));
        }

        let bar = rect(-20_000, -20_000, -18_080, -19_952);
        let _ = ShowWindow(tray, SW_SHOWNOACTIVATE);
        SetWindowPos(
            tray,
            Some(HWND_TOPMOST),
            bar.left,
            bar.top,
            bar.width(),
            bar.height(),
            SWP_NOACTIVATE,
        )
        .unwrap();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bar.left + 100,
            bar.top + 4,
            160,
            40,
            SWP_NOACTIVATE,
        )
        .unwrap();
        assert!(is_window_above(hwnd, tray));

        // Simulate Band-1 taskbar activation moving `tray` to the top of Band 1.
        // Without calling `repair_visible_taskbar_order`, a Band-16 widget must
        // remain above `tray` natively; on hosts that fall back to Band 1,
        // `ensure_just_above_taskbar` must recover the order cleanly.
        if in_elevated_band {
            for _ in 0..3 {
                SetWindowPos(
                    tray,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
                .unwrap();
                assert!(
                    is_window_above(hwnd, tray),
                    "Band-{TASKBAR_MONITOR_BAND} widget must never fall below activated Band-1 tray"
                );
                assert!(IsWindowVisible(hwnd).as_bool());
            }
        } else {
            SetWindowPos(
                tray,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
            assert!(ensure_just_above_taskbar(hwnd, tray));
            assert!(is_window_above(hwnd, tray));
        }
    }

    #[test]
    fn band1_ensure_just_above_taskbar_ignores_cross_band_topmost_windows() {
        let _zorder = z_order_test_lock();
        let _dpi = DpiContextGuard::per_monitor_v2();
        let tray = create_topmost_test_window();
        let widget = monitor_window();
        let (higher_band_win, elevated) = elevated_monitor_window();
        let _windows = TestWindows(vec![tray, widget, higher_band_win]);
        if !elevated {
            return;
        }

        let _ = ShowWindow(tray, SW_SHOWNOACTIVATE);
        SetWindowPos(
            tray,
            Some(HWND_TOPMOST),
            -25_000,
            -25_000,
            400,
            40,
            SWP_NOACTIVATE,
        )
        .unwrap();
        let _ = ShowWindow(higher_band_win, SW_SHOWNOACTIVATE);
        SetWindowPos(
            higher_band_win,
            Some(HWND_TOPMOST),
            -25_000,
            -25_100,
            400,
            140,
            SWP_NOACTIVATE,
        )
        .unwrap();
        let _ = ShowWindow(widget, SW_SHOWNOACTIVATE);
        SetWindowPos(
            widget,
            Some(HWND_TOPMOST),
            -24_900,
            -25_000,
            120,
            40,
            SWP_NOACTIVATE,
        )
        .unwrap();
        // Put Band-1 tray above Band-1 widget so repair must choose a Band-1 anchor
        // without picking `higher_band_win` (band 16) as `insert_after`.
        SetWindowPos(
            tray,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE,
        )
        .unwrap();

        assert!(
            ensure_just_above_taskbar(widget, tray),
            "cross-band higher window above Band-1 tray must not break Band-1 repair"
        );
        assert!(
            IsWindowVisible(widget).as_bool(),
            "Band-1 widget must stay visible when higher-band window sits above tray"
        );
        assert!(
            is_window_above(widget, tray),
            "Band-1 widget must remain immediately above Band-1 tray"
        );
    }
}
