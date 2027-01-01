//! Note that this file contains code very similar to [`super::glow_integration`].
//! When making changes to one you often also want to apply it to the other.
//!
//! This is also very complex code, and not very pretty.
//! There is a bunch of improvements we could do,
//! like removing a bunch of `unwraps`.

use core::{cell::RefCell, num::NonZeroU32};
use std::{rc::Rc, sync::Arc, time::Instant};

use egui_winit::ActionRequested;
use parking_lot::Mutex;
use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _};
use winit::{
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};

use ahash::HashMap;
use egui::{
    DeferredViewportUiCallback, FullOutput, ImmediateViewport, OrderedViewportIdMap, TexturesDelta,
    ViewportBuilder, ViewportClass, ViewportId, ViewportIdPair, ViewportIdSet, ViewportInfo,
    ViewportOutput,
};
#[cfg(feature = "accesskit")]
use egui_winit::accesskit_winit;
use log::warn;
use winit_integration::UserEvent;

use crate::{
    App, AppCreator, CreationContext, NativeOptions, Result, Storage,
    native::{
        epi_integration::EpiIntegration,
        winit_integration::{
            EventResult, PassMode, ResidencyAction, ResidencyTimer, sleep_if_invisible_or_minimized,
        },
    },
};

use super::{epi_integration, event_loop_context, winit_integration, winit_integration::WinitApp};

// ----------------------------------------------------------------------------
// Types:

pub struct WgpuWinitApp<'app> {
    repaint_proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
    app_name: String,
    native_options: NativeOptions,

    /// Set at initialization, then taken and set to `None` in `init_run_state`.
    app_creator: Option<AppCreator<'app>>,

    /// Set when we are actually up and running.
    running: Option<WgpuWinitRunning<'app>>,

    /// An optional pre-existing egui context. If `Some`, it is used instead of
    /// creating a new one via [`winit_integration::create_egui_context`]. Taken during initialization.
    egui_ctx: Option<egui::Context>,
}

/// State that is initialized when the application is first starts running via
/// a Resumed event. On Android this ensures that any graphics state is only
/// initialized once the application has an associated `SurfaceView`.
struct WgpuWinitRunning<'app> {
    integration: EpiIntegration,

    /// The users application.
    app: Box<dyn 'app + App>,

    /// Wrapped in an `Rc<RefCell<…>>` so it can be re-entrantly shared via a weak-pointer.
    shared: Rc<RefCell<SharedState>>,

    pending_deltas: TexturesDelta,
}

impl Drop for WgpuWinitRunning<'_> {
    fn drop(&mut self) {
        // Avoid debug panic when dropping unapplied deltas on teardown
        self.pending_deltas.clear();
    }
}

/// Everything needed by the immediate viewport renderer.\
///
/// This is shared by all viewports.
///
/// Wrapped in an `Rc<RefCell<…>>` so it can be re-entrantly shared via a weak-pointer.
pub struct SharedState {
    egui_ctx: egui::Context,
    viewports: Viewports,
    painter: egui_wgpu::winit::Painter,
    viewport_from_window: HashMap<WindowId, ViewportId>,
    focused_viewport: Option<ViewportId>,
    resized_viewport: Option<ViewportId>,

    /// Passed on to each [`egui_winit::State`]. See [`NativeOptions::clipboard_shortcuts`].
    clipboard_shortcuts: bool,

    /// Keeps the hidden-window grace window for the painter's resident GPU state.
    residency: ResidencyTimer,
}

pub type Viewports = egui::OrderedViewportIdMap<Viewport>;

pub struct Viewport {
    ids: ViewportIdPair,
    class: ViewportClass,
    builder: ViewportBuilder,
    deferred_commands: Vec<egui::viewport::ViewportCommand>,
    info: ViewportInfo,
    actions_requested: Vec<ActionRequested>,

    /// Any not yet applied deltas for this viewport.
    pending_delta: TexturesDelta,

    /// `None` for sync viewports.
    viewport_ui_cb: Option<Arc<DeferredViewportUiCallback>>,

    /// Window surface state that's initialized when the app starts running via a Resumed event
    /// and on Android will also be destroyed if the application is paused.
    window: Option<Arc<Window>>,

    /// The app's latest explicit visibility request. Kept separately from the native window
    /// because Wayland reports visibility as unknown and does not implement `set_visible`.
    app_visible: Option<bool>,

    /// `window` and `egui_winit` are initialized together.
    egui_winit: Option<egui_winit::State>,
}

impl Drop for Viewport {
    fn drop(&mut self) {
        // Avoid debug panic when dropping unapplied deltas on teardown
        self.pending_delta.clear();
    }
}

// ----------------------------------------------------------------------------

impl<'app> WgpuWinitApp<'app> {
    pub fn new(
        event_loop: &EventLoop<UserEvent>,
        app_name: &str,
        native_options: NativeOptions,
        egui_ctx: Option<egui::Context>,
        app_creator: AppCreator<'app>,
    ) -> Self {
        profiling::function_scope!();

        #[cfg(feature = "__screenshot")]
        assert!(
            std::env::var("EFRAME_SCREENSHOT_TO").is_err(),
            "EFRAME_SCREENSHOT_TO not yet implemented for wgpu backend"
        );

        Self {
            repaint_proxy: Arc::new(Mutex::new(event_loop.create_proxy())),
            app_name: app_name.to_owned(),
            native_options,
            running: None,
            app_creator: Some(app_creator),
            egui_ctx,
        }
    }

    /// Create a window for all viewports lacking one.
    fn initialized_all_windows(&mut self, event_loop: &ActiveEventLoop) {
        let Some(running) = &mut self.running else {
            return;
        };
        let mut shared = running.shared.borrow_mut();
        let SharedState {
            viewports,
            painter,
            viewport_from_window,
            clipboard_shortcuts,
            ..
        } = &mut *shared;

        for viewport in viewports.values_mut() {
            viewport.initialize_window(
                event_loop,
                &running.integration.egui_ctx,
                viewport_from_window,
                painter,
                *clipboard_shortcuts,
            );
        }
    }

    #[cfg(target_os = "android")]
    fn recreate_window(&self, event_loop: &ActiveEventLoop, running: &WgpuWinitRunning<'app>) {
        let SharedState {
            egui_ctx,
            viewports,
            viewport_from_window,
            painter,
            clipboard_shortcuts,
            ..
        } = &mut *running.shared.borrow_mut();

        initialize_or_update_viewport(
            viewports,
            ViewportIdPair::ROOT,
            ViewportClass::Root,
            self.native_options.viewport.clone(),
            None,
            painter,
        )
        .initialize_window(
            event_loop,
            egui_ctx,
            viewport_from_window,
            painter,
            *clipboard_shortcuts,
        );
    }

    #[cfg(target_os = "android")]
    fn drop_window(&mut self) -> Result<(), egui_wgpu::WgpuError> {
        if let Some(running) = &mut self.running {
            let mut shared = running.shared.borrow_mut();
            shared.viewports.remove(&ViewportId::ROOT);
            pollster::block_on(shared.painter.set_window(ViewportId::ROOT, None))?;
        }
        Ok(())
    }

