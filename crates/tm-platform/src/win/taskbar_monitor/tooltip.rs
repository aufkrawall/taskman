//! Owned tracking tooltip for the taskbar monitor.
//!
//! The tooltip is shown manually so its lifetime follows the monitor's hover
//! and visibility state. Its UTF-16 buffer stays owned by `Tooltip` until the
//! next update or destruction, and its position is kept outside the owner's
//! rectangle so the monitor's occlusion policy does not hide the owner.

use crate::win::win32::api::{
    GetClientRect, GetDpiForWindow, GetWindowRect, InvalidateRect, MonitorFromWindow,
};
use crate::win::win32::info::set_window_attribute;
use crate::win::win32::module::own_instance;
use crate::win::win32::window::{OwnedWindow, WindowSpec, send};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL};
use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST;
use windows::Win32::UI::Controls::{
    ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, SetWindowTheme, TTF_ABSOLUTE,
    TTF_IDISHWND, TTF_TRACK, TTM_ADDTOOLW, TTM_GETTOOLCOUNT, TTM_SETMARGIN, TTM_SETMAXTIPWIDTH,
    TTM_SETTIPBKCOLOR, TTM_SETTIPTEXTCOLOR, TTM_TRACKACTIVATE, TTM_TRACKPOSITION,
    TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WINDOW_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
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
    let mut margin = margin_for_dpi(GetDpiForWindow(owner));
    // SAFETY: the control reads the rectangle, which outlives the message.
    unsafe {
        SendMessageW(
            tooltip,
            TTM_SETMARGIN,
            None,
            Some(LPARAM(&raw mut margin as isize)),
        );
    }
}

/// Send the tooltip control a message whose parameters are plain numbers.
fn set_number(tooltip: HWND, message: NumberMessage, wparam: usize, lparam: isize) {
    // SAFETY: the messages in `NumberMessage` take no pointer.
    unsafe {
        SendMessageW(
            tooltip,
            message as u32,
            Some(WPARAM(wparam)),
            Some(LPARAM(lparam)),
        );
    }
}

