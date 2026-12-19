//! Owned tracking tooltip for the taskbar monitor.
//!
//! The tooltip is shown manually so its lifetime follows the monitor's hover
//! and visibility state. Its UTF-16 buffer stays owned by `Tooltip` until the
//! next update or destruction, and its position is kept outside the owner's
//! rectangle so the monitor's occlusion policy does not hide the owner.

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TOOLTIPS_CLASSW, TTF_ABSOLUTE,
    TTF_IDISHWND, TTF_TRACK, TTM_ADDTOOLW, TTM_GETTOOLCOUNT, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetClientRect, GetCursorPos, GetWindowRect, IsWindow,
    SendMessageW, WINDOW_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Error, PWSTR};

const MAX_TIP_WIDTH: i32 = 480;
/// `TTTOOLINFOW_V2_SIZE` from CommCtrl.h. The app has no comctl32 v6
/// manifest, and controls loaded without it can reject the newer 72-byte V3
/// structure during `TTM_ADDTOOLW` registration.
const TOOL_INFO_CB_SIZE: u32 = 64;

pub(super) struct Tooltip {
    hwnd: HWND,
    owner: HWND,
    instance: HINSTANCE,
    text: Vec<u16>,
    visible: bool,
}

impl Tooltip {
    pub(super) fn new(owner: HWND) -> Result<Self, String> {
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
            let _ = SendMessageW(
                hwnd,
                TTM_SETMAXTIPWIDTH,
                Some(WPARAM(0)),
                Some(LPARAM(MAX_TIP_WIDTH as isize)),
            );
            let mut tooltip = Self {
                hwnd,
                owner,
                instance: HINSTANCE(module.0),
                text: " ".encode_utf16().chain(std::iter::once(0)).collect(),
                visible: false,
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
            Ok(tooltip)
        }
    }

    pub(super) fn is_visible(&self) -> bool {
        self.visible
    }

    pub(super) fn show(&mut self, text: &str) {
        self.text = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut info = self.tool_info();
            let _ = SendMessageW(
                self.hwnd,
                TTM_UPDATETIPTEXTW,
                None,
                Some(LPARAM(&mut info as *mut TTTOOLINFOW as isize)),
            );
            let mut cursor = POINT::default();
            if GetCursorPos(&mut cursor).is_err() {
                let mut owner_rect = RECT::default();
                if GetWindowRect(self.owner, &mut owner_rect).is_ok() {
                    cursor = POINT {
                        x: (owner_rect.left + owner_rect.right) / 2,
                        y: (owner_rect.top + owner_rect.bottom) / 2,
                    };
                }
            }
            self.track(cursor.x, cursor.y);
            let mut info = self.tool_info();
            // SAFETY: `info` and the text buffer remain alive for this
            // synchronous message; the buffer is owned by `self` afterwards.
            let _ = SendMessageW(
                self.hwnd,
                TTM_TRACKACTIVATE,
                Some(WPARAM(1)),
                Some(LPARAM(&mut info as *mut TTTOOLINFOW as isize)),
            );
            self.visible = true;
            self.position(cursor);
        }
    }

    pub(super) fn hide(&mut self) {
        if !self.visible {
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

    fn track(&self, x: i32, y: i32) {
        let packed = (x as u32 & 0xffff) | ((y as u32 & 0xffff) << 16);
        unsafe {
            let _ = SendMessageW(
                self.hwnd,
                TTM_TRACKPOSITION,
                None,
                Some(LPARAM(packed as isize)),
            );
        }
    }

    fn position(&self, cursor: POINT) {
        unsafe {
            let mut owner_rect = RECT::default();
            let mut tip_rect = RECT::default();
            if GetWindowRect(self.owner, &mut owner_rect).is_err()
                || GetWindowRect(self.hwnd, &mut tip_rect).is_err()
            {
                return;
            }
            let monitor = MonitorFromWindow(self.owner, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !windows::Win32::Graphics::Gdi::GetMonitorInfoW(monitor, &mut info).as_bool() {
                return;
            }
            let work = info.rcWork;
            let width = (tip_rect.right - tip_rect.left).max(1);
            let height = (tip_rect.bottom - tip_rect.top).max(1);
            let max_x = (work.right - width).max(work.left);
            let x = (cursor.x + 12).clamp(work.left, max_x);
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
    fn tracking_tooltip_shows_and_hides_a_native_window() {
        use crate::win::taskbar_monitor::test_support::TestWindows;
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

        let mut tooltip = Tooltip::new(owner).expect("tracking tooltip creation");
        tooltip.show("C: 49 GB free of 100 GB");
        assert!(tooltip.is_visible());
        assert!(
            unsafe { IsWindowVisible(tooltip.hwnd) }.as_bool(),
            "the native tooltip window must be visible after show"
        );
        tooltip.hide();
        assert!(!unsafe { IsWindowVisible(tooltip.hwnd) }.as_bool());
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
