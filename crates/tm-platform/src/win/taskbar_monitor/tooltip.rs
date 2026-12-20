//! Owned tracking tooltip for the taskbar monitor.
//!
//! The tooltip is shown manually so its lifetime follows the monitor's hover
//! and visibility state. Its UTF-16 buffer stays owned by `Tooltip` until the
//! next update or destruction, and its position is kept outside the owner's
//! rectangle so the monitor's occlusion policy does not hide the owner.

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, SetWindowTheme, TOOLTIPS_CLASSW,
    TTF_ABSOLUTE, TTF_IDISHWND, TTF_TRACK, TTM_ADDTOOLW, TTM_GETTOOLCOUNT, TTM_SETMARGIN,
    TTM_SETMAXTIPWIDTH, TTM_SETTIPBKCOLOR, TTM_SETTIPTEXTCOLOR, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetClientRect, GetWindowRect, IsWindow, SendMessageW,
    WINDOW_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Error, PWSTR};

const MAX_TIP_WIDTH: i32 = 480;
/// Space between the text and the bubble edge, in pixels at 96 DPI. The
/// control's own margin is zero, which leaves the text touching the border;
/// these roughly match the Windows 11 tray tooltips.
const MARGIN_X: i32 = 6;
const MARGIN_Y: i32 = 3;
/// `TTTOOLINFOW_V2_SIZE` from CommCtrl.h. The app has no comctl32 v6
/// manifest, and controls loaded without it can reject the newer 72-byte V3
/// structure during `TTM_ADDTOOLW` registration.
const TOOL_INFO_CB_SIZE: u32 = 64;
/// Where a tooltip is parked while it is activated and sized. With
/// `TTF_ABSOLUTE` the control does not clamp tracked positions to a monitor,
/// so nothing is visible until the real placement is sent.
const PARKED_POSITION: (i32, i32) = (-32000, -32000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TooltipColors {
    background: [u8; 3],
    text: [u8; 3],
}

/// Applies the DPI-scaled text margin. Cheap, and repeated on every show so a
/// monitor DPI change is picked up by the long-lived control.
fn apply_margin(tooltip: HWND, owner: HWND) {
    let mut margin = margin_for_dpi(unsafe { GetDpiForWindow(owner) });
    // SAFETY: `margin` outlives this synchronous message.
    unsafe {
        let _ = SendMessageW(
            tooltip,
            TTM_SETMARGIN,
            None,
            Some(LPARAM(&mut margin as *mut RECT as isize)),
        );
    }
}

impl TooltipColors {
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                background: [0x2b, 0x2b, 0x2b],
                text: [0xff, 0xff, 0xff],
            }
        } else {
            Self {
                background: [0xff, 0xff, 0xff],
                text: [0x1a, 0x1a, 0x1a],
            }
        }
    }

    fn apply(self, hwnd: HWND) {
        unsafe {
            let _ = SendMessageW(
                hwnd,
                TTM_SETTIPBKCOLOR,
                Some(WPARAM(colorref(self.background).0 as usize)),
                None,
            );
            let _ = SendMessageW(
                hwnd,
                TTM_SETTIPTEXTCOLOR,
                Some(WPARAM(colorref(self.text).0 as usize)),
                None,
            );
        }
    }
}

/// Text margin for the given DPI (`0` = unknown, treated as 96).
fn margin_for_dpi(dpi: u32) -> RECT {
    let dpi = if dpi == 0 { 96 } else { dpi as i32 };
    let scale = |px: i32| (px * dpi + 48) / 96;
    RECT {
        left: scale(MARGIN_X),
        top: scale(MARGIN_Y),
        right: scale(MARGIN_X),
        bottom: scale(MARGIN_Y),
    }
}

fn colorref([r, g, b]: [u8; 3]) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

pub(super) struct Tooltip {
    hwnd: HWND,
    owner: HWND,
    instance: HINSTANCE,
    text: Vec<u16>,
    colors: TooltipColors,
    visible: bool,
    last_position: Option<(i32, i32)>,
    /// Every position actually sent to the control, so tests can prove the
    /// tooltip is never first placed somewhere it then has to leave.
    #[cfg(test)]
    tracked: Vec<(i32, i32)>,
}

