use core::time::Duration;
use std::time::Instant;

use winit::{
    application::ApplicationHandler,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::WindowId,
};

use ahash::{HashMap, HashSet};

use super::winit_integration::{UserEvent, WinitApp};
use crate::{
    Result, epi,
    native::{
        event_loop_context,
        winit_integration::{EventResult, PassMode, is_invisible_or_minimized},
    },
};

/// Minimum interval between repaints for invisible windows.
///
/// On Windows, invisible windows don't receive `RedrawRequested` events,
/// so we throttle their repaints to avoid busy-looping while still
/// processing viewport commands like `Visible(true)`.
/// See <https://github.com/emilk/egui/issues/7776>.
const INVISIBLE_WINDOW_REPAINT_INTERVAL: Duration = Duration::from_millis(100);

/// How long to wait for a requested `RedrawRequested` before running the app logic anyway.
///
/// On Wayland, `RedrawRequested` waits for the compositor's frame callback, and compositors
/// may withhold those from a window that isn't shown (e.g. one covered by a fullscreen window),
/// without telling us that it is occluded. Nothing we paint would be shown, and presenting could
/// block, so until the compositor asks for a frame again we only run [`crate::App::logic`].
/// See <https://github.com/emilk/egui/issues/5136>.
const MISSED_REDRAW_TIMEOUT: Duration = Duration::from_millis(250);

fn throttle_invisible_repaint(
    requested: Instant,
    last_invisible_repaint: Option<Instant>,
) -> Instant {
    if let Some(last) = last_invisible_repaint {
        requested.max(last + INVISIBLE_WINDOW_REPAINT_INTERVAL)
    } else {
        requested
    }
}

// ----------------------------------------------------------------------------
fn create_event_loop(native_options: &mut epi::NativeOptions) -> Result<EventLoop<UserEvent>> {
    #[cfg(target_os = "android")]
    use winit::platform::android::EventLoopBuilderExtAndroid as _;

    profiling::function_scope!();
    let mut builder = winit::event_loop::EventLoop::with_user_event();

    #[cfg(target_os = "android")]
    let mut builder =
        builder.with_android_app(native_options.android_app.take().ok_or_else(|| {
            crate::Error::AppCreation(Box::from(
                "`NativeOptions` is missing required `android_app`",
            ))
        })?);

    if let Some(hook) = core::mem::take(&mut native_options.event_loop_builder) {
        hook(&mut builder);
    }

    profiling::scope!("EventLoopBuilder::build");
    let event_loop = builder.build()?;
    // CLEARCPU: winit registers all mice/keyboards for raw input with its
    // default `DeviceEvents::WhenFocused`. On Windows that delivers a WM_INPUT
    // per mouse packet system-wide while any of our windows is in the
    // foreground, and each packet is dispatched as up to three DeviceEvents.
    // egui does not need device events for pointer positions (egui-winit takes
    // those from window CursorMoved events); the raw MouseMotion deltas only add
    // Event::MouseMoved for `pointer.motion()`. This fork gives that up and
    // unregisters them. Without this, mouse movement outside a focused window
    // burns CPU in the UI thread. Pinned by the Windows test at the bottom of
    // this file; FORK.md #9 has the behaviour change.
    event_loop.listen_device_events(winit::event_loop::DeviceEvents::Never);
    Ok(event_loop)
}

/// Access a thread-local event loop.
///
/// We reuse the event-loop so we can support closing and opening an eframe window
/// multiple times. This is just a limitation of winit.
#[cfg(not(target_os = "ios"))]
fn with_event_loop<R>(
    mut native_options: epi::NativeOptions,
    f: impl FnOnce(&mut EventLoop<UserEvent>, epi::NativeOptions) -> R,
) -> Result<R> {
    thread_local!(static EVENT_LOOP: core::cell::RefCell<Option<EventLoop<UserEvent>>> = const { core::cell::RefCell::new(None) });

    EVENT_LOOP.with(|event_loop| {
        // Since we want to reference NativeOptions when creating the EventLoop we can't
        // do that as part of the lazy thread local storage initialization and so we instead
        // create the event loop lazily here
        let mut event_loop_lock = event_loop.borrow_mut();
        let event_loop = if let Some(event_loop) = &mut *event_loop_lock {
            event_loop
        } else {
            event_loop_lock.insert(create_event_loop(&mut native_options)?)
        };
        Ok(f(event_loop, native_options))
    })
}