    fn init_run_state(
        &mut self,
        egui_ctx: egui::Context,
        event_loop: &ActiveEventLoop,
        storage: Option<Box<dyn Storage>>,
        window: Window,
        builder: ViewportBuilder,
    ) -> crate::Result<&mut WgpuWinitRunning<'app>> {
        profiling::function_scope!();
        // Inject the display handle into the wgpu setup so that wgpu can create
        // surfaces on platforms that require it (e.g. GLES on Wayland).
        let mut wgpu_options = self.native_options.wgpu_options.clone();
        if let egui_wgpu::WgpuSetup::CreateNew(ref mut create_new) = wgpu_options.wgpu_setup
            && create_new.display_handle.is_none()
        {
            create_new.display_handle = Some(Box::new(event_loop.owned_display_handle()));
        }
        let mut painter = pollster::block_on(egui_wgpu::winit::Painter::new(
            egui_ctx.clone(),
            wgpu_options,
            self.native_options.viewport.transparent.unwrap_or(false),
            egui_wgpu::RendererOptions {
                msaa_samples: self.native_options.multisampling as _,
                depth_stencil_format: egui_wgpu::depth_format_from_bits(
                    self.native_options.depth_buffer,
                    self.native_options.stencil_buffer,
                ),
                dithering: self.native_options.dithering,
                ..Default::default()
            },
        ));

        let mut viewport_info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut viewport_info, &egui_ctx, &window, true);

        {
            // Tell egui right away about native_pixels_per_point etc,
            // so that the app knows about it during app creation:
            let pixels_per_point = egui_winit::pixels_per_point(&egui_ctx, &window);

            egui_ctx.input_mut(|i| {
                i.raw
                    .viewports
                    .insert(ViewportId::ROOT, viewport_info.clone());
                i.pixels_per_point = pixels_per_point;
            });
        }

        let window = Arc::new(window);

        {
            profiling::scope!("set_window");
            pollster::block_on(painter.set_window(ViewportId::ROOT, Some(Arc::clone(&window))))?;
        }

        let wgpu_render_state = painter.render_state();

        let mut integration = EpiIntegration::new(
            egui_ctx.clone(),
            &window,
            &self.app_name,
            &self.native_options,
            storage,
            #[cfg(feature = "glow")]
            None,
            #[cfg(feature = "glow")]
            None,
            wgpu_render_state.clone(),
        );
        // CLEARCPU: use the negotiated compositor mode for the app's backdrop.
        integration.frame.info.transparent_surface =
            painter.has_premultiplied_surface(ViewportId::ROOT);

        {
            let event_loop_proxy = Arc::clone(&self.repaint_proxy);

            egui_ctx.set_request_repaint_callback(move |info| {
                log::trace!("request_repaint_callback: {info:?}");
                let when = Instant::now() + info.delay;
                let cumulative_pass_nr = info.current_cumulative_pass_nr;

                event_loop_proxy
                    .lock()
                    .send_event(UserEvent::RequestRepaint {
                        when,
                        cumulative_pass_nr,
                        viewport_id: info.viewport_id,
                    })
                    .ok();
            });
        }

        let mut egui_winit = egui_winit::State::new(
            egui_ctx.clone(),
            ViewportId::ROOT,
            event_loop,
            Some(window.scale_factor() as f32),
            event_loop.system_theme(),
            painter.max_texture_side(),
        );
        egui_winit.set_clipboard_shortcuts(self.native_options.clipboard_shortcuts);

        #[cfg(feature = "accesskit")]
        {
            let event_loop_proxy = self.repaint_proxy.lock().clone();
            egui_winit.init_accesskit(event_loop, &window, event_loop_proxy);
        }

        let app_creator = core::mem::take(&mut self.app_creator)
            .expect("Single-use AppCreator has unexpectedly already been taken");

        crate::maybe_attach_inspection_plugin(&egui_ctx, Some(self.app_name.clone()));

        let cc = CreationContext {
            egui_ctx: egui_ctx.clone(),
            integration_info: integration.frame.info().clone(),
            storage: integration.frame.storage(),
            #[cfg(feature = "glow")]
            gl: None,
            #[cfg(feature = "glow")]
            get_proc_address: None,
            wgpu_render_state,
            window: Some(Arc::clone(&window)),
            raw_display_handle: window.display_handle().map(|h| h.as_raw()),
            raw_window_handle: window.window_handle().map(|h| h.as_raw()),
            embedded_views: integration.frame.embedded_views().clone(),
        };
        let app = {
            profiling::scope!("user_app_creator");
            app_creator(&cc).map_err(crate::Error::AppCreation)?
        };

        let mut viewport_from_window = HashMap::default();
        viewport_from_window.insert(window.id(), ViewportId::ROOT);

        let mut viewports = Viewports::default();
        viewports.insert(
            ViewportId::ROOT,
            Viewport {
                ids: ViewportIdPair::ROOT,
                class: ViewportClass::Root,
                builder,
                deferred_commands: vec![],
                info: viewport_info,
                actions_requested: Default::default(),
                viewport_ui_cb: None,
                window: Some(window),
                app_visible: None,
                egui_winit: Some(egui_winit),
                pending_delta: Default::default(),
            },
        );

        let shared = Rc::new(RefCell::new(SharedState {
            egui_ctx,
            viewport_from_window,
            viewports,
            painter,
            focused_viewport: Some(ViewportId::ROOT),
            resized_viewport: None,
            clipboard_shortcuts: self.native_options.clipboard_shortcuts,
            residency: ResidencyTimer::default(),
        }));

        {
            // Create a weak pointer so that we don't keep state alive for too long.
            let shared = Rc::downgrade(&shared);
            let beginning = integration.beginning;

            egui::Context::set_immediate_viewport_renderer(move |_egui_ctx, immediate_viewport| {
                if let Some(shared) = shared.upgrade() {
                    render_immediate_viewport(beginning, &shared, immediate_viewport);
                } else {
                    log::warn!("render_sync_callback called after window closed");
                }
            });
        }

        Ok(self.running.insert(WgpuWinitRunning {
            integration,
            app,
            shared,
            pending_deltas: Default::default(),
        }))
    }
}