impl Tooltip {
    pub(super) fn new(owner: HWND, dark: bool) -> Result<Self, String> {
        unsafe {
            let controls = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            };
            if !InitCommonControlsEx(&controls).as_bool() {
                return Err(format!(
                    "InitCommonControlsEx failed: {}",
                    Error::from_thread()
                ));
            }
            let module = GetModuleHandleW(None)
                .map_err(|error| format!("GetModuleHandleW failed: {error}"))?;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                windows::core::w!(""),
                WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
            .map_err(|error| format!("CreateWindowExW for taskbar tooltip failed: {error}"))?;
            // Visual styles override the tooltip color messages. Disable them
            // for this control so the explicit Windows light/dark palette is
            // what actually reaches the screen instead of the default yellow.
            let _ = SetWindowTheme(hwnd, windows::core::w!(""), windows::core::w!(""));
            // Match the small-radius (4 px) corners of Windows 11 tooltips. Best effort: builds that
            // predate the attribute reject it and keep square corners.
            let corner = DWMWCP_ROUNDSMALL;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let _ = SendMessageW(
                hwnd,
                TTM_SETMAXTIPWIDTH,
                Some(WPARAM(0)),
                Some(LPARAM(MAX_TIP_WIDTH as isize)),
            );
            let colors = TooltipColors::for_theme(dark);
            apply_margin(hwnd, owner);
            let mut tooltip = Self {
                hwnd,
                owner,
                instance: HINSTANCE(module.0),
                text: " ".encode_utf16().chain(std::iter::once(0)).collect(),
                colors,
                visible: false,
                last_position: None,
                #[cfg(test)]
                tracked: Vec::new(),
            };
            let mut info = tooltip.tool_info();
            let added = SendMessageW(
                hwnd,
                TTM_ADDTOOLW,
                None,
                Some(LPARAM(&mut info as *mut TTTOOLINFOW as isize)),
            );
            let count = SendMessageW(hwnd, TTM_GETTOOLCOUNT, None, None);
            if added.0 == 0 && count.0 == 0 {
                let error = format!(
                    "TTM_ADDTOOLW failed (added={}, count={}, cbSize={}): {}",
                    added.0,
                    count.0,
                    info.cbSize,
                    Error::from_thread()
                );
                let _ = DestroyWindow(hwnd);
                return Err(error);
            }
            colors.apply(hwnd);
            Ok(tooltip)
        }
    }

    pub(super) fn is_visible(&self) -> bool {
        self.visible
    }

    pub(super) fn show(&mut self, text: &str, dark: bool) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        if !self.visible {
            apply_margin(self.hwnd, self.owner);
        }
        let text_changed = self.text != wide;
        self.set_theme(dark);
        if text_changed {
            self.text = wide;
            unsafe {
                let mut info = self.tool_info();
                // SAFETY: `info` and the text buffer remain alive for this
                // synchronous message; the buffer is owned by `self` afterwards.
                let _ = SendMessageW(
                    self.hwnd,
                    TTM_UPDATETIPTEXTW,
                    None,
                    Some(LPARAM(&mut info as *mut TTTOOLINFOW as isize)),
                );
            }
        }

        if !self.visible {
            // The window is 1x1 when created and keeps the size of its last
            // text while hidden, so it cannot be placed correctly before it
            // has been sized for the current text. Activating it where it is
            // placed from that stale size flashed it over the widget before
            // the pass below moved it. Activate it parked off-screen instead,
            // then place it from its real size.
            self.track(PARKED_POSITION.0, PARKED_POSITION.1);
            unsafe {
                let mut info = self.tool_info();
                let _ = SendMessageW(
                    self.hwnd,
                    TTM_TRACKACTIVATE,
                    Some(WPARAM(1)),
                    Some(LPARAM(&mut info as *mut TTTOOLINFOW as isize)),
                );
            }
            self.visible = true;
            self.last_position = None;
        }
        // This is deliberately not tied to WM_MOUSEMOVE. Reactivating a
        // tracking tooltip on every pointer event makes Win32 hide/show it and
        // produces the flicker this method used to cause.
        self.position();
    }

    pub(super) fn hide(&mut self) {
        if !self.visible {
            self.last_position = None;
            return;
        }
        unsafe {
            let mut info = self.tool_info();
            let _ = SendMessageW(
                self.hwnd,
                TTM_TRACKACTIVATE,
                Some(WPARAM(0)),
                Some(LPARAM(&mut info as *mut TTTOOLINFOW as isize)),
            );
        }
        self.visible = false;
        self.last_position = None;
    }

    fn set_theme(&mut self, dark: bool) {
        let colors = TooltipColors::for_theme(dark);
        if self.colors == colors {
            return;
        }
        self.colors = colors;
        colors.apply(self.hwnd);
        if self.visible {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, true);
            }
        }
    }

    fn tool_info(&mut self) -> TTTOOLINFOW {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: 1,
        };
        unsafe {
            let _ = GetClientRect(self.owner, &mut rect);
        }
        TTTOOLINFOW {
            cbSize: TOOL_INFO_CB_SIZE,
            uFlags: TTF_IDISHWND | TTF_TRACK | TTF_ABSOLUTE,
            hwnd: self.owner,
            uId: self.owner.0 as usize,
            rect,
            hinst: self.instance,
            lpszText: PWSTR(self.text.as_mut_ptr()),
            ..Default::default()
        }
    }

    fn track(&mut self, x: i32, y: i32) {
        if self.last_position == Some((x, y)) {
            return;
        }
        let packed = (x as u32 & 0xffff) | ((y as u32 & 0xffff) << 16);
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                TTM_TRACKPOSITION,
                None,
                Some(LPARAM(packed as isize)),
            );
        }
        self.last_position = Some((x, y));
        #[cfg(test)]
        self.tracked.push((x, y));
    }

    /// Place the tooltip from its current window size, so it must already be
    /// sized for the current text (see `show`).
    fn position(&mut self) {
        unsafe {
            let mut owner_rect = RECT::default();
            let mut tip_rect = RECT::default();
            if GetWindowRect(self.owner, &mut owner_rect).is_err()
                || GetWindowRect(self.hwnd, &mut tip_rect).is_err()
            {
                return;
            }
            let width = (tip_rect.right - tip_rect.left).max(1);
            let height = (tip_rect.bottom - tip_rect.top).max(1);
            let monitor = MonitorFromWindow(self.owner, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !windows::Win32::Graphics::Gdi::GetMonitorInfoW(monitor, &mut info).as_bool() {
                return;
            }
            let work = info.rcWork;
            let max_x = (work.right - width).max(work.left);
            // Anchor to the widget, not the pointer. A tooltip that follows
            // every cursor update can move under the pointer and generate a
            // leave/enter cycle of its own.
            let x = (owner_rect.left + (owner_rect.right - owner_rect.left - width) / 2)
                .clamp(work.left, max_x);
            let above = owner_rect.top - height - 8;
            let below = owner_rect.bottom + 8;
            let max_y = (work.bottom - height).max(work.top);
            let mut y = if above >= work.top { above } else { below };
            y = y.clamp(work.top, max_y);
            if intersects(x, y, width, height, owner_rect) {
                y = below.clamp(work.top, max_y);
            }
            if intersects(x, y, width, height, owner_rect) {
                y = above.clamp(work.top, max_y);
            }
            self.track(x, y);
        }
    }
}