/// Wraps a [`WinitApp`] to implement [`ApplicationHandler`]. This handles redrawing, exit states, and
/// some events, but otherwise forwards events to the [`WinitApp`].
struct WinitAppWrapper<T: WinitApp> {
    windows_next_repaint_times: HashMap<WindowId, Instant>,

    /// CLEARCPU (#22): windows whose repaint waits for [`WinitApp::postpone_frame`].
    postponed_windows: HashSet<WindowId>,

    /// Windows we asked to redraw, and when to give up waiting for their `RedrawRequested`.
    windows_redraw_deadlines: HashMap<WindowId, Instant>,

    /// When each invisible window was last painted, to throttle bursts of repaints.
    last_invisible_repaint: HashMap<WindowId, Instant>,

    /// Guards against [`Self::check_redraw_requests`] re-entering itself.
    in_check_redraw: bool,

    winit_app: T,
    return_result: Result<(), crate::Error>,
    run_and_return: bool,

    /// See [`epi::NativeOptions::dispatch_timers_before_paint`].
    #[cfg_attr(not(target_os = "windows"), expect(dead_code))]
    dispatch_timers_before_paint: bool,
}

impl<T: WinitApp> WinitAppWrapper<T> {
    fn new(winit_app: T, run_and_return: bool, dispatch_timers_before_paint: bool) -> Self {
        Self {
            windows_next_repaint_times: HashMap::default(),
            postponed_windows: HashSet::default(),
            windows_redraw_deadlines: HashMap::default(),
            last_invisible_repaint: HashMap::default(),
            in_check_redraw: false,
            winit_app,
            return_result: Ok(()),
            run_and_return,
            dispatch_timers_before_paint,
        }
    }

    fn handle_event_result(
        &mut self,
        event_loop: &ActiveEventLoop,
        event_result: Result<EventResult>,
    ) {
        let mut exit = false;
        let mut save = false;

        log::trace!("event_result: {event_result:?}");

        let mut event_result = event_result;

        if cfg!(target_os = "windows")
            && let Ok(EventResult::RepaintNow(window_id)) = event_result
        {
            log::trace!("RepaintNow of {window_id:?}");
            self.windows_next_repaint_times.remove(&window_id);

            // Fix flickering on Windows, see https://github.com/emilk/egui/pull/2280
            event_result = self
                .winit_app
                .run_ui_and_paint(event_loop, window_id, PassMode::Full);
        }

        let combined_result = event_result.map(|event_result| match event_result {
            EventResult::Wait => {
                event_loop.set_control_flow(ControlFlow::Wait);
                event_result
            }
            EventResult::RepaintNow(window_id) => {
                log::trace!("RepaintNow of {window_id:?}");
                self.windows_next_repaint_times
                    .insert(window_id, Instant::now());
                event_result
            }
            EventResult::RepaintNext(window_id) => {
                log::trace!("RepaintNext of {window_id:?}");
                self.windows_next_repaint_times
                    .insert(window_id, Instant::now());
                event_result
            }
            EventResult::RepaintAt(window_id, repaint_time) => {
                self.windows_next_repaint_times.insert(
                    window_id,
                    self.windows_next_repaint_times
                        .get(&window_id)
                        .map_or(repaint_time, |last| (*last).min(repaint_time)),
                );
                event_result
            }
            EventResult::Save => {
                save = true;
                event_result
            }
            EventResult::Exit => {
                exit = true;
                event_result
            }
            EventResult::CloseRequested => {
                // The windows need to be dropped whilst the event loop is running to allow for proper cleanup.
                self.winit_app.save_and_destroy();
                event_result
            }
        });

        if let Err(err) = combined_result {
            log::error!("Exiting because of error: {err}");
            exit = true;
            self.return_result = Err(err);
        }

        if save {
            log::debug!("Received an EventResult::Save - saving app state");
            self.winit_app.save();
        }

        if exit {
            if self.run_and_return {
                log::debug!("Asking to exit event loop…");
                event_loop.exit();
            } else {
                log::debug!("Quitting - saving app state…");
                self.winit_app.save_and_destroy();

                log::debug!("Exiting with return code 0");

                std::process::exit(0);
            }
        }

        self.check_redraw_requests(event_loop);
    }

