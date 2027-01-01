//! CLEARCPU (#22): repaints a window at the start of the next refresh of its monitor.
//!
//! A timer cannot do that. It does not know when a refresh starts, and Windows reports the refresh
//! rate as a whole number: 143 for a display that runs at 143.98 Hz. Frames that follow a timer
//! drift against the refreshes, so that now and then one refresh shows no new frame and another one
//! skips a frame. Anything that moves evenly, such as a scrolling text, visibly stutters.

use core::{
    ptr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use std::{
    sync::{Arc, mpsc},
    time::Instant,
};

use egui::mutex::Mutex;
use windows_sys::{
    Wdk::Graphics::Direct3D::{
        D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMHDC, D3DKMT_WAITFORVERTICALBLANKEVENT,
        D3DKMTCloseAdapter, D3DKMTOpenAdapterFromHdc, D3DKMTWaitForVerticalBlankEvent,
    },
    Win32::{
        Foundation::HWND,
        Graphics::Gdi::{
            CreateDCW, DeleteDC, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST,
            MONITORINFOEXW, MonitorFromWindow, RDW_INTERNALPAINT, RedrawWindow,
        },
    },
};
use winit::{
    raw_window_handle::{HasWindowHandle as _, RawWindowHandle},
    window::Window,
};

/// Repaints one window at the start of a refresh, whenever it is asked to.
///
/// A thread waits for the refresh. It only runs while a repaint is wanted. Unlike a wake-up of the
/// event loop, it also works while Windows runs its own message loop, because the user moves or
/// resizes the window or has its system menu open.
#[derive(Default)]
pub struct DisplayClock {
    requests: Option<mpsc::Sender<Request>>,
    shared: Arc<Shared>,
    last_id: u64,
}

#[derive(Default)]
struct Shared {
    /// The [`Request::id`] of the wanted repaint, or [`NONE`].
    wanted: AtomicU64,

    /// When the refresh started that a repaint was wanted for.
    tick: Mutex<Option<Instant>>,
}

const NONE: u64 = 0;

struct Request {
    id: u64,
    window: WindowRef,

    /// About the time between two refreshes.
    interval: Duration,
}

/// A window that another thread asks to repaint.
#[derive(Clone, Copy)]
struct WindowRef(HWND);

// SAFETY: a window handle is only a number. The functions that `WindowRef` is passed to work on
// every thread, and fail harmlessly when the window is gone.
#[expect(unsafe_code)]
unsafe impl Send for WindowRef {}

impl DisplayClock {
    /// Repaints the window at the start of the next refresh, unless [`Self::cancel`] comes first.
    ///
    /// Returns `false` if that is not possible.
    pub fn request_repaint(&mut self, window: &Window, interval: Duration) -> bool {
        if self.shared.wanted.load(Ordering::Acquire) != NONE {
            return true; // already on its way
        }
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return false;
        };
        if self.requests.is_none() {
            self.requests = start_thread(&self.shared);
        }
        let Some(requests) = &self.requests else {
            return false;
        };
        self.last_id += 1;
        self.shared.wanted.store(self.last_id, Ordering::Release);
        let sent = requests.send(Request {
            id: self.last_id,
            window: WindowRef(handle.hwnd.get() as HWND),
            interval,
        });
        if sent.is_err() {
            self.shared.wanted.store(NONE, Ordering::Release);
            self.requests = None;
        }
        sent.is_ok()
    }

    /// Call this when a frame starts: the wanted repaint is this one.
    ///
    /// Returns the start of the refresh if that is why the frame was painted.
    pub fn cancel(&self) -> Option<Instant> {
        self.shared.wanted.store(NONE, Ordering::Release);
        self.shared.tick.lock().take()
    }
}

impl Drop for DisplayClock {
    fn drop(&mut self) {
        // The thread ends on its own once `requests` is gone.
        self.cancel();
    }
}