impl WinitApp for WgpuWinitApp<'_> {
    fn egui_ctx(&self) -> Option<&egui::Context> {
        self.running.as_ref().map(|r| &r.integration.egui_ctx)
    }

    fn window(&self, window_id: WindowId) -> Option<Arc<Window>> {
        self.running
            .as_ref()
            .and_then(|r| {
                let shared = r.shared.borrow();
                let id = shared.viewport_from_window.get(&window_id)?;
                shared.viewports.get(id).map(|v| v.window.clone())
            })
            .flatten()
    }

    fn window_id_from_viewport_id(&self, id: ViewportId) -> Option<WindowId> {
        Some(
            self.running
                .as_ref()?
                .shared
                .borrow()
                .viewports
                .get(&id)?
                .window
                .as_ref()?
                .id(),
        )
    }

    fn save(&mut self) {
        log::debug!("WinitApp::save called");
        if let Some(running) = self.running.as_mut() {
            running.save();
        }
    }

    fn save_and_destroy(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.save_and_destroy();
        }
    }

    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        mode: PassMode,
    ) -> Result<EventResult> {
        self.initialized_all_windows(event_loop);

        if let Some(running) = &mut self.running {
            running.run_ui_and_paint(window_id, event_loop, mode)
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> crate::Result<EventResult> {
        log::debug!("Event::Resumed");

        let running = if let Some(running) = &self.running {
            #[cfg(target_os = "android")]
            self.recreate_window(event_loop, running);
            running
        } else {
            let storage = if let Some(file) = &self.native_options.persistence_path {
                epi_integration::create_storage_with_file(file)
            } else {
                epi_integration::create_storage(
                    self.native_options
                        .viewport
                        .app_id
                        .as_ref()
                        .unwrap_or(&self.app_name),
                )
            };
            let egui_ctx = self
                .egui_ctx
                .take()
                .unwrap_or_else(|| winit_integration::create_egui_context(storage.as_deref()));
            let (window, builder) = create_window(
                &egui_ctx,
                event_loop,
                storage.as_deref(),
                &mut self.native_options,
            )?;
            self.init_run_state(egui_ctx, event_loop, storage, window, builder)?
        };

        let viewport = &running.shared.borrow().viewports[&ViewportId::ROOT];
        if let Some(window) = &viewport.window {
            Ok(EventResult::RepaintNow(window.id()))
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn suspended(&mut self, _: &ActiveEventLoop) -> crate::Result<EventResult> {
        #[cfg(target_os = "android")]
        self.drop_window()?;
        Ok(EventResult::Save)
    }

    fn device_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) -> crate::Result<EventResult> {
        if let winit::event::DeviceEvent::MouseMotion { delta } = event
            && let Some(running) = &mut self.running
        {
            // `MouseMotion` is not associated with any window, so we deliver it to
            // the viewport that has the pointer (or an ongoing drag), preferring the focused one.
            // We don't require that viewport to have focus, since another viewport may have stolen it
            // (e.g. on Wayland, where focus-stealing prevention can refuse `ViewportCommand::Focus`).
            let mut shared = running.shared.borrow_mut();
            let focused_viewport = shared.focused_viewport;
            let viewports = &mut shared.viewports;
            if let Some(window_id) = focused_viewport
                .and_then(|id| viewports.get_mut(&id))
                .and_then(|viewport| viewport.on_mouse_motion(delta))
                .or_else(|| {
                    viewports
                        .values_mut()
                        .find_map(|viewport| viewport.on_mouse_motion(delta))
                })
            {
                return Ok(EventResult::RepaintNext(window_id));
            }
        }

        Ok(EventResult::Wait)
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: winit::event::WindowEvent,
    ) -> crate::Result<EventResult> {
        self.initialized_all_windows(event_loop);

        if let Some(running) = &mut self.running {
            Ok(running.on_window_event(window_id, &event))
        } else {
            // running is removed to get ready for exiting
            Ok(EventResult::Exit)
        }
    }

    #[cfg(feature = "accesskit")]
    fn on_accesskit_event(&mut self, event: accesskit_winit::Event) -> crate::Result<EventResult> {
        if let Some(running) = &mut self.running {
            let mut shared_lock = running.shared.borrow_mut();
            let SharedState {
                viewport_from_window,
                viewports,
                ..
            } = &mut *shared_lock;
            if let Some(viewport) = viewport_from_window
                .get(&event.window_id)
                .and_then(|id| viewports.get_mut(id))
                && let Some(egui_winit) = &mut viewport.egui_winit
            {
                return Ok(winit_integration::on_accesskit_window_event(
                    egui_winit,
                    event.window_id,
                    &event.window_event,
                ));
            }
        }

        Ok(EventResult::Wait)
    }
}

impl WgpuWinitRunning<'_> {
    /// Saves the application state
    fn save(&mut self) {
        let shared = self.shared.borrow();
        // This is done because of the "save on suspend" logic on Android. Once the application is suspended, there is no window associated to it.
        let window = if let Some(Viewport { window, .. }) = shared.viewports.get(&ViewportId::ROOT)
        {
            window.as_deref()
        } else {
            None
        };
        self.integration.save(self.app.as_mut(), window);
    }

    fn save_and_destroy(&mut self) {
        profiling::function_scope!();

        self.integration.egui_ctx.on_exit();
        self.save();

        #[cfg(feature = "glow")]
        self.app.on_exit(None);

        #[cfg(not(feature = "glow"))]
        self.app.on_exit();

        let mut shared = self.shared.borrow_mut();
        shared.painter.destroy();
    }

    /// This is called both for the root viewport, and all deferred viewports.
    fn run_ui_and_paint(
        &mut self,
        window_id: WindowId,
        event_loop: &ActiveEventLoop,
        mode: PassMode,
    ) -> Result<EventResult> {
        profiling::function_scope!();

        let Some(viewport_id) = self
            .shared
            .borrow()
            .viewport_from_window
            .get(&window_id)
            .copied()
        else {
            return Ok(EventResult::Wait);
        };

        profiling::finish_frame!();

        let Self {
            app,
            integration,
            shared,
            pending_deltas,
        } = self;

        let mut frame_timer = crate::stopwatch::Stopwatch::new();
        frame_timer.start();

        let (viewport_ui_cb, raw_input, is_visible, show_ui) = {
            profiling::scope!("Prepare");
            let mut shared_lock = shared.borrow_mut();

            let SharedState {
                egui_ctx,
                viewports,
                painter,
                residency,
                ..
            } = &mut *shared_lock;

            if viewport_id != ViewportId::ROOT {
                let Some(viewport) = viewports.get(&viewport_id) else {
                    return Ok(EventResult::Wait);
                };

                if viewport.viewport_ui_cb.is_none() {
                    // This will only happen if this is an immediate viewport.
                    // That means that the viewport cannot be rendered by itself and needs his parent to be rendered.
                    if let Some(viewport) = viewports.get(&viewport.ids.parent)
                        && let Some(window) = viewport.window.as_ref()
                    {
                        return Ok(EventResult::RepaintNext(window.id()));
                    }
                    return Ok(EventResult::Wait);
                }
            }

            let Some(viewport) = viewports.get(&viewport_id) else {
                return Ok(EventResult::Wait);
            };

            let Some(window) = viewport.window.as_ref() else {
                return Ok(EventResult::Wait);
            };
            let viewport_ui_cb = viewport.viewport_ui_cb.clone();
            let window = Arc::clone(window);

            if let Some(viewport) = viewports.get_mut(&viewport_id) {
                egui_winit::update_viewport_info(
                    &mut viewport.info,
                    &integration.egui_ctx,
                    &window,
                    false,
                );
            }

            // A hidden window is not painted, since nothing would be shown — unless someone
            // wants the pixels anyway, e.g. to screenshot an app that is in the background:
            let is_visible = viewports
                .get(&viewport_id)
                .is_some_and(|viewport| viewport_wants_paint(viewport, integration.is_first_frame));
            let descendant_visible =
                is_visible_descendant_with(viewports, viewport_id, &|viewport| {
                    viewport_wants_paint(viewport, false)
                });
            let show_ui = mode == PassMode::Full
                && FrameVisibility::new(is_visible, descendant_visible).run_ui;

            let gpu_target = if !show_ui {
                None
            } else if is_visible {
                Some((viewport_id, Arc::clone(&window)))
            } else if painter.render_state().is_none() {
                visible_viewport_with_window(viewports)
            } else {
                None
            };

            if let Some((gpu_viewport_id, gpu_window)) = gpu_target {
                profiling::scope!("set_window");
                if let Err(err) =
                    pollster::block_on(painter.set_window(gpu_viewport_id, Some(gpu_window)))
                {
                    if integration.is_first_frame {
                        return Err(err.into());
                    }
                    log::warn!("Transient wgpu set_window failure for {gpu_viewport_id:?}: {err}");
                    integration.egui_ctx.request_repaint_after_for(
                        core::time::Duration::from_millis(100),
                        gpu_viewport_id,
                    );
                    return Ok(EventResult::Wait);
                }
            }

            apply_residency(
                &mut integration.frame.wgpu_render_state,
                painter,
                egui_ctx,
                residency,
                viewport_id,
                show_ui || any_viewport_visible(viewports),
            );

            integration.pre_update();

            let mut raw_input = {
                let Some(viewport) = viewports.get_mut(&viewport_id) else {
                    return Ok(EventResult::Wait);
                };
                let Some(egui_winit) = viewport.egui_winit.as_mut() else {
                    return Ok(EventResult::Wait);
                };
                egui_winit.take_egui_input(&window)
            };
            raw_input.time = Some(integration.beginning.elapsed().as_secs_f64());
            raw_input.viewports = viewports
                .iter()
                .map(|(id, viewport)| (*id, viewport.info.clone()))
                .collect();

            (viewport_ui_cb, raw_input, is_visible, show_ui)
        };

        if !show_ui {
            // Nothing will be shown, so we run no egui pass at all.
            // That way all ui state is left untouched, and is still there
            // when this viewport becomes visible again.
            let is_root_viewport = viewport_ui_cb.is_none();
            if is_root_viewport {
                // The app logic keeps ticking, so it can e.g. ask to be shown again:
                let egui::LogicOutput {
                    platform_output,
                    viewport_commands,
                } = integration.update_logic_only(app.as_mut(), raw_input);

                let mut shared_mut = shared.borrow_mut();
                let SharedState { viewports, .. } = &mut *shared_mut;

                if let Some(viewport) = viewports.get_mut(&viewport_id) {
                    viewport.info.events.clear(); // they should have been processed
                    if let Viewport {
                        window: Some(window),
                        egui_winit: Some(egui_winit),
                        ..
                    } = viewport
                    {
                        egui_winit.handle_platform_output_with_event_loop(
                            window,
                            event_loop,
                            platform_output,
                        );
                    }
                }

                for (id, commands) in viewport_commands {
                    if let Some(viewport) = viewports.get_mut(&id) {
                        viewport.process_commands(&integration.egui_ctx, commands);
                    }
                }
            }

            let prepare_to_show = core::mem::take(&mut integration.frame.prepare_to_show);

            let (became_visible, any_visible_after) = {
                let shared_ref = shared.borrow();
                let viewport = shared_ref.viewports.get(&viewport_id);
                let window = viewport.and_then(|viewport| viewport.window.as_deref());
                if !prepare_to_show {
                    sleep_if_invisible_or_minimized(window);
                }
                (
                    // Not on a logic-only pass of a visible window: that one still waits for
                    // the redraw it asked for.
                    !is_visible
                        && viewport.is_some_and(|viewport| viewport_is_visible(viewport, false)),
                    any_viewport_visible(&shared_ref.viewports),
                )
            };

            {
                let mut shared_mut = shared.borrow_mut();
                let SharedState {
                    egui_ctx,
                    painter,
                    residency,
                    viewports,
                    ..
                } = &mut *shared_mut;
                // CLEARCPU (#16): the grace starts again, so what this creates goes away again
                // if the window stays hidden.
                if prepare_to_show
                    && !any_visible_after
                    && let Some(window) = viewports
                        .get(&viewport_id)
                        .and_then(|viewport| viewport.window.as_ref())
                {
                    match pollster::block_on(painter.prepare(window)) {
                        Ok(()) => residency.restart(Instant::now()),
                        Err(err) => log::warn!("Failed to prepare a hidden window: {err}"),
                    }
                }
                apply_residency(
                    &mut integration.frame.wgpu_render_state,
                    painter,
                    egui_ctx,
                    residency,
                    viewport_id,
                    any_visible_after,
                );
            }

            return Ok(if integration.should_close() {
                EventResult::CloseRequested
            } else if became_visible {
                EventResult::RepaintNext(window_id)
            } else {
                EventResult::Wait
            });
        }

        // ------------------------------------------------------------

        // Runs the update, which could call immediate viewports,
        // so make sure we hold no locks here!
        let full_output = integration.update(app.as_mut(), viewport_ui_cb.as_deref(), raw_input);
        integration.frame.prepare_to_show = false; // It is about to be painted anyway.

        // ------------------------------------------------------------

        let mut shared_mut = shared.borrow_mut();

        let SharedState {
            egui_ctx,
            viewports,
            painter,
            viewport_from_window,
            residency,
            ..
        } = &mut *shared_mut;

        // Immediate viewport rendering may have initialized the shared renderer while
        // the parent UI ran. Keep the frame's public accessor in sync before paint.
        integration.frame.wgpu_render_state = painter.render_state();

        let FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            viewport_output,
        } = full_output;

        pending_deltas.append(textures_delta);

        remove_viewports_not_in(viewports, painter, viewport_from_window, &viewport_output);

        // Synchronization between the integration layer and the painter layer
        if let Some(surface_config) = integration.frame.wgpu_surface_config {
            painter.set_surface_config(surface_config);
        }

        // A view below egui's surface shows through it, so the surface has to keep its alpha.
        // It stays that way once it is: a view that was shown is likely shown again, and each
        // switch reconfigures the surface.
        let shows_views_below = winit_integration::shows_views_below(&platform_output);
        if shows_views_below {
            painter.set_transparent(viewport_id, true);
        }

        // Otherwise a view below egui moves before the frame that cleared its new rect appears,
        // and the window background shows through the old rect.
        // Switching is cheap, so turn it off again to avoid the added latency.
        painter.set_present_with_transaction(viewport_id, shows_views_below);

        // The app's final root `Visible(..)` decides eframe's first-frame reveal. It is read
        // before painting so the cleared primer frame below reveals through the same decision.
        let reveal_first_frame = first_frame_reveal(
            viewports
                .get(&ViewportId::ROOT)
                .and_then(|root| root.app_visible),
            viewport_output
                .get(&ViewportId::ROOT)
                .map_or(&[], |output| output.commands.as_slice()),
        );

        let Some(viewport) = viewports.get_mut(&viewport_id) else {
            return Ok(EventResult::Wait);
        };

        viewport.info.events.clear(); // they should have been processed
        let paint_while_hidden = requests_paint(viewport);

        let Viewport {
            window: Some(window),
            egui_winit: Some(egui_winit),
            ..
        } = viewport
        else {
            return Ok(EventResult::Wait);
        };

        egui_winit.handle_platform_output_with_event_loop(window, event_loop, platform_output);

        let is_first_reveal = integration.is_first_frame && reveal_first_frame;
        // CLEARCPU: do not present on the first frame when the app
        // explicitly requested `Visible(false)`, e.g. for a start in the tray;
        // presenting on Wayland immediately maps the surface for one frame.
        let should_present =
            is_visible && (!integration.is_first_frame || reveal_first_frame || paint_while_hidden);

        let mut first_frame_reveal_in_progress = false;
        let vsync_secs = if should_present {
            // CLEARCPU (#16): compiling the pipelines can take a few hundred milliseconds, so
            // show the window with its background first.
            if is_first_reveal {
                let clear_color = app.clear_color(&egui_ctx.global_style().visuals);
                if painter.present_clear(viewport_id, clear_color, window) {
                    integration.post_rendering(window, reveal_first_frame);
                }
            }

            let clipped_primitives = egui_ctx.tessellate(shapes, pixels_per_point);

            let mut screenshot_commands = vec![];
            viewport.actions_requested.retain(|cmd| {
                if let ActionRequested::Screenshot(callback) = cmd {
                    screenshot_commands.push(callback.clone());
                    false
                } else {
                    true
                }
            });
            let vsync_secs = painter.paint_and_update_textures(
                viewport_id,
                pixels_per_point,
                app.clear_color(&egui_ctx.global_style().visuals),
                &clipped_primitives,
                pending_deltas,
                screenshot_commands,
                window,
            );

            for action in viewport.actions_requested.drain(..) {
                match action {
                    ActionRequested::Screenshot { .. } | ActionRequested::PaintWhileHidden => {
                        // Screenshots were handled above, and painting this frame is all that
                        // `PaintWhileHidden` asked for.
                    }
                    ActionRequested::Cut => {
                        egui_winit.egui_input_mut().events.push(egui::Event::Cut);
                    }
                    ActionRequested::Copy => {
                        egui_winit.egui_input_mut().events.push(egui::Event::Copy);
                    }
                    ActionRequested::Paste => {
                        if let Some(contents) = egui_winit.clipboard_text() {
                            let contents = contents.replace("\r\n", "\n");
                            if !contents.is_empty() {
                                egui_winit
                                    .egui_input_mut()
                                    .events
                                    .push(egui::Event::Paste(contents));
                            }
                        } else if let Some(image) = egui_winit.clipboard_image() {
                            egui_winit
                                .egui_input_mut()
                                .events
                                .push(egui::Event::PasteImage(std::sync::Arc::new(image)));
                        }
                    }
                }
            }

            first_frame_reveal_in_progress = is_first_reveal;
            if reveal_first_frame {
                integration.post_rendering(window, reveal_first_frame);
            }

            vsync_secs
        } else {
            0.0
        };

        let active_viewports_ids: ViewportIdSet = viewport_output.keys().copied().collect();

        handle_viewport_output(
            &integration.egui_ctx,
            &viewport_output,
            viewports,
            painter,
            viewport_from_window,
        );

        // Prune dead viewports:
        viewports.retain(|id, _| active_viewports_ids.contains(id));
        viewport_from_window.retain(|_, id| active_viewports_ids.contains(id));
        painter.gc_viewports(&active_viewports_ids);

        apply_residency(
            &mut integration.frame.wgpu_render_state,
            painter,
            egui_ctx,
            residency,
            viewport_id,
            any_viewport_visible(viewports) || first_frame_reveal_in_progress,
        );

        let window = viewport_from_window
            .get(&window_id)
            .and_then(|id| viewports.get(id))
            .and_then(|vp| vp.window.as_ref());

        integration.report_frame_time(frame_timer.total_time_sec() - vsync_secs); // don't count auto-save time as part of regular frame time

        let window_for_autosave = if viewport_id == ViewportId::ROOT {
            window.map(|window| window.as_ref())
        } else {
            None
        };
        integration.maybe_autosave(app.as_mut(), window_for_autosave);

        sleep_if_invisible_or_minimized(window.map(|window| window.as_ref()));

        if integration.should_close() {
            Ok(EventResult::CloseRequested)
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn on_window_event(
        &mut self,
        window_id: WindowId,
        event: &winit::event::WindowEvent,
    ) -> EventResult {
        let Self {
            integration,
            shared,
            ..
        } = self;
        let mut shared = shared.borrow_mut();

        let viewport_id = shared.viewport_from_window.get(&window_id).copied();

        // On Windows, if a window is resized by the user, it should repaint synchronously, inside the
        // event handler. If this is not done, the compositor will assume that the window does not want
        // to redraw and continue ahead.
        //
        // In eframe's case, that causes the window to rapidly flicker, as it struggles to deliver
        // new frames to the compositor in time. The flickering is technically glutin or glow's fault, but we should be responding properly
        // to resizes anyway, as doing so avoids dropping frames.
        //
        // See: https://github.com/emilk/egui/issues/903
        let mut repaint_asap = false;

        // On MacOS the asap repaint is not enough. The drawn frames must be synchronized with
        // the CoreAnimation transactions driving the window resize process.
        //
        // Thus, Painter, responsible for wgpu surfaces and their resize, has to be notified of the
        // resize lifecycle, yet winit does not provide any events for that. To work around,
        // the last resized viewport is tracked until a later event outside the live resize stream
        // is received.
        //
        // AppKit can emit `Moved` events during top/left live resize because the window origin
        // changes along with the content size. Treat those as part of live resize on macOS.
        //
        // See: https://github.com/emilk/egui/issues/903
        let event_keeps_resize_active = matches!(event, winit::event::WindowEvent::Resized(_))
            || (cfg!(target_os = "macos") && matches!(event, winit::event::WindowEvent::Moved(_)));

        if !event_keeps_resize_active
            && let Some(id) = viewport_id
            && shared.resized_viewport == viewport_id
        {
            shared.painter.on_window_resize_state_change(id, false);
            shared.resized_viewport = None;
        }

        match event {
            winit::event::WindowEvent::Focused(focused) => {
                let focused = if cfg!(target_os = "macos")
                    && let Some(viewport_id) = viewport_id
                    && let Some(viewport) = shared.viewports.get(&viewport_id)
                    && let Some(window) = &viewport.window
                {
                    // TODO(emilk): remove this work-around once we update winit
                    // https://github.com/rust-windowing/winit/issues/4371
                    // https://github.com/emilk/egui/issues/7588
                    window.has_focus()
                } else {
                    *focused
                };

                shared.focused_viewport = focused.then_some(viewport_id).flatten();
            }

            // The reply to `Frame::request_activation_token`. Hold it for the app
            // to take, and repaint: a token is short-lived and single-use, so an
            // idle app must not have to wait for an unrelated event to notice it.
            winit::event::WindowEvent::ActivationTokenDone { token, .. } => {
                integration.frame.activation_token = Some(token.clone().into_raw());
                if let Some(viewport_id) = viewport_id {
                    integration.egui_ctx.request_repaint_of(viewport_id);
                } else {
                    integration.egui_ctx.request_repaint();
                }
            }

            winit::event::WindowEvent::Resized(physical_size) => {
                // The event can be stale: winit buffers events emitted while we create and set up
                // the window (e.g. maximize it), so it can arrive after the window has changed size again.
                let physical_size = viewport_id
                    .and_then(|id| shared.viewports.get(&id))
                    .and_then(|viewport| viewport.window.as_ref())
                    .map_or(*physical_size, |window| {
                        egui_wgpu::winit::surface_size(window)
                    });

                // A zero-sized Resized event is the Windows minimize signal. Request an
                // immediate pass even when egui does not, so hidden GPU state is released.
                repaint_asap = true;
                // Resize with 0 width and height is used by winit to signal a minimize event on Windows.
                // See: https://github.com/rust-windowing/winit/issues/208
                // This solves an issue where the app would panic when minimizing on Windows.
                if let Some(id) = viewport_id
                    && let (Some(width), Some(height)) = (
                        NonZeroU32::new(physical_size.width),
                        NonZeroU32::new(physical_size.height),
                    )
                {
                    if shared.resized_viewport != viewport_id {
                        shared.resized_viewport = viewport_id;
                        shared.painter.on_window_resize_state_change(id, true);
                    }
                    shared.painter.on_window_resized(id, width, height);
                    repaint_asap = true;
                }
            }

            winit::event::WindowEvent::Occluded(is_occluded) => {
                if let Some(viewport_id) = viewport_id
                    && let Some(viewport) = shared.viewports.get_mut(&viewport_id)
                {
                    let changed = viewport.info.occluded != Some(*is_occluded);
                    viewport.info.occluded = Some(*is_occluded);
                    repaint_asap |= changed;
                }
            }

            winit::event::WindowEvent::CloseRequested => {
                if viewport_id == Some(ViewportId::ROOT) && integration.should_close() {
                    log::debug!(
                        "Received WindowEvent::CloseRequested for main viewport - shutting down."
                    );
                    return EventResult::CloseRequested;
                }

                log::debug!("Received WindowEvent::CloseRequested for viewport {viewport_id:?}");

                if let Some(viewport_id) = viewport_id
                    && let Some(viewport) = shared.viewports.get_mut(&viewport_id)
                {
                    // Tell viewport it should close:
                    viewport.info.events.push(egui::ViewportEvent::Close);

                    // We may need to repaint both us and our parent to close the window,
                    // and perhaps twice (once to notice the close-event, once again to enforce it).
                    // `request_repaint_of` does a double-repaint though:
                    integration.egui_ctx.request_repaint_of(viewport_id);
                    integration.egui_ctx.request_repaint_of(viewport.ids.parent);
                }
            }

            _ => {}
        }

        let event_response = viewport_id
            .and_then(|viewport_id| {
                let viewport = shared.viewports.get_mut(&viewport_id)?;
                Some(integration.on_window_event(
                    viewport.window.as_deref()?,
                    viewport.egui_winit.as_mut()?,
                    event,
                ))
            })
            .unwrap_or_default();

        if integration.should_close() {
            EventResult::CloseRequested
        } else if event_response.repaint || repaint_asap {
            if repaint_asap {
                EventResult::RepaintNow(window_id)
            } else {
                EventResult::RepaintNext(window_id)
            }
        } else {
            EventResult::Wait
        }
    }
}

impl Viewport {
    /// Forward raw mouse motion to egui.
    ///
    /// Returns the window to repaint if the event was used.
    fn on_mouse_motion(&mut self, delta: (f64, f64)) -> Option<winit::window::WindowId> {
        let window = self.window.as_ref()?;
        let egui_winit = self.egui_winit.as_mut()?;
        egui_winit.on_mouse_motion(delta).then(|| window.id())
    }

    /// Apply the commands, or defer them until we have a window.
    fn process_commands(
        &mut self,
        egui_ctx: &egui::Context,
        mut commands: Vec<egui::ViewportCommand>,
    ) {
        self.deferred_commands.append(&mut commands);
        for command in &self.deferred_commands {
            if let egui::ViewportCommand::Visible(visible) = command {
                self.app_visible = Some(*visible);
            }
        }

        if let Some(window) = self.window.as_ref() {
            egui_winit::process_viewport_commands(
                egui_ctx,
                &mut self.info,
                core::mem::take(&mut self.deferred_commands),
                window,
                &mut self.actions_requested,
            );
        }
    }

    /// Create winit window, if needed.
    fn initialize_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        egui_ctx: &egui::Context,
        windows_id: &mut HashMap<WindowId, ViewportId>,
        painter: &egui_wgpu::winit::Painter,
        clipboard_shortcuts: bool,
    ) {
        if self.window.is_some() {
            return; // we already have one
        }

        profiling::function_scope!();

        let viewport_id = self.ids.this;

        match egui_winit::create_window(egui_ctx, event_loop, &self.builder) {
            Ok(window) => {
                windows_id.insert(window.id(), viewport_id);

                let window = Arc::new(window);

                let mut egui_winit = egui_winit::State::new(
                    egui_ctx.clone(),
                    viewport_id,
                    event_loop,
                    Some(window.scale_factor() as f32),
                    event_loop.system_theme(),
                    painter.max_texture_side(),
                );
                egui_winit.set_clipboard_shortcuts(clipboard_shortcuts);
                self.egui_winit = Some(egui_winit);

                egui_winit::update_viewport_info(&mut self.info, egui_ctx, &window, true);
                self.window = Some(window);
            }
            Err(err) => {
                log::error!("Failed to create window: {err}");
            }
        }
    }
}

fn create_window(
    egui_ctx: &egui::Context,
    event_loop: &ActiveEventLoop,
    storage: Option<&dyn Storage>,
    native_options: &mut NativeOptions,
) -> Result<(Window, ViewportBuilder), winit::error::OsError> {
    profiling::function_scope!();

    let mut window_settings = epi_integration::load_window_settings(storage);
    let viewport_builder = epi_integration::viewport_builder(
        egui_ctx.zoom_factor(),
        event_loop,
        native_options,
        &mut window_settings,
    )
    .with_visible(false); // Start hidden until we render the first frame to fix white flash on startup (https://github.com/emilk/egui/pull/3631)

    // CLEARCPU: only a DX12-only visual configuration guarantees DirectComposition.
    let create = egui_winit::create_window;
    #[cfg(windows)]
    let create = if viewport_builder.transparent == Some(true)
        && let egui_wgpu::WgpuSetup::CreateNew(setup) = &native_options.wgpu_options.wgpu_setup
        && setup.instance_descriptor.backends == crate::wgpu::Backends::DX12
        && setup
            .instance_descriptor
            .backend_options
            .dx12
            .presentation_system
            == crate::wgpu::Dx12SwapchainKind::DxgiFromVisual
    {
        epi_integration::composition_window
    } else {
        create
    };
    let window = create(egui_ctx, event_loop, &viewport_builder)?;
    epi_integration::apply_window_settings(&window, window_settings);
    Ok((window, viewport_builder))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameVisibility {
    /// Whether this viewport's own surface should be painted.
    paint_self: bool,
    /// Whether this viewport's UI must run to reach a visible descendant.
    run_ui: bool,
}

impl FrameVisibility {
    fn new(paint_self: bool, descendant_visible: bool) -> Self {
        Self {
            paint_self,
            run_ui: paint_self || descendant_visible,
        }
    }
}

fn effective_viewport_visible(
    info_visible: Option<bool>,
    app_visible: Option<bool>,
    native_window_visible: Option<bool>,
    first_frame_reveal: bool,
) -> bool {
    !matches!(app_visible, Some(false))
        && info_visible.unwrap_or(true)
        && (first_frame_reveal || native_window_visible != Some(false))
}

fn viewport_is_visible(viewport: &Viewport, first_frame_reveal: bool) -> bool {
    let Some(window) = &viewport.window else {
        return false;
    };
    effective_viewport_visible(
        viewport.info.visible(),
        viewport.app_visible,
        window.is_visible(),
        first_frame_reveal,
    )
}

/// Has something asked for this viewport to be painted even while it is hidden?
fn requests_paint(viewport: &Viewport) -> bool {
    viewport
        .actions_requested
        .iter()
        .any(ActionRequested::wants_paint)
}

/// Visible, or painted anyway because of [`requests_paint`].
fn viewport_wants_paint(viewport: &Viewport, first_frame_reveal: bool) -> bool {
    viewport_is_visible(viewport, first_frame_reveal)
        || (viewport.window.is_some() && requests_paint(viewport))
}

fn is_visible_descendant_with(
    viewports: &Viewports,
    viewport_id: ViewportId,
    is_visible: &impl Fn(&Viewport) -> bool,
) -> bool {
    viewports.values().any(|child| {
        child.ids.parent == viewport_id
            && child.ids.this != viewport_id
            && (is_visible(child)
                || is_visible_descendant_with(viewports, child.ids.this, is_visible))
    })
}

fn any_viewport_visible(viewports: &Viewports) -> bool {
    viewports
        .values()
        .any(|viewport| viewport_is_visible(viewport, false))
}

fn visible_viewport_with_window(viewports: &Viewports) -> Option<(ViewportId, Arc<Window>)> {
    viewports.values().find_map(|viewport| {
        if !viewport_is_visible(viewport, false) {
            return None;
        }
        viewport
            .window
            .as_ref()
            .map(|window| (viewport.ids.this, Arc::clone(window)))
    })
}

/// Should the first painted frame reveal the root window?
///
/// Not if the app hid it, in an earlier frame (`app_visible`) or in this one (`commands`).
fn first_frame_reveal(app_visible: Option<bool>, commands: &[egui::ViewportCommand]) -> bool {
    let mut reveal = app_visible != Some(false);
    for command in commands {
        if let egui::ViewportCommand::Visible(visible) = command {
            reveal = *visible;
        }
    }
    reveal
}

fn initial_app_visibility(viewport_id: ViewportId, builder_visible: Option<bool>) -> Option<bool> {
    if viewport_id == ViewportId::ROOT {
        // eframe deliberately starts the root hidden so its first painted frame can
        // reveal without a white flash; that implementation detail is not an app request.
        None
    } else {
        builder_visible
    }
}

/// Keep, pause or release the painter's resident GPU objects, and mirror the decision in the
/// frame's render state.
///
/// `frame_render_state` must not keep the device alive while nothing paints (see
/// `FORK.md` #16), so it follows the decision. While the grace runs, the event that
/// ends it is a repaint request, so a hidden window sleeps until then instead of polling.
fn apply_residency(
    frame_render_state: &mut Option<egui_wgpu::RenderState>,
    painter: &mut egui_wgpu::winit::Painter,
    egui_ctx: &egui::Context,
    residency: &mut ResidencyTimer,
    viewport_id: ViewportId,
    visible: bool,
) {
    let now = Instant::now();
    let was_suspended = residency.is_suspended();
    let action = residency.observe(now, visible);

    match action {
        ResidencyAction::Keep => *frame_render_state = painter.render_state(),
        ResidencyAction::Pause => {
            log::debug!("Released the {viewport_id:?} surfaces, keeping the device resident");
            *frame_render_state = None;
            painter.pause();
            egui_ctx.request_repaint_after_for(residency.remaining_grace(now), viewport_id);
        }
        ResidencyAction::KeepResident => {
            *frame_render_state = None;
            egui_ctx.request_repaint_after_for(residency.remaining_grace(now), viewport_id);
        }
        ResidencyAction::Suspend => {
            // A window past the grace resolves to this on every frame it runs, and releasing
            // a released device is a no-op, so only the transition is worth a line.
            if !was_suspended {
                log::debug!("Released the resident GPU state of {viewport_id:?} after the grace");
            }
            *frame_render_state = None;
            painter.suspend();
        }
    }
}

fn render_immediate_viewport(
    beginning: Instant,
    shared: &RefCell<SharedState>,
    immediate_viewport: ImmediateViewport<'_>,
) {
    profiling::function_scope!();

    let ImmediateViewport {
        ids,
        builder,
        mut viewport_ui_cb,
    } = immediate_viewport;

    let (input, paint_self) = {
        let SharedState {
            egui_ctx,
            viewports,
            painter,
            viewport_from_window,
            clipboard_shortcuts,
            ..
        } = &mut *shared.borrow_mut();

        let viewport = initialize_or_update_viewport(
            viewports,
            ids,
            ViewportClass::Immediate,
            builder,
            None,
            painter,
        );
        if viewport.window.is_none() {
            event_loop_context::with_current_event_loop(|event_loop| {
                viewport.initialize_window(
                    event_loop,
                    egui_ctx,
                    viewport_from_window,
                    painter,
                    *clipboard_shortcuts,
                );
            });
        }

        let visibility = {
            let Some(viewport) = viewports.get(&ids.this) else {
                return;
            };
            let paint_self = viewport_wants_paint(viewport, false);
            let descendant_visible = is_visible_descendant_with(viewports, ids.this, &|viewport| {
                viewport_wants_paint(viewport, false)
            });
            FrameVisibility::new(paint_self, descendant_visible)
        };
        if !visibility.run_ui {
            return;
        }

        let mut input = {
            let Some(viewport) = viewports.get_mut(&ids.this) else {
                return;
            };
            let (Some(window), Some(egui_winit)) = (&viewport.window, viewport.egui_winit.as_mut())
            else {
                return;
            };
            egui_winit::update_viewport_info(&mut viewport.info, egui_ctx, window, false);
            egui_winit.take_egui_input(window)
        };

        input.viewports = viewports
            .iter()
            .map(|(id, viewport)| (*id, viewport.info.clone()))
            .collect();
        input.time = Some(beginning.elapsed().as_secs_f64());
        (input, visibility.paint_self)
    };

    let egui_ctx = shared.borrow().egui_ctx.clone();

    // ------------------------------------------

    // Run the user code, which could re-entrantly call this function again (!).
    // Make sure no locks are held during this call.
    let egui::FullOutput {
        platform_output,
        textures_delta,
        shapes,
        pixels_per_point,
        viewport_output,
    } = egui_ctx.run_ui(input, |ui| {
        viewport_ui_cb(ui);
    });

    // ------------------------------------------

    let mut shared_mut = shared.borrow_mut();
    let SharedState {
        viewports,
        painter,
        viewport_from_window,
        ..
    } = &mut *shared_mut;

    let Some(viewport) = viewports.get_mut(&ids.this) else {
        warn!("Viewport disappeared unexpectedly!");
        return;
    };
    viewport.pending_delta.append(textures_delta);

    viewport.info.events.clear(); // they should have been processed
    let (Some(egui_winit), Some(window)) = (&mut viewport.egui_winit, &viewport.window) else {
        return;
    };

    if paint_self {
        {
            profiling::scope!("set_window");
            if let Err(err) =
                pollster::block_on(painter.set_window(ids.this, Some(Arc::clone(window))))
            {
                log::error!(
                    "when rendering viewport_id={:?}, set_window Error {err}",
                    ids.this
                );
            }
        }

        let clipped_primitives = egui_ctx.tessellate(shapes, pixels_per_point);

        let mut screenshot_commands = vec![];
        viewport.actions_requested.retain(|cmd| {
            if let ActionRequested::Screenshot(callback) = cmd {
                screenshot_commands.push(callback.clone());
                false
            } else {
                true
            }
        });
        painter.paint_and_update_textures(
            ids.this,
            pixels_per_point,
            [0.0, 0.0, 0.0, 0.0],
            &clipped_primitives,
            &mut viewport.pending_delta,
            screenshot_commands,
            window,
        );
    }

    egui_winit.handle_platform_output(window, platform_output);

    handle_viewport_output(
        &egui_ctx,
        &viewport_output,
        viewports,
        painter,
        viewport_from_window,
    );
}

pub(crate) fn remove_viewports_not_in(
    viewports: &mut Viewports,
    painter: &mut egui_wgpu::winit::Painter,
    viewport_from_window: &mut HashMap<WindowId, ViewportId>,
    viewport_output: &OrderedViewportIdMap<ViewportOutput>,
) {
    let active_viewports_ids: ViewportIdSet = viewport_output.keys().copied().collect();

    // Prune dead viewports:
    viewports.retain(|id, _| active_viewports_ids.contains(id));
    viewport_from_window.retain(|_, id| active_viewports_ids.contains(id));
    painter.gc_viewports(&active_viewports_ids);
}

/// Add new viewports, and update existing ones:
fn handle_viewport_output(
    egui_ctx: &egui::Context,
    viewport_output: &OrderedViewportIdMap<ViewportOutput>,
    viewports: &mut Viewports,
    painter: &mut egui_wgpu::winit::Painter,
    viewport_from_window: &mut HashMap<WindowId, ViewportId>,
) {
    for (
        viewport_id,
        ViewportOutput {
            parent,
            class,
            builder,
            viewport_ui_cb,
            commands,
            repaint_delay: _, // ignored - we listened to the repaint callback instead
        },
    ) in viewport_output.clone()
    {
        let ids = ViewportIdPair::from_self_and_parent(viewport_id, parent);

        let viewport =
            initialize_or_update_viewport(viewports, ids, class, builder, viewport_ui_cb, painter);

        let old_inner_size = viewport.window.as_ref().map(|window| window.inner_size());

        viewport.process_commands(egui_ctx, commands);

        // For Wayland : https://github.com/emilk/egui/issues/4196
        if cfg!(target_os = "linux")
            && let Some(window) = viewport.window.as_ref()
            && let Some(old_inner_size) = old_inner_size
        {
            let new_inner_size = window.inner_size();
            if new_inner_size != old_inner_size
                && let (Some(width), Some(height)) = (
                    NonZeroU32::new(new_inner_size.width),
                    NonZeroU32::new(new_inner_size.height),
                )
            {
                painter.on_window_resized(viewport_id, width, height);
            }
        }
    }

    remove_viewports_not_in(viewports, painter, viewport_from_window, viewport_output);
}

fn initialize_or_update_viewport<'a>(
    viewports: &'a mut Viewports,
    ids: ViewportIdPair,
    class: ViewportClass,
    mut builder: ViewportBuilder,
    viewport_ui_cb: Option<Arc<dyn Fn(&mut egui::Ui) + Send + Sync>>,
    painter: &mut egui_wgpu::winit::Painter,
) -> &'a mut Viewport {
    use std::collections::btree_map::Entry;

    profiling::function_scope!();

    if builder.icon.is_none() {
        // Inherit icon from parent
        builder.icon = viewports
            .get_mut(&ids.parent)
            .and_then(|vp| vp.builder.icon.clone());
    }

    let root_transparent = viewports
        .get(&ViewportId::ROOT)
        .and_then(|viewport| viewport.builder.transparent);

    match viewports.entry(ids.this) {
        Entry::Vacant(entry) => {
            // New viewport:
            if ids.this != ViewportId::ROOT && builder.transparent.is_none() {
                // Child viewports inherit the root setting unless they explicitly override it.
                builder.transparent = root_transparent;
            }
            log::debug!("Creating new viewport {:?} ({:?})", ids.this, builder.title);
            let app_visible = initial_app_visibility(ids.this, builder.visible);
            entry.insert(Viewport {
                ids,
                class,
                builder,
                deferred_commands: vec![],
                info: Default::default(),
                actions_requested: Vec::new(),
                viewport_ui_cb,
                window: None,
                app_visible,
                egui_winit: None,
                pending_delta: Default::default(),
            })
        }

        Entry::Occupied(mut entry) => {
            // Patch an existing viewport:
            let viewport = entry.get_mut();

            viewport.class = class;
            viewport.ids.parent = ids.parent;
            viewport.viewport_ui_cb = viewport_ui_cb;

            let (mut delta_commands, recreate) = viewport.builder.patch(builder);

            if recreate {
                log::debug!(
                    "Recreating window for viewport {:?} ({:?})",
                    ids.this,
                    viewport.builder.title
                );
                viewport.window = None;
                viewport.egui_winit = None;
                if let Err(err) = pollster::block_on(painter.set_window(viewport.ids.this, None)) {
                    log::error!(
                        "when rendering viewport_id={:?}, set_window Error {err}",
                        viewport.ids.this
                    );
                }
            }

            viewport.deferred_commands.append(&mut delta_commands);

            entry.into_mut()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_viewport(id: ViewportId, parent: ViewportId) -> Viewport {
        Viewport {
            ids: ViewportIdPair::from_self_and_parent(id, parent),
            class: if id == ViewportId::ROOT {
                ViewportClass::Root
            } else {
                ViewportClass::Immediate
            },
            builder: Default::default(),
            deferred_commands: Vec::new(),
            info: Default::default(),
            actions_requested: Vec::new(),
            pending_delta: Default::default(),
            viewport_ui_cb: None,
            window: None,
            app_visible: None,
            egui_winit: None,
        }
    }

    #[test]
    fn hidden_root_runs_ui_for_visible_descendant_without_painting_root() {
        let child = ViewportId::from_hash_of("visible-child");
        let grandchild = ViewportId::from_hash_of("hidden-grandchild");
        let mut viewports = Viewports::default();
        viewports.insert(
            ViewportId::ROOT,
            test_viewport(ViewportId::ROOT, ViewportId::ROOT),
        );
        viewports.insert(child, test_viewport(child, ViewportId::ROOT));
        viewports.insert(grandchild, test_viewport(grandchild, child));

        let descendant_visible =
            is_visible_descendant_with(&viewports, ViewportId::ROOT, &|viewport| {
                viewport.ids.this == child
            });
        let visibility = FrameVisibility::new(false, descendant_visible);

        assert!(visibility.run_ui);
        assert!(!visibility.paint_self);
        assert!(is_visible_descendant_with(
            &viewports,
            ViewportId::ROOT,
            &|viewport| viewport.ids.this == grandchild,
        ));
        let no_visible_descendant =
            is_visible_descendant_with(&viewports, ViewportId::ROOT, &|_: &Viewport| false);
        assert!(!no_visible_descendant);
        assert!(!FrameVisibility::new(false, no_visible_descendant).run_ui);
    }

    #[test]
    fn visibility_honours_occlusion_hide_and_first_frame_reveal() {
        assert!(!effective_viewport_visible(
            Some(false),
            None,
            Some(true),
            true
        ));
        assert!(!effective_viewport_visible(
            Some(true),
            Some(false),
            Some(true),
            false
        ));
        assert!(!effective_viewport_visible(
            Some(true),
            Some(false),
            Some(true),
            true
        ));
        assert!(!effective_viewport_visible(
            Some(true),
            None,
            Some(false),
            false
        ));
        assert!(effective_viewport_visible(
            Some(true),
            None,
            Some(false),
            true
        ));
        assert!(effective_viewport_visible(None, Some(true), None, false));
        assert!(!effective_viewport_visible(None, Some(false), None, false));
    }

    #[test]
    fn minimized_and_occluded_windows_are_not_paintable() {
        // `apply_residency` takes a single `visible` flag, so this fold - what
        // `ViewportInfo::visible()` reports, the app's own visibility command and the native
        // window - is what decides it. A minimized or occluded window must stay unpaintable
        // even when the app and the native window both say it is shown. The native window is
        // the one input a unit test cannot build, so it is supplied here as `Some(true)`.
        let minimized = egui::ViewportInfo {
            minimized: Some(true),
            ..Default::default()
        };
        let occluded = egui::ViewportInfo {
            occluded: Some(true),
            ..Default::default()
        };
        let shown = egui::ViewportInfo {
            minimized: Some(false),
            occluded: Some(false),
            ..Default::default()
        };

        assert!(!effective_viewport_visible(
            minimized.visible(),
            None,
            Some(true),
            true
        ));
        assert!(!effective_viewport_visible(
            occluded.visible(),
            None,
            Some(true),
            true
        ));
        assert!(effective_viewport_visible(
            shown.visible(),
            None,
            Some(true),
            false
        ));

        // A viewport without a window cannot paint, whatever its info claims.
        let mut viewport = test_viewport(ViewportId::ROOT, ViewportId::ROOT);
        viewport.info = minimized;
        assert!(!viewport_is_visible(&viewport, false));
        assert!(!viewport_is_visible(&viewport, true));
        viewport.info = shown;
        assert!(!viewport_is_visible(&viewport, true));
    }

    #[test]
    fn last_first_frame_visibility_command_wins() {
        use egui::ViewportCommand::{Close, Visible};

        assert!(first_frame_reveal(None, &[]));
        assert!(!first_frame_reveal(Some(false), &[]));
        assert!(first_frame_reveal(Some(false), &[Visible(true)]));
        assert!(!first_frame_reveal(None, &[Visible(false)]));
        assert!(first_frame_reveal(None, &[Visible(false), Visible(true)]));
        assert!(!first_frame_reveal(
            None,
            &[Visible(true), Close, Visible(false)]
        ));
    }

    #[test]
    fn root_builder_visibility_is_not_treated_as_an_app_hide() {
        let child = ViewportId::from_hash_of("builder-visible-child");

        assert_eq!(initial_app_visibility(ViewportId::ROOT, Some(false)), None);
        assert_eq!(initial_app_visibility(child, Some(false)), Some(false));
        assert_eq!(initial_app_visibility(child, Some(true)), Some(true));
    }

    #[test]
    fn deferred_visibility_commands_update_app_visibility() {
        use egui::ViewportCommand::Visible;

        let child = ViewportId::from_hash_of("deferred-visible-child");
        let mut viewport = test_viewport(child, ViewportId::ROOT);
        viewport.deferred_commands.push(Visible(false));

        viewport.process_commands(&egui::Context::default(), vec![Visible(true)]);
        assert_eq!(viewport.app_visible, Some(true));

        viewport.process_commands(&egui::Context::default(), vec![Visible(false)]);
        assert_eq!(viewport.app_visible, Some(false));
    }
}