    fn check_redraw_requests(&mut self, event_loop: &ActiveEventLoop) {
        // CLEARCPU: `handle_event_result` inside the invisible-window loop
        // below calls `check_redraw_requests`; guard against recursion so
        // continuous `request_repaint()` calls on a hidden/minimized window
        // cannot recurse on the stack before reaching the throttle below.
        if self.in_check_redraw {
            return;
        }
        self.in_check_redraw = true;

        let now = Instant::now();

        let mut invisible_window_ids = Vec::new();

        self.windows_next_repaint_times
            .retain(|window_id, repaint_time| {
                if now < *repaint_time {
                    return true; // not yet ready
                }

                if let Some(window) = self.winit_app.window(*window_id) {
                    // On Windows, invisible windows don't receive RedrawRequested
                    // events, so pending viewport commands (e.g. Visible(true)) would
                    // never be processed. We collect these windows to paint them
                    // directly below.
                    // See: https://github.com/emilk/egui/issues/5229
                    if is_invisible_or_minimized(&window) {
                        invisible_window_ids.push(*window_id);
                    } else if let Some(due) = self.winit_app.postpone_frame(*window_id, now) {
                        // CLEARCPU (#22): keep the repaint, just not before its slot.
                        *repaint_time = due;
                        self.postponed_windows.insert(*window_id);
                        return true;
                    } else {
                        self.last_invisible_repaint.remove(window_id);
                        log::trace!("request_redraw for {window_id:?}");
                        // Don't switch to `ControlFlow::Poll` here. `request_redraw`
                        // is enough to wake the event loop, and on Wayland the
                        // `RedrawRequested` event is only delivered once the
                        // compositor sends a frame callback. Polling in the meantime
                        // busy-loops a whole CPU core.
                        // See https://github.com/emilk/egui/issues/8326.
                        window.request_redraw();
                        self.windows_redraw_deadlines
                            .entry(*window_id)
                            .or_insert(now + MISSED_REDRAW_TIMEOUT);
                    }
                } else {
                    self.last_invisible_repaint.remove(window_id);
                    log::trace!("No window found for {window_id:?}");
                }
                false
            });

        // Paint invisible windows directly, since they won't receive
        // RedrawRequested events on Windows. This ensures that viewport
        // commands like Visible(true) are still processed.
        for window_id in &invisible_window_ids {
            self.last_invisible_repaint
                .insert(*window_id, Instant::now());
            let event_result =
                self.winit_app
                    .run_ui_and_paint(event_loop, *window_id, PassMode::Full);
            self.handle_event_result(event_loop, event_result);
        }

        // Throttle any already-scheduled repaints for invisible windows
        // to avoid busy-looping. If no repaint was requested by the app,
        // the window will simply sleep.
        // See: https://github.com/emilk/egui/issues/7776
        if !invisible_window_ids.is_empty() {
            let now = Instant::now();
            for window_id in &invisible_window_ids {
                if let Some(window) = self.winit_app.window(*window_id) {
                    if is_invisible_or_minimized(&window) {
                        let last = self.last_invisible_repaint.get(window_id).copied();
                        self.windows_next_repaint_times
                            .entry(*window_id)
                            .and_modify(|t| *t = throttle_invisible_repaint(*t, last));
                    } else {
                        // The window became visible during `run_ui_and_paint`
                        // (e.g. `ViewportCommand::Visible(true)`). Do not delay
                        // its immediate redraw.
                        self.last_invisible_repaint.remove(window_id);
                        if self
                            .windows_next_repaint_times
                            .get(window_id)
                            .is_some_and(|t| *t <= now)
                        {
                            self.windows_next_repaint_times.remove(window_id);
                            window.request_redraw();
                            self.windows_redraw_deadlines
                                .entry(*window_id)
                                .or_insert(now + MISSED_REDRAW_TIMEOUT);
                        }
                    }
                }
            }
        }

        // Keep the app logic running for windows whose `RedrawRequested` is overdue,
        // e.g. because the compositor withholds frame callbacks from a hidden window.
        let overdue_window_ids: Vec<WindowId> = self
            .windows_redraw_deadlines
            .iter()
            .filter(|(_, deadline)| **deadline <= now)
            .map(|(window_id, _)| *window_id)
            .collect();
        for window_id in overdue_window_ids {
            // The app may have run in the meantime, so only do this if the deadline
            // is still there:
            if self.windows_redraw_deadlines.remove(&window_id).is_some() {
                log::trace!("RedrawRequested is overdue for {window_id:?}: running logic only");
                let event_result =
                    self.winit_app
                        .run_ui_and_paint(event_loop, window_id, PassMode::LogicOnly);
                self.handle_event_result(event_loop, event_result);
            }
        }

        // Always set an explicit, sleeping control flow. Previously we only set
        // `WaitUntil` when a repaint was already scheduled, which meant that a
        // `ControlFlow::Poll` set earlier was never undone once the last timed
        // repaint had been consumed, leaving the loop spinning.
        // See https://github.com/emilk/egui/issues/8326.
        let next_repaint_time = core::iter::chain(
            self.windows_next_repaint_times.values(),
            self.windows_redraw_deadlines.values(),
        )
        .min()
        .copied();
        event_loop.set_control_flow(match next_repaint_time {
            Some(next_repaint_time) => ControlFlow::WaitUntil(next_repaint_time),
            None => ControlFlow::Wait,
        });

        self.in_check_redraw = false;
    }
}

