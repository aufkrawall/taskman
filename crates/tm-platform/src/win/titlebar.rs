//! Native Windows 11 integrated title bar (`WM_NCCALCSIZE` + `WM_NCHITTEST` +
//! `DwmExtendFrameIntoClientArea`).
//!
//! Keeps native rounded corners, drop shadow, resize borders, Aero Snap, and
//! Windows 11 Snap Layouts (via `HTMAXBUTTON`), while extending the client
//! area to the very top edge so the app icon, title, search box, and caption
//! buttons all share a single seamless row.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTCLOSE, HTLEFT,
    HTMAXBUTTON, HTMINBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed, NCCALCSIZE_PARAMS,
    PostMessageW, SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    ShowWindow, WM_CLOSE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN,
    WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE,
};
use windows::core::{s, w};

const SUBCLASS_ID: usize = 0x544D_5442; // "TMTB"

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionButton {
    Minimize = 1,
    Maximize = 2,
    Close = 3,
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

static INSTALLED: AtomicBool = AtomicBool::new(false);
static HOVERED_BTN: AtomicU8 = AtomicU8::new(0);
static PRESSED_BTN: AtomicU8 = AtomicU8::new(0);
static LAYOUT: Mutex<TitlebarLayout> = Mutex::new(TitlebarLayout {
    bar_height: 40.0,
    ppp: 0.0,
    search_rect: None,
    min_btn: None,
    max_btn: None,
    close_btn: None,
});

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

pub fn update_layout(layout: TitlebarLayout) {
    *tm_core::sync::lock(&LAYOUT) = layout;
}

pub fn hovered_button() -> Option<CaptionButton> {
    match HOVERED_BTN.load(Ordering::Relaxed) {
        1 => Some(CaptionButton::Minimize),
        2 => Some(CaptionButton::Maximize),
        3 => Some(CaptionButton::Close),
        _ => None,
    }
}

pub fn install(hwnd_raw: isize) {
    if hwnd_raw == 0 || INSTALLED.load(Ordering::Relaxed) {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    let ok = unsafe { SetWindowSubclass(hwnd, Some(titlebar_subclass_proc), SUBCLASS_ID, 0) };
    if !ok.as_bool() {
        return;
    }
    INSTALLED.store(true, Ordering::Relaxed);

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

fn hit_rect(rect: Option<[f32; 4]>, x: f32, y: f32) -> bool {
    rect.is_some_and(|[l, t, r, b]| x >= l && x <= r && y >= t && y <= b)
}

fn btn_from_hit(hit: isize) -> u8 {
    match hit as u32 {
        HTMINBUTTON => CaptionButton::Minimize as u8,
        HTMAXBUTTON => CaptionButton::Maximize as u8,
        HTCLOSE => CaptionButton::Close as u8,
        _ => 0,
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
                r.left += frame_x;
                r.right -= frame_x;
                r.top += frame_y;
                r.bottom -= frame_y;
            } else {
                // Keep native left/right/bottom resize borders, drop the top caption.
                r.left += frame_x;
                r.right -= frame_x;
                r.bottom -= frame_y;
            }
            return LRESULT(0);
        }
        WM_NCHITTEST => {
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
            let layout = *tm_core::sync::lock(&LAYOUT);
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            let scale = if layout.ppp.is_finite() && layout.ppp > 0.0 {
                layout.ppp
            } else {
                dpi as f32 / 96.0
            };
            let lx = pt.x as f32 / scale;
            let ly = pt.y as f32 / scale;

            let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
            let resize_px = if zoomed {
                0
            } else {
                unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) }.max(4)
            };
            if !zoomed && pt.y >= 0 && pt.y < resize_px {
                if pt.x < resize_px * 2 {
                    return LRESULT(HTTOPLEFT as isize);
                }
                if pt.x >= client.right - resize_px * 2 {
                    return LRESULT(HTTOPRIGHT as isize);
                }
                return LRESULT(HTTOP as isize);
            }

            if hit_rect(layout.close_btn, lx, ly) {
                return LRESULT(HTCLOSE as isize);
            }
            if hit_rect(layout.max_btn, lx, ly) {
                return LRESULT(HTMAXBUTTON as isize);
            }
            if hit_rect(layout.min_btn, lx, ly) {
                return LRESULT(HTMINBUTTON as isize);
            }
            if ly >= 0.0 && ly < layout.bar_height {
                if hit_rect(layout.search_rect, lx, ly) {
                    return LRESULT(HTCLIENT as isize);
                }
                return LRESULT(HTCAPTION as isize);
            }
            return LRESULT(HTCLIENT as isize);
        }
        WM_NCMOUSEMOVE => {
            let btn = btn_from_hit(wparam.0 as isize);
            let prev = HOVERED_BTN.swap(btn, Ordering::Relaxed);
            if btn != prev {
                // Keep Win32 from painting legacy button glyphs on top.
                return LRESULT(0);
            }
            return LRESULT(0);
        }
        WM_NCMOUSELEAVE => {
            HOVERED_BTN.store(0, Ordering::Relaxed);
            PRESSED_BTN.store(0, Ordering::Relaxed);
            return LRESULT(0);
        }
        WM_NCLBUTTONDOWN => {
            let btn = btn_from_hit(wparam.0 as isize);
            if btn != 0 {
                PRESSED_BTN.store(btn, Ordering::Relaxed);
                return LRESULT(0);
            }
        }
        WM_NCLBUTTONUP => {
            let btn = btn_from_hit(wparam.0 as isize);
            let pressed = PRESSED_BTN.swap(0, Ordering::Relaxed);
            if btn != 0 && btn == pressed {
                execute_caption_button(hwnd, btn);
                return LRESULT(0);
            }
        }
        WM_NCDESTROY => {
            let _ =
                unsafe { RemoveWindowSubclass(hwnd, Some(titlebar_subclass_proc), SUBCLASS_ID) };
            INSTALLED.store(false, Ordering::Relaxed);
        }
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