impl Drop for Tooltip {
    fn drop(&mut self) {
        self.hide();
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn intersects(x: i32, y: i32, width: i32, height: i32, other: RECT) -> bool {
    x < other.right && x + width > other.left && y < other.bottom && y + height > other.top
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersection_rejects_touching_edges() {
        let owner = RECT {
            left: 10,
            top: 10,
            right: 20,
            bottom: 20,
        };
        assert!(!intersects(0, 0, 10, 10, owner));
        assert!(intersects(9, 9, 10, 10, owner));
    }

    #[test]
    fn margin_scales_with_dpi_and_defaults_to_96() {
        let base = margin_for_dpi(96);
        assert_eq!(
            (base.left, base.top, base.right, base.bottom),
            (MARGIN_X, MARGIN_Y, MARGIN_X, MARGIN_Y)
        );
        assert_eq!(margin_for_dpi(0).left, MARGIN_X);
        let double = margin_for_dpi(192);
        assert_eq!((double.left, double.top), (MARGIN_X * 2, MARGIN_Y * 2));
    }

    #[test]
    fn tracking_tooltip_shows_and_hides_a_native_window() {
        use crate::win::taskbar_monitor::test_support::TestWindows;
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::UI::Controls::{TTM_GETMARGIN, TTM_GETTIPBKCOLOR, TTM_GETTIPTEXTCOLOR};
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SW_SHOWNOACTIVATE, ShowWindow,
        };
        use windows::core::w;

        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let module = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let owner = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Tooltip owner"),
                WS_POPUP,
                100,
                100,
                320,
                48,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        }
        .expect("owner window");
        let _windows = TestWindows(vec![owner]);
        unsafe {
            let _ = ShowWindow(owner, SW_SHOWNOACTIVATE);
        }

        let mut tooltip = Tooltip::new(owner, true).expect("tracking tooltip creation");
        // Windows 11 accepts the corner preference; older builds reject it, in
        // which case the readback itself fails and there is nothing to check.
        let mut corner = DWM_WINDOW_CORNER_PREFERENCE::default();
        let readback = unsafe {
            windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(
                tooltip.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&mut corner as *mut DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        };
        if readback.is_ok() {
            assert_eq!(
                corner, DWMWCP_ROUNDSMALL,
                "tooltip must request small rounded corners"
            );
        }
        tooltip.show("C: 49 GB free of 100 GB", true);
        let mut margin = RECT::default();
        unsafe {
            SendMessageW(
                tooltip.hwnd,
                TTM_GETMARGIN,
                None,
                Some(LPARAM(&mut margin as *mut RECT as isize)),
            );
        }
        let expected = margin_for_dpi(unsafe { GetDpiForWindow(owner) });
        assert_eq!(
            (margin.left, margin.top, margin.right, margin.bottom),
            (expected.left, expected.top, expected.right, expected.bottom),
            "text must keep its padding inside the bubble"
        );
        assert!(tooltip.is_visible());
        assert!(
            unsafe { IsWindowVisible(tooltip.hwnd) }.as_bool(),
            "the native tooltip window must be visible after show"
        );
        assert_eq!(
            unsafe { SendMessageW(tooltip.hwnd, TTM_GETTIPBKCOLOR, None, None) }.0 as u32,
            colorref([0x2b, 0x2b, 0x2b]).0
        );
        assert_eq!(
            unsafe { SendMessageW(tooltip.hwnd, TTM_GETTIPTEXTCOLOR, None, None) }.0 as u32,
            colorref([0xff, 0xff, 0xff]).0
        );
        tooltip.show("C: 49 GB free of 100 GB", false);
        assert_eq!(
            unsafe { SendMessageW(tooltip.hwnd, TTM_GETTIPBKCOLOR, None, None) }.0 as u32,
            colorref([0xff, 0xff, 0xff]).0
        );
        assert_eq!(
            unsafe { SendMessageW(tooltip.hwnd, TTM_GETTIPTEXTCOLOR, None, None) }.0 as u32,
            colorref([0x1a, 0x1a, 0x1a]).0
        );
        tooltip.hide();
        assert!(!unsafe { IsWindowVisible(tooltip.hwnd) }.as_bool());
        unsafe { CoUninitialize() };
    }

    /// Regression: a freshly created tooltip window is 1x1, and a later show
    /// can find it sized for older text. Placing it from that stale size put
    /// it over the owner (the widget) for a moment before the post-activation
    /// pass moved it above the taskbar. The first position sent to the control
    /// must already be the one the tooltip ends up at.
    #[test]
    fn first_show_places_tooltip_once_outside_owner() {
        use crate::win::taskbar_monitor::test_support::TestWindows;
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
        use windows::core::w;

        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let module = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let owner = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Tooltip owner"),
                WS_POPUP,
                100,
                100,
                320,
                48,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        }
        .expect("owner window");
        let _windows = TestWindows(vec![owner]);
        unsafe {
            let _ = ShowWindow(owner, SW_SHOWNOACTIVATE);
        }

        let mut tooltip = Tooltip::new(owner, true).expect("tracking tooltip creation");
        let text = "C: 49 GB free of 100 GB\nD: 700 GB free of 1000 GB";
        // Pass 1: fresh 1x1 window. Pass 2: re-show after text of a different
        // size, so the hidden window still has the previous size.
        for text in [text, "C: 1 GB free of 2 GB", text] {
            tooltip.hide();
            tooltip.tracked.clear();
            tooltip.show(text, true);

            let mut owner_rect = RECT::default();
            let mut tip_rect = RECT::default();
            unsafe {
                GetWindowRect(owner, &mut owner_rect).expect("owner rect");
                GetWindowRect(tooltip.hwnd, &mut tip_rect).expect("tooltip rect");
            }
            assert_eq!(
                tooltip.tracked.first(),
                Some(&PARKED_POSITION),
                "activation must happen parked off-screen"
            );
            let on_screen: Vec<_> = tooltip
                .tracked
                .iter()
                .copied()
                .filter(|&p| p != PARKED_POSITION)
                .collect();
            assert_eq!(
                on_screen,
                vec![(tip_rect.left, tip_rect.top)],
                "tooltip must be placed on screen exactly once, at its final spot, for {text:?}"
            );
            assert!(
                !intersects(
                    tip_rect.left,
                    tip_rect.top,
                    tip_rect.right - tip_rect.left,
                    tip_rect.bottom - tip_rect.top,
                    owner_rect
                ),
                "tooltip {tip_rect:?} overlaps owner {owner_rect:?}"
            );
        }
        unsafe { CoUninitialize() };
    }