impl<T: WinitApp> ApplicationHandler<UserEvent> for WinitAppWrapper<T> {
    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        profiling::scope!("Event::Suspended");

        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = self.winit_app.suspended(event_loop);
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        profiling::scope!("Event::Resumed");

        // Nb: Make sure this guard is dropped after this function returns.
        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = self.winit_app.resumed(event_loop);
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // On Mac, Cmd-Q we get here and then `run_app_on_demand` doesn't return (despite its name),
        // so we need to save state now:
        log::debug!("Received Event::LoopExiting - saving app state…");
        event_loop_context::with_event_loop_context(event_loop, move || {
            self.winit_app.save_and_destroy();
        });
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        profiling::function_scope!(egui_winit::short_device_event_description(&event));

        // Nb: Make sure this guard is dropped after this function returns.
        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = self.winit_app.device_event(event_loop, device_id, event);
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        profiling::function_scope!(match &event {
            UserEvent::RequestRepaint { .. } => "UserEvent::RequestRepaint",
            #[cfg(feature = "accesskit")]
            UserEvent::AccessKitActionRequest(_) => "UserEvent::AccessKitActionRequest",
        });

        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = match event {
                UserEvent::RequestRepaint {
                    when,
                    cumulative_pass_nr,
                    viewport_id,
                } => {
                    let current_pass_nr = self
                        .winit_app
                        .egui_ctx()
                        .map_or(0, |ctx| ctx.cumulative_pass_nr_for(viewport_id));
                    if current_pass_nr == cumulative_pass_nr
                        || current_pass_nr == cumulative_pass_nr + 1
                    {
                        log::trace!("UserEvent::RequestRepaint scheduling repaint at {when:?}");
                        if let Some(window_id) =
                            self.winit_app.window_id_from_viewport_id(viewport_id)
                        {
                            // Throttle repaints for invisible windows to prevent
                            // high CPU usage on Windows, while keeping the first
                            // wakeup of an idle hidden/minimized window (e.g. tray
                            // click or Ctrl+Shift+Esc) immediate.
                            // See: https://github.com/emilk/egui/issues/7776
                            let when = if let Some(window) = self.winit_app.window(window_id)
                                && is_invisible_or_minimized(&window)
                            {
                                throttle_invisible_repaint(
                                    when,
                                    self.last_invisible_repaint.get(&window_id).copied(),
                                )
                            } else {
                                when
                            };
                            Ok(EventResult::RepaintAt(window_id, when))
                        } else {
                            Ok(EventResult::Wait)
                        }
                    } else {
                        log::trace!("Got outdated UserEvent::RequestRepaint");
                        Ok(EventResult::Wait) // old request - we've already repainted
                    }
                }
                #[cfg(feature = "accesskit")]
                UserEvent::AccessKitActionRequest(request) => {
                    self.winit_app.on_accesskit_event(request)
                }
            };
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        if let winit::event::StartCause::ResumeTimeReached { .. } = cause {
            log::trace!("Woke up to check next_repaint_time");
        }