fn start_thread(shared: &Arc<Shared>) -> Option<mpsc::Sender<Request>> {
    let (sender, receiver) = mpsc::channel::<Request>();
    let shared = Arc::clone(shared);
    let thread = std::thread::Builder::new()
        .name("display clock".to_owned())
        .spawn(move || {
            let mut display = Display::default();
            while let Ok(mut request) = receiver.recv() {
                while let Ok(newer) = receiver.try_recv() {
                    request = newer;
                }
                if shared.wanted.load(Ordering::Acquire) != request.id {
                    continue;
                }
                let tick = display.wait_for_refresh(request.window, request.interval);
                let mut last_tick = shared.tick.lock();
                if shared
                    .wanted
                    .compare_exchange(request.id, NONE, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    *last_tick = Some(tick);
                    drop(last_tick);
                    repaint(request.window);
                }
            }
        });
    if let Err(err) = &thread {
        log::warn!("No thread to follow the display refresh: {err}");
    }
    thread.is_ok().then_some(sender)
}

/// Like `Window::request_redraw`.
fn repaint(window: WindowRef) {
    // SAFETY: works from any thread and fails harmlessly if the window is gone. The null pointers
    // stand for the whole window. It only posts a `WM_PAINT`.
    #[expect(unsafe_code)]
    unsafe {
        RedrawWindow(window.0, ptr::null(), ptr::null_mut(), RDW_INTERNALPAINT);
    }
}

/// The monitor that the window is on.
#[derive(Default)]
struct Display {
    output: Option<Output>,
    last_refresh: Option<Instant>,
}

impl Display {
    /// Returns when the refresh started.
    fn wait_for_refresh(&mut self, window: WindowRef, interval: Duration) -> Instant {
        // SAFETY: works from any thread. Without the window, it returns the primary monitor.
        #[expect(unsafe_code)]
        let monitor = unsafe { MonitorFromWindow(window.0, MONITOR_DEFAULTTONEAREST) };
        if self
            .output
            .as_ref()
            .is_none_or(|output| output.monitor != monitor)
        {
            self.output = Output::open(monitor);
            self.last_refresh = None;
        }

        let has_waited = self.output.as_ref().is_some_and(Output::wait_for_refresh);
        if !has_waited {
            self.output = None; // The displays may have changed. Look again next time.
        }
        // A display that is asleep has no refreshes to wait for, and neither has a remote session.
        let is_too_early = self
            .last_refresh
            .is_some_and(|last| last.elapsed() < interval / 4);
        if !has_waited || is_too_early {
            std::thread::sleep(interval);
        }
        let now = Instant::now();
        self.last_refresh = Some(now);
        now
    }
}

/// A display output of a graphics adapter.
struct Output {
    monitor: HMONITOR,
    adapter: u32,
    source: u32,
}

impl Output {
    fn open(monitor: HMONITOR) -> Option<Self> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is a `MONITORINFOEXW` and says so in `cbSize`.
        #[expect(unsafe_code)]
        let found = unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) };
        if found == 0 {
            return None;
        }
        // SAFETY: `szDevice` is a string that ends with a zero, and the other parameters are
        // optional.
        #[expect(unsafe_code)]
        let dc = unsafe {
            CreateDCW(
                ptr::null(),
                info.szDevice.as_ptr(),
                ptr::null(),
                ptr::null(),
            )
        };
        if dc.is_null() {
            return None;
        }
        let mut open = D3DKMT_OPENADAPTERFROMHDC {
            hDc: dc,
            ..Default::default()
        };
        // SAFETY: `dc` is the live device context from above, and nothing uses it afterwards.
        #[expect(unsafe_code)]
        let status = unsafe {
            let status = D3DKMTOpenAdapterFromHdc(&raw mut open);
            DeleteDC(dc);
            status
        };
        (0 <= status).then_some(Self {
            monitor,
            adapter: open.hAdapter,
            source: open.VidPnSourceId,
        })
    }

    /// Returns `false` if there is nothing to wait for.
    fn wait_for_refresh(&self) -> bool {
        let wait = D3DKMT_WAITFORVERTICALBLANKEVENT {
            hAdapter: self.adapter,
            hDevice: 0, // optional
            VidPnSourceId: self.source,
        };
        // SAFETY: the adapter stays open as long as `self`.
        #[expect(unsafe_code)]
        let status = unsafe { D3DKMTWaitForVerticalBlankEvent(&raw const wait) };
        0 <= status
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let close = D3DKMT_CLOSEADAPTER {
            hAdapter: self.adapter,
        };
        // SAFETY: the adapter was opened by `Self::open` and is not used any more.
        #[expect(unsafe_code)]
        unsafe {
            D3DKMTCloseAdapter(&raw const close);
        }
    }
}