/// The messages that [`set_number`] may send.
#[repr(u32)]
enum NumberMessage {
    Background = TTM_SETTIPBKCOLOR,
    TextColor = TTM_SETTIPTEXTCOLOR,
    MaxWidth = TTM_SETMAXTIPWIDTH,
    Position = TTM_TRACKPOSITION,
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
        let color = |rgb| colorref(rgb).0 as usize;
        set_number(hwnd, NumberMessage::Background, color(self.background), 0);
        set_number(hwnd, NumberMessage::TextColor, color(self.text), 0);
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
    window: OwnedWindow,
    owner: HWND,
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
        let controls = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES,
        };
        // SAFETY: `controls` is initialized and carries its size.
        if !unsafe { InitCommonControlsEx(&controls) }.as_bool() {
            return Err(format!(
                "InitCommonControlsEx failed: {}",
                Error::from_thread()
            ));
        }
        let window = OwnedWindow::create(&WindowSpec {
            class: "tooltips_class32",
            ex_style: WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            style: WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
            place: [0, 0, 1, 1],
            owner: Some(owner),
            ..Default::default()
        })
        .map_err(|error| format!("CreateWindowExW for taskbar tooltip failed: {error}"))?;
        let hwnd = window.hwnd();
        // Visual styles override the tooltip color messages. Disable them
        // for this control so the explicit Windows light/dark palette is
        // what actually reaches the screen instead of the default yellow.
        // SAFETY: both strings are static.
        let _ = unsafe { SetWindowTheme(hwnd, windows::core::w!(""), windows::core::w!("")) };
        // Match the small-radius (4 px) corners of Windows 11 tooltips. Best effort: builds that
        // predate the attribute reject it and keep square corners.
        let _ = set_window_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUNDSMALL.0);
        set_number(hwnd, NumberMessage::MaxWidth, 0, MAX_TIP_WIDTH as isize);
        let colors = TooltipColors::for_theme(dark);
        apply_margin(hwnd, owner);
        let mut tooltip = Self {
            window,
            owner,
            text: " ".encode_utf16().chain(std::iter::once(0)).collect(),
            colors,
            visible: false,
            last_position: None,
            #[cfg(test)]
            tracked: Vec::new(),
        };
        let added = tooltip.send_tool(TTM_ADDTOOLW, 0);
        let count = send(hwnd, TTM_GETTOOLCOUNT);
        if added == 0 && count == 0 {
            return Err(format!(
                "TTM_ADDTOOLW failed (added={added}, count={count}, \
                 cbSize={TOOL_INFO_CB_SIZE}): {}",
                Error::from_thread()
            ));
        }
        colors.apply(hwnd);
        Ok(tooltip)
    }

    fn hwnd(&self) -> HWND {
        self.window.hwnd()
    }

    /// Send one of the messages that describe the tool of this tooltip.
    fn send_tool(&mut self, message: u32, wparam: usize) -> isize {
        debug_assert!(matches!(
            message,
            TTM_ADDTOOLW | TTM_UPDATETIPTEXTW | TTM_TRACKACTIVATE
        ));
        let mut info = self.tool_info();
        // SAFETY: these messages take a `TTTOOLINFOW` of the size it carries.
        // The control uses it only during the message, and keeps its own copy
        // of the text.
        unsafe {
            SendMessageW(
                self.hwnd(),
                message,
                Some(WPARAM(wparam)),
                Some(LPARAM(&raw mut info as isize)),
            )
        }
        .0
    }

    pub(super) fn is_visible(&self) -> bool {
        self.visible
    }

    pub(super) fn show(&mut self, text: &str, dark: bool) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        if !self.visible {
            apply_margin(self.hwnd(), self.owner);
        }
        let text_changed = self.text != wide;
        self.set_theme(dark);
        if text_changed {
            self.text = wide;
            self.send_tool(TTM_UPDATETIPTEXTW, 0);
        }

        if !self.visible {
            // The window is 1x1 when created and keeps the size of its last
            // text while hidden, so it cannot be placed correctly before it
            // has been sized for the current text. Activating it where it is
            // placed from that stale size flashed it over the widget before
            // the pass below moved it. Activate it parked off-screen instead,
            // then place it from its real size.
            self.track(PARKED_POSITION.0, PARKED_POSITION.1);
            self.send_tool(TTM_TRACKACTIVATE, 1);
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
        self.send_tool(TTM_TRACKACTIVATE, 0);
        self.visible = false;
        self.last_position = None;
    }

    fn set_theme(&mut self, dark: bool) {
        let colors = TooltipColors::for_theme(dark);
        if self.colors == colors {
            return;
        }
        self.colors = colors;
        colors.apply(self.hwnd());
        if self.visible {
            let _ = InvalidateRect(Some(self.hwnd()), None, true);
        }
    }

    fn tool_info(&mut self) -> TTTOOLINFOW {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: 1,
        };
        let _ = GetClientRect(self.owner, &mut rect);
        TTTOOLINFOW {
            cbSize: TOOL_INFO_CB_SIZE,
            uFlags: TTF_IDISHWND | TTF_TRACK | TTF_ABSOLUTE,
            hwnd: self.owner,
            uId: self.owner.0 as usize,
            rect,
            hinst: own_instance(),
            lpszText: PWSTR(self.text.as_mut_ptr()),
            ..Default::default()
        }
    }

    fn track(&mut self, x: i32, y: i32) {
        if self.last_position == Some((x, y)) {
            return;
        }
        let packed = (x as u32 & 0xffff) | ((y as u32 & 0xffff) << 16);
        set_number(self.hwnd(), NumberMessage::Position, 0, packed as isize);
        self.last_position = Some((x, y));
        #[cfg(test)]
        self.tracked.push((x, y));
    }

    /// Place the tooltip from its current window size, so it must already be
    /// sized for the current text (see `show`).
    fn position(&mut self) {
        let mut owner_rect = RECT::default();
        let mut tip_rect = RECT::default();
        if GetWindowRect(self.owner, &mut owner_rect).is_err()
            || GetWindowRect(self.hwnd(), &mut tip_rect).is_err()
        {
            return;
        }
        let width = (tip_rect.right - tip_rect.left).max(1);
        let height = (tip_rect.bottom - tip_rect.top).max(1);
        let monitor = MonitorFromWindow(self.owner, MONITOR_DEFAULTTONEAREST);
        let Some(info) = crate::win::win32::api::GetMonitorInfoW(monitor) else {
            return;
        };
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

impl Drop for Tooltip {
    fn drop(&mut self) {
        self.hide();
    }
}

fn intersects(x: i32, y: i32, width: i32, height: i32, other: RECT) -> bool {
    x < other.right && x + width > other.left && y < other.bottom && y + height > other.top
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::win32::com;
    use crate::win::win32::info::window_attribute;
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;

    /// A window in the place of the widget; the test destroys it.
    fn owner_window() -> HWND {
        OwnedWindow::create(&WindowSpec {
            class: "STATIC",
            title: "Tooltip owner",
            ex_style: WS_EX_TOOLWINDOW,
            style: WS_POPUP,
            place: [100, 100, 320, 48],
            owner: None,
        })
        .expect("owner window")
        .into_raw()
    }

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
        use crate::win::win32::api::{IsWindowVisible, ShowWindow};
        use windows::Win32::UI::Controls::{TTM_GETMARGIN, TTM_GETTIPBKCOLOR, TTM_GETTIPTEXTCOLOR};
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;

        com::ensure(COINIT_APARTMENTTHREADED);
        let owner = owner_window();
        let _windows = TestWindows(vec![owner]);
        let _ = ShowWindow(owner, SW_SHOWNOACTIVATE);

        let mut tooltip = Tooltip::new(owner, true).expect("tracking tooltip creation");
        // Windows 11 accepts the corner preference; older builds reject it, in
        // which case the readback itself fails and there is nothing to check.
        if let Ok(corner) = window_attribute::<i32>(tooltip.hwnd(), DWMWA_WINDOW_CORNER_PREFERENCE)
        {
            assert_eq!(
                corner, DWMWCP_ROUNDSMALL.0,
                "tooltip must request small rounded corners"
            );
        }
        tooltip.show("C: 49 GB free of 100 GB", true);
        let mut margin = RECT::default();
        // SAFETY: the control writes one rectangle.
        unsafe {
            SendMessageW(
                tooltip.hwnd(),
                TTM_GETMARGIN,
                None,
                Some(LPARAM(&mut margin as *mut RECT as isize)),
            );
        }
        let expected = margin_for_dpi(GetDpiForWindow(owner));
        assert_eq!(
            (margin.left, margin.top, margin.right, margin.bottom),
            (expected.left, expected.top, expected.right, expected.bottom),
            "text must keep its padding inside the bubble"
        );
        assert!(tooltip.is_visible());
        assert!(
            IsWindowVisible(tooltip.hwnd()).as_bool(),
            "the native tooltip window must be visible after show"
        );
        assert_eq!(
            send(tooltip.hwnd(), TTM_GETTIPBKCOLOR) as u32,
            colorref([0x2b, 0x2b, 0x2b]).0
        );
        assert_eq!(
            send(tooltip.hwnd(), TTM_GETTIPTEXTCOLOR) as u32,
            colorref([0xff, 0xff, 0xff]).0
        );
        tooltip.show("C: 49 GB free of 100 GB", false);
        assert_eq!(
            send(tooltip.hwnd(), TTM_GETTIPBKCOLOR) as u32,
            colorref([0xff, 0xff, 0xff]).0
        );
        assert_eq!(
            send(tooltip.hwnd(), TTM_GETTIPTEXTCOLOR) as u32,
            colorref([0x1a, 0x1a, 0x1a]).0
        );
        tooltip.hide();
        assert!(!IsWindowVisible(tooltip.hwnd()).as_bool());
    }

    /// Regression: a freshly created tooltip window is 1x1, and a later show
    /// can find it sized for older text. Placing it from that stale size put
    /// it over the owner (the widget) for a moment before the post-activation
    /// pass moved it above the taskbar. The first position sent to the control
    /// must already be the one the tooltip ends up at.
    #[test]
    fn first_show_places_tooltip_once_outside_owner() {
        use crate::win::taskbar_monitor::test_support::TestWindows;
        use crate::win::win32::api::ShowWindow;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;

        com::ensure(COINIT_APARTMENTTHREADED);
        let owner = owner_window();
        let _windows = TestWindows(vec![owner]);
        let _ = ShowWindow(owner, SW_SHOWNOACTIVATE);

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
            GetWindowRect(owner, &mut owner_rect).expect("owner rect");
            GetWindowRect(tooltip.hwnd(), &mut tip_rect).expect("tooltip rect");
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
    }

    #[test]
    fn window_context_shows_and_hides_disk_tooltip() {
        use crate::taskbar_monitor::{Config, DiskMetric, Metrics};
        use crate::win::taskbar_monitor::SharedState;
        use crate::win::taskbar_monitor::test_support::{TestWindows, test_window_ctx};
        use crate::win::taskbar_monitor::visibility::Visibility;
        use crate::win::win32::api::{IsWindowVisible, ShowWindow};
        use std::sync::{Arc, Mutex};
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;

        com::ensure(COINIT_APARTMENTTHREADED);
        let owner = owner_window();
        let _windows = TestWindows(vec![owner]);
        let _ = ShowWindow(owner, SW_SHOWNOACTIVATE);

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
        let tooltip_hwnd = ctx.tooltip.as_ref().expect("tooltip").hwnd();
        assert!(IsWindowVisible(tooltip_hwnd).as_bool());
        ctx.hide_tooltip();
        assert!(!IsWindowVisible(tooltip_hwnd).as_bool());
        drop(ctx);
    }
}