        // `check_redraw_requests` runs the app directly for invisible, minimized and overdue
        // windows, so the event loop must be current: an immediate viewport the app opens in that
        // pass needs it to create its window (without it the viewport's callback never runs and
        // `show_viewport_immediate` panics).
        event_loop_context::with_event_loop_context(event_loop, move || {
            self.check_redraw_requests(event_loop);
        });
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: winit::event::WindowEvent,
    ) {
        profiling::function_scope!(egui_winit::short_window_event_description(&event));

        // TODO(rust-windowing/winit#4859): remove once we are on a winit with that fix.
        #[cfg(target_os = "windows")]
        if self.dispatch_timers_before_paint
            && matches!(event, winit::event::WindowEvent::RedrawRequested)
        {
            dispatch_due_timers();
        }

        // Nb: Make sure this guard is dropped after this function returns.
        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = match event {
                winit::event::WindowEvent::RedrawRequested => {
                    self.windows_redraw_deadlines.remove(&window_id);
                    if self.postponed_windows.remove(&window_id) {
                        // This is the postponed repaint. It can come before its time.
                        self.windows_next_repaint_times.remove(&window_id);
                    }
                    self.winit_app
                        .run_ui_and_paint(event_loop, window_id, PassMode::Full)
                }
                _ => self.winit_app.window_event(event_loop, window_id, event),
            };

            self.handle_event_result(event_loop, event_result);
        });
    }
}

/// Run any win32 timers (`WM_TIMER`) that are due.
///
/// Windows generates the inertia of a precision touchpad flick from such a timer, running on our
/// thread. But `WM_TIMER` has lower priority than `WM_PAINT`, so for as long as we repaint
/// continuously, the timer starves. Since scrolling makes us repaint continuously, the inertia
/// would stall right after the fingers leave the touchpad, and then, once egui had gone idle,
/// arrive all at once as one huge mouse wheel event.
///
/// So we need to call this before each repaint.
/// See <https://github.com/emilk/egui/issues/4350>.
///
/// TODO(rust-windowing/winit#4859): remove once we are on a winit with that fix.
#[cfg(target_os = "windows")]
fn dispatch_due_timers() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_QS_POSTMESSAGE, PM_REMOVE, PeekMessageW, WM_TIMER,
    };

    profiling::function_scope!();

    /// Don't let a misbehaving timer stop us from painting.
    const MAX_TIMERS: usize = 16;

    for _ in 0..MAX_TIMERS {
        let mut msg = MSG::default();

        // `PM_QS_POSTMESSAGE` includes timers, but excludes messages sent from other threads.
        let flags = PM_REMOVE | PM_QS_POSTMESSAGE;

        // The touchpad timer doesn't belong to any window, yet filtering on that
        // (passing -1 for the window) does not find it. So we run the timers of all windows.
        let any_window = core::ptr::null_mut();

        // SAFETY: `msg` is a valid out-pointer, and we are on the thread running the event loop.
        // If a timer causes new window events, winit will buffer them until we are done.
        #[expect(unsafe_code)]
        unsafe {
            if PeekMessageW(&raw mut msg, any_window, WM_TIMER, WM_TIMER, flags) == 0 {
                break;
            }
            DispatchMessageW(&raw const msg);
        }
    }
}

#[cfg(not(target_os = "ios"))]
fn run_and_return(
    event_loop: &mut EventLoop<UserEvent>,
    winit_app: impl WinitApp,
    dispatch_timers_before_paint: bool,
) -> Result {
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;

    log::trace!("Entering the winit event loop (run_app_on_demand)…");

    let mut app = WinitAppWrapper::new(winit_app, true, dispatch_timers_before_paint);
    event_loop.run_app_on_demand(&mut app)?;
    log::debug!("eframe window closed");
    app.return_result
}