    #[test]
    fn window_context_shows_and_hides_disk_tooltip() {
        use crate::taskbar_monitor::{Config, DiskMetric, Metrics};
        use crate::win::taskbar_monitor::SharedState;
        use crate::win::taskbar_monitor::test_support::{TestWindows, test_window_ctx};
        use crate::win::taskbar_monitor::visibility::Visibility;
        use std::sync::{Arc, Mutex};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SW_SHOWNOACTIVATE, ShowWindow,
        };
        use windows::core::w;

        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let module = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let owner = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Tooltip owner"),
                WS_POPUP,
                100,
                100,
                320,
                48,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        }
        .expect("owner window");
        let _windows = TestWindows(vec![owner]);
        unsafe {
            let _ = ShowWindow(owner, SW_SHOWNOACTIVATE);
        }

        const GIB: u64 = 1024 * 1024 * 1024;
        let mut ctx = test_window_ctx(owner, false);
        ctx.shared = Arc::new(Mutex::new(SharedState {
            config: Config {
                enabled: true,
                show_disk: true,
                ..Config::default()
            },
            metrics: Metrics {
                disks: vec![DiskMetric {
                    mount: "C:\\".into(),
                    free_bytes: Some(49 * GIB),
                    total_bytes: Some(100 * GIB),
                }],
                ..Metrics::default()
            },
            generation: 0,
        }));
        ctx.state.visibility = Visibility::Shown;
        ctx.show_tooltip();
        assert!(ctx.tooltip_visible());
        let tooltip_hwnd = ctx.tooltip.as_ref().expect("tooltip").hwnd;
        assert!(unsafe { IsWindowVisible(tooltip_hwnd) }.as_bool());
        ctx.hide_tooltip();
        assert!(!unsafe { IsWindowVisible(tooltip_hwnd) }.as_bool());
        drop(ctx);
        unsafe { CoUninitialize() };
    }
}