fn run_and_exit(
    event_loop: EventLoop<UserEvent>,
    winit_app: impl WinitApp,
    dispatch_timers_before_paint: bool,
) -> Result {
    log::trace!("Entering the winit event loop (run_app)…");

    // When to repaint what window
    let mut app = WinitAppWrapper::new(winit_app, false, dispatch_timers_before_paint);
    event_loop.run_app(&mut app)?;

    log::debug!("winit event loop unexpectedly returned");
    Ok(())
}

// ----------------------------------------------------------------------------

// CLEARCPU: the CPU renderer. Mirrors the glow pair below.

#[cfg(feature = "software")]
pub fn run_software(
    app_name: &str,
    mut native_options: epi::NativeOptions,
    egui_ctx: Option<egui::Context>,
    app_creator: epi::AppCreator<'_>,
) -> Result {
    use super::software_integration::SoftwareWinitApp;

    let dispatch_timers_before_paint = native_options.dispatch_timers_before_paint;

    #[cfg(not(target_os = "ios"))]
    if native_options.run_and_return {
        return with_event_loop(native_options, |event_loop, native_options| {
            let mut app = SoftwareWinitApp::new(event_loop, app_name, native_options, app_creator);
            app.set_egui_ctx(egui_ctx);
            run_and_return(event_loop, app, dispatch_timers_before_paint)
        })?;
    }

    let event_loop = create_event_loop(&mut native_options)?;
    let mut app = SoftwareWinitApp::new(&event_loop, app_name, native_options, app_creator);
    app.set_egui_ctx(egui_ctx);
    run_and_exit(event_loop, app, dispatch_timers_before_paint)
}

#[cfg(feature = "software")]
pub fn create_software<'a>(
    app_name: &str,
    native_options: epi::NativeOptions,
    app_creator: epi::AppCreator<'a>,
    event_loop: &EventLoop<UserEvent>,
) -> impl ApplicationHandler<UserEvent> + 'a {
    use super::software_integration::SoftwareWinitApp;

    let dispatch_timers_before_paint = native_options.dispatch_timers_before_paint;
    let app = SoftwareWinitApp::new(event_loop, app_name, native_options, app_creator);
    WinitAppWrapper::new(app, true, dispatch_timers_before_paint)
}

// ----------------------------------------------------------------------------

#[cfg(feature = "glow")]
pub fn run_glow(
    app_name: &str,
    mut native_options: epi::NativeOptions,
    egui_ctx: Option<egui::Context>,
    app_creator: epi::AppCreator<'_>,
) -> Result {
    use super::glow_integration::GlowWinitApp;

    let dispatch_timers_before_paint = native_options.dispatch_timers_before_paint;

    #[cfg(not(target_os = "ios"))]
    if native_options.run_and_return {
        return with_event_loop(native_options, |event_loop, native_options| {
            let glow_eframe =
                GlowWinitApp::new(event_loop, app_name, native_options, egui_ctx, app_creator);
            run_and_return(event_loop, glow_eframe, dispatch_timers_before_paint)
        })?;
    }

    let event_loop = create_event_loop(&mut native_options)?;
    let glow_eframe =
        GlowWinitApp::new(&event_loop, app_name, native_options, egui_ctx, app_creator);
    run_and_exit(event_loop, glow_eframe, dispatch_timers_before_paint)
}

#[cfg(feature = "glow")]
pub fn create_glow<'a>(
    app_name: &str,
    native_options: epi::NativeOptions,
    app_creator: epi::AppCreator<'a>,
    event_loop: &EventLoop<UserEvent>,
) -> impl ApplicationHandler<UserEvent> + 'a {
    use super::glow_integration::GlowWinitApp;

    let dispatch_timers_before_paint = native_options.dispatch_timers_before_paint;
    let glow_eframe = GlowWinitApp::new(event_loop, app_name, native_options, None, app_creator);
    WinitAppWrapper::new(glow_eframe, true, dispatch_timers_before_paint)
}

// ----------------------------------------------------------------------------

#[cfg(feature = "wgpu_no_default_features")]
pub fn run_wgpu(
    app_name: &str,
    mut native_options: epi::NativeOptions,
    egui_ctx: Option<egui::Context>,
    app_creator: epi::AppCreator<'_>,
) -> Result {
    use super::wgpu_integration::WgpuWinitApp;

    let dispatch_timers_before_paint = native_options.dispatch_timers_before_paint;

    #[cfg(not(target_os = "ios"))]
    if native_options.run_and_return {
        return with_event_loop(native_options, |event_loop, native_options| {
            let wgpu_eframe =
                WgpuWinitApp::new(event_loop, app_name, native_options, egui_ctx, app_creator);
            run_and_return(event_loop, wgpu_eframe, dispatch_timers_before_paint)
        })?;
    }

    let event_loop = create_event_loop(&mut native_options)?;
    let wgpu_eframe =
        WgpuWinitApp::new(&event_loop, app_name, native_options, egui_ctx, app_creator);
    run_and_exit(event_loop, wgpu_eframe, dispatch_timers_before_paint)
}

#[cfg(feature = "wgpu_no_default_features")]
pub fn create_wgpu<'a>(
    app_name: &str,
    native_options: epi::NativeOptions,
    app_creator: epi::AppCreator<'a>,
    event_loop: &EventLoop<UserEvent>,
) -> impl ApplicationHandler<UserEvent> + 'a {
    use super::wgpu_integration::WgpuWinitApp;

    let dispatch_timers_before_paint = native_options.dispatch_timers_before_paint;
    let wgpu_eframe = WgpuWinitApp::new(event_loop, app_name, native_options, None, app_creator);
    WinitAppWrapper::new(wgpu_eframe, true, dispatch_timers_before_paint)
}

// ----------------------------------------------------------------------------

/// A proxy to the eframe application that implements [`ApplicationHandler`].
///
/// This can be run directly on your own [`EventLoop`] by itself or with other
/// windows you manage outside of eframe.
pub struct EframeWinitApplication<'a> {
    wrapper: Box<dyn ApplicationHandler<UserEvent> + 'a>,
    control_flow: ControlFlow,
}

impl ApplicationHandler<UserEvent> for EframeWinitApplication<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.resumed(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        self.wrapper.window_event(event_loop, window_id, event);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        self.wrapper.new_events(event_loop, cause);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.wrapper.user_event(event_loop, event);
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        self.wrapper.device_event(event_loop, device_id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.about_to_wait(event_loop);
        self.control_flow = event_loop.control_flow();
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.memory_warning(event_loop);
    }
}

impl<'a> EframeWinitApplication<'a> {
    pub(crate) fn new<T: ApplicationHandler<UserEvent> + 'a>(app: T) -> Self {
        Self {
            wrapper: Box::new(app),
            control_flow: ControlFlow::default(),
        }
    }

    /// Pump the `EventLoop` to check for and dispatch pending events to this application.
    ///
    /// Returns either the exit code for the application or the final state of the [`ControlFlow`]
    /// after all events have been dispatched in this iteration.
    ///
    /// This is useful when your [`EventLoop`] is not the main event loop for your application.
    /// See the `external_eventloop_async` example.
    #[cfg(not(target_os = "ios"))]
    pub fn pump_eframe_app(
        &mut self,
        event_loop: &mut EventLoop<UserEvent>,
        timeout: Option<core::time::Duration>,
    ) -> EframePumpStatus {
        use winit::platform::pump_events::{EventLoopExtPumpEvents as _, PumpStatus};

        match event_loop.pump_app_events(timeout, self) {
            PumpStatus::Continue => EframePumpStatus::Continue(self.control_flow),
            PumpStatus::Exit(code) => EframePumpStatus::Exit(code),
        }
    }
}

/// Either an exit code or a [`ControlFlow`] from the [`ActiveEventLoop`].
///
/// The result of [`EframeWinitApplication::pump_eframe_app`].
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy)]
pub enum EframePumpStatus {
    /// The final state of the [`ControlFlow`] after all events have been dispatched
    ///
    /// Callers should perform the action that is appropriate for the [`ControlFlow`] value.
    Continue(ControlFlow),

    /// The exit code for the application
    Exit(i32),
}

/// CLEARCPU: pins the "do not register for raw device input" divergence
/// (`FORK.md` #9). A rebase that drops the
/// `listen_device_events(Never)` call leaves winit's default `WhenFocused`
/// registration in place, and every mouse packet system-wide then reaches the
/// UI thread as `WM_INPUT` while one of our windows is focused.
#[cfg(all(test, target_os = "windows"))]
mod tests {
    use windows_sys::Win32::UI::Input::{GetRegisteredRawInputDevices, RAWINPUTDEVICE};
    use winit::platform::windows::EventLoopBuilderExtWindows as _;

    use super::*;

    const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
    const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
    const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x06;

    /// The raw-input registrations of this process (registration is process-wide).
    #[expect(unsafe_code)]
    fn registered_raw_input_devices() -> Vec<RAWINPUTDEVICE> {
        let device_size = size_of::<RAWINPUTDEVICE>() as u32;
        let mut count = 0_u32;
        // SAFETY: a null buffer only asks for the number of registered devices,
        // which is written to the valid `count`.
        let queried = unsafe {
            GetRegisteredRawInputDevices(core::ptr::null_mut(), &raw mut count, device_size)
        };
        assert_eq!(queried, 0, "querying the raw input device count failed");
        if count == 0 {
            // A non-null buffer with a zero capacity is rejected, so do not ask.
            return Vec::new();
        }

        let mut devices = vec![
            RAWINPUTDEVICE {
                usUsagePage: 0,
                usUsage: 0,
                dwFlags: 0,
                hwndTarget: core::ptr::null_mut(),
            };
            count as usize
        ];
        // SAFETY: `devices` holds `count` initialised entries and `count` is its
        // exact capacity in `RAWINPUTDEVICE`s, as the API requires.
        let written = unsafe {
            GetRegisteredRawInputDevices(devices.as_mut_ptr(), &raw mut count, device_size)
        };
        assert_ne!(written, u32::MAX, "reading the raw input devices failed");
        devices.truncate(written as usize);
        devices
    }

    #[test]
    fn event_loop_creation_unregisters_raw_mouse_and_keyboard_input() {
        let mut native_options = epi::NativeOptions {
            // The test thread is not the main thread; winit refuses to build an
            // event loop there unless asked to.
            event_loop_builder: Some(Box::new(|builder| {
                builder.with_any_thread(true);
            })),
            ..Default::default()
        };
        let _event_loop = create_event_loop(&mut native_options).expect("event loop");

        let still_registered: Vec<(u16, u16)> = registered_raw_input_devices()
            .iter()
            .filter(|device| {
                device.usUsagePage == HID_USAGE_PAGE_GENERIC
                    && matches!(
                        device.usUsage,
                        HID_USAGE_GENERIC_MOUSE | HID_USAGE_GENERIC_KEYBOARD
                    )
            })
            .map(|device| (device.usUsagePage, device.usUsage))
            .collect();
        assert!(
            still_registered.is_empty(),
            "raw mouse/keyboard input is still registered after event loop creation \
             (page, usage): {still_registered:?}"
        );
    }

    #[test]
    fn throttle_invisible_repaint_wakes_idle_windows_immediately_and_throttles_bursts() {
        let t0 = Instant::now();
        // An invisible window that has not painted recently wakes up immediately.
        assert_eq!(throttle_invisible_repaint(t0, None), t0);
        // An invisible window that painted >100 ms ago also wakes up immediately.
        let requested_after_idle = t0 + Duration::from_millis(250);
        assert_eq!(
            throttle_invisible_repaint(requested_after_idle, Some(t0)),
            requested_after_idle
        );
        // A burst request 10 ms after painting is pushed out to `last + 100 ms`.
        let burst = t0 + Duration::from_millis(10);
        assert_eq!(
            throttle_invisible_repaint(burst, Some(t0)),
            t0 + INVISIBLE_WINDOW_REPAINT_INTERVAL
        );
    }
}
