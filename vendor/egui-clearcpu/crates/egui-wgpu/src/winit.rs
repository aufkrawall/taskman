#![expect(clippy::missing_errors_doc)]
#![expect(clippy::unwrap_used)] // TODO(emilk): avoid unwraps
#![expect(unsafe_code)]

use crate::{RenderState, SurfaceConfig, SurfaceErrorAction, WgpuConfiguration, renderer};
use crate::{RendererOptions, capture::CaptureState, texture_snapshots::TextureSnapshots};
use core::num::NonZeroU32;
use egui::{Context, ViewportId, ViewportIdMap, ViewportIdSet};
use std::sync::Arc;

cfg_select! {
    all(target_os = "windows", feature = "windows-present-above-child-windows") => {
        mod topmost_visual;
        use topmost_visual::TopmostVisual;
    }
    _ => {
        // CLEARCPU: feature-minimal DX12 builds use wgpu's own composition visual.
        // Keep the placeholder inhabited so shared surface creation compiles cleanly.
        struct TopmostVisual;
    }
}

struct SurfaceState {
    surface: wgpu::Surface<'static>,

    /// The visual that [`Self::surface`] presents into, with
    /// `WgpuConfiguration::present_above_child_windows`.
    ///
    /// Declared after [`Self::surface`], so that it is dropped after it.
    topmost_visual: Option<TopmostVisual>,

    transparent: bool,
    alpha_mode: wgpu::CompositeAlphaMode,
    width: u32,
    height: u32,
    resizing: bool,

    /// See [`Painter::set_present_with_transaction`].
    present_with_transaction: bool,

    needs_reconfigure: bool,
    needs_recreate: bool,
}

impl SurfaceState {
    /// Makes a Metal surface present in the current Core Animation transaction, or not.
    ///
    /// Does nothing for other surfaces.
    fn update_present_with_transaction(&self) {
        cfg_select! {
            all(target_os = "macos", feature = "macos-window-resize-jitter-fix") => {
                // Resizing is a bit tricky on macOS.
                // It requires enabling ["present_with_transaction"](https://developer.apple.com/documentation/quartzcore/cametallayer/presentswithtransaction)
                // flag to avoid jittering during the resize. Even though resize jittering on macOS
                // is common across rendering backends, the solution for wgpu/metal is known.
                //
                // See https://github.com/emilk/egui/issues/903
                // SAFETY: `as_hal::<Metal>()` returns `None` unless this surface is backed by
                // wgpu's Metal backend.
                if let Some(hal_surface) = unsafe { self.surface.as_hal::<wgpu::hal::api::Metal>() }
                {
                    hal_surface
                        .render_layer()
                        .lock()
                        .setPresentsWithTransaction(self.resizing || self.present_with_transaction);
                }
            }
            _ => {
                _ = self;
            }
        }
    }

    /// Shows the swap chain of a surface that presents above the child windows, once
    /// configuring the surface has created it.
    ///
    /// Does nothing for other surfaces.
    fn commit_topmost_visual(&self) {
        cfg_select! {
            all(target_os = "windows", feature = "windows-present-above-child-windows") => {
                if let Some(topmost_visual) = &self.topmost_visual
                    && let Err(err) = topmost_visual.commit()
                {
                    log::error!("Failed to show egui above the child windows of its window: {err}");
                }
            }
            _ => {
                _ = self;
            }
        }
    }
}

/// Waits for screenshot readbacks on its own thread, so painting never blocks on the GPU.
///
/// wgpu only runs a readback callback when something polls the device.
/// Without this thread, that only happens on the next frame's submit.
/// A hidden window may never paint that frame, so its screenshot would never arrive.
///
/// Not on wasm: there is no thread there, and the browser runs the callbacks by itself.
#[cfg(not(target_arch = "wasm32"))]
struct ReadbackWaiter {
    submissions: std::sync::mpsc::Sender<Option<wgpu::SubmissionIndex>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ReadbackWaiter {
    fn new(device: wgpu::Device) -> std::io::Result<Self> {
        let (submissions, rx) = std::sync::mpsc::channel::<Option<wgpu::SubmissionIndex>>();
        std::thread::Builder::new()
            .name("egui_wgpu_readback".to_owned())
            .spawn(move || {
                // The thread ends when the painter, and with it the sender, is dropped.
                while let Ok(submission) = rx.recv() {
                    wait_for_readback(&device, submission);
                }
            })?;
        Ok(Self { submissions })
    }
}

/// Blocks until the GPU is done with `submission`, and runs its readback callbacks.
#[cfg(not(target_arch = "wasm32"))]
fn wait_for_readback(device: &wgpu::Device, submission: Option<wgpu::SubmissionIndex>) {
    profiling::function_scope!();
    if let Err(err) = device.poll(wgpu::PollType::Wait {
        submission_index: submission,
        timeout: None,
    }) {
        log::warn!("Failed to wait for the screenshot readback: {err}");
    }
}

/// Everything you need to paint egui with [`wgpu`] on [`winit`].
///
/// Alternatively you can use [`crate::Renderer`] directly.
///
/// NOTE: all egui viewports share the same painter.
pub struct Painter {
    context: Context,
    config: WgpuConfiguration,
    options: RendererOptions,
    support_transparent_backbuffer: bool,
    screen_capture_state: Option<CaptureState>,

    /// Started on the first screenshot.
    #[cfg(not(target_arch = "wasm32"))]
    readback_waiter: Option<ReadbackWaiter>,

    instance: wgpu::Instance,
    render_state: Option<RenderState>,
    /// The adapter [`Self::suspend`] released the device of, kept so the next
    /// [`Self::set_window`] re-opens it instead of enumerating every adapter again.
    ///
    /// Only the selected adapter, never the enumerated list: on D3D12 each listed adapter
    /// holds an open device, so keeping the list would keep WARP and every other GPU open
    /// for the whole time the window is hidden.
    retained_adapter: Option<wgpu::Adapter>,
    texture_snapshots: TextureSnapshots,
    max_texture_side: Option<usize>,

    // Per viewport/window:
    depth_texture_view: ViewportIdMap<wgpu::TextureView>,
    msaa_texture_view: ViewportIdMap<wgpu::TextureView>,
    surfaces: ViewportIdMap<SurfaceState>,

    /// The size of each surface that [`Self::pause`] or [`Self::suspend`] released.
    ///
    /// A minimized window reports no size on Windows, but it can still be screenshotted.
    released_sizes: ViewportIdMap<winit::dpi::PhysicalSize<u32>>,
}

// Compile-time check that `Painter` is `Send + Sync`.
// The Windows-only `TopmostVisual` can easily break this, so check it on Windows too.
#[cfg(not(target_arch = "wasm32"))]
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Painter>();
};

impl Painter {
    /// Manages [`wgpu`] state, including surface state, required to render egui.
    ///
    /// Only the [`wgpu::Instance`] is initialized here. Device selection and the initialization
    /// of render + surface state is deferred until the painter is given its first window target
    /// via [`set_window()`](Self::set_window). (Ensuring that a device that's compatible with the
    /// native window is chosen)
    ///
    /// Before calling [`paint_and_update_textures()`](Self::paint_and_update_textures) a
    /// [`wgpu::Surface`] must be initialized (and corresponding render state) by calling
    /// [`set_window()`](Self::set_window) once you have
    /// a [`winit::window::Window`] with a valid `.raw_window_handle()`
    /// associated.
    pub async fn new(
        context: Context,
        config: WgpuConfiguration,
        support_transparent_backbuffer: bool,
        options: RendererOptions,
    ) -> Self {
        let instance = config.wgpu_setup.new_instance().await;

        Self {
            context,
            config,
            options,
            support_transparent_backbuffer,
            screen_capture_state: None,
            #[cfg(not(target_arch = "wasm32"))]
            readback_waiter: None,

            instance,
            render_state: None,
            retained_adapter: None,
            texture_snapshots: Default::default(),
            max_texture_side: None,

            depth_texture_view: Default::default(),
            surfaces: Default::default(),
            msaa_texture_view: Default::default(),
            released_sizes: Default::default(),
        }
    }

    /// Get the [`RenderState`].
    ///
    /// Will return [`None`] if the render state has not been initialized yet.
    pub fn render_state(&self) -> Option<RenderState> {
        self.render_state.clone()
    }

    /// The surface configuration (present mode, frame latency) the surfaces are configured with.
    pub fn surface_config(&self) -> SurfaceConfig {
        self.config.surface
    }

    /// Change the surface configuration (present mode, frame latency) at runtime.
    ///
    /// All surfaces are reconfigured before the next paint.
    ///
    /// This is cheap to call every frame.
    pub fn set_surface_config(&mut self, surface_config: SurfaceConfig) {
        if self.config.surface == surface_config {
            return;
        }

        self.config.surface = surface_config;

        #[expect(clippy::iter_over_hash_type)]
        for surface in self.surfaces.values_mut() {
            surface.needs_reconfigure = true;
        }
    }

    /// CLEARCPU: whether this viewport actually presents premultiplied alpha.
    pub fn has_premultiplied_surface(&self, viewport: ViewportId) -> bool {
        self.surfaces
            .get(&viewport)
            .is_some_and(|s| s.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied)
    }

    /// Makes the surface of `viewport_id` keep its alpha, or makes it opaque again.
    ///
    /// A surface that keeps its alpha shows what is behind it where egui paints nothing or
    /// clears it. That is the window's background, or a view below egui's surface,
    /// e.g. an [`egui::EmbeddedView`] with [`egui::EmbeddedViewPlacement::Below`].
    ///
    /// Each surface starts out with the `support_transparent_backbuffer` passed to [`Self::new`].
    /// A surface that presents above the child windows always keeps its alpha, see
    /// `WgpuConfiguration::present_above_child_windows`.
    /// Call this after [`Self::set_window`] for the viewport, since it does nothing for a
    /// viewport that has no surface yet.
    ///
    /// The surface is reconfigured before the next paint.
    ///
    /// This is cheap to call every frame.
    pub fn set_transparent(&mut self, viewport_id: ViewportId, transparent: bool) {
        let Some(render_state) = &self.render_state else {
            return;
        };
        let Some(surface) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        // The child windows only show through a surface with alpha.
        // DX12 can't change the alpha mode later anyway.
        let transparent = transparent || surface.topmost_visual.is_some();
        if surface.transparent == transparent {
            return;
        }

        surface.transparent = transparent;
        surface.alpha_mode = Self::alpha_mode(&surface.surface, render_state, transparent);
        surface.needs_reconfigure = true;
    }

    /// Presents the frames of `viewport_id` together with the changes to the native views of
    /// its window, or stops doing so.
    ///
    /// Use this when a native view must move in step with what egui paints, e.g. an
    /// [`egui::EmbeddedView`]. Otherwise the frame can appear after the view has moved.
    ///
    /// On macOS with Metal, this sets
    /// [`presentsWithTransaction`](https://developer.apple.com/documentation/quartzcore/cametallayer/presentswithtransaction),
    /// and requires the `macos-window-resize-jitter-fix` feature. It adds a frame of latency.
    /// It does nothing on other platforms.
    ///
    /// Call this after [`Self::set_window`] for the viewport, since it does nothing for a
    /// viewport that has no surface yet.
    ///
    /// The surface is reconfigured before the next paint.
    ///
    /// This is cheap to call every frame.
    pub fn set_present_with_transaction(
        &mut self,
        viewport_id: ViewportId,
        present_with_transaction: bool,
    ) {
        let Some(surface) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        if surface.present_with_transaction == present_with_transaction {
            return;
        }

        surface.present_with_transaction = present_with_transaction;
        surface.update_present_with_transaction();
        surface.needs_reconfigure = true;
    }

    /// The alpha mode for `surface`. If `transparent`, it is one that keeps the alpha, if the
    /// surface supports one.
    fn alpha_mode(
        surface: &wgpu::Surface<'static>,
        render_state: &RenderState,
        transparent: bool,
    ) -> wgpu::CompositeAlphaMode {
        if !transparent {
            return wgpu::CompositeAlphaMode::Auto;
        }
        let supported_alpha_modes = surface.get_capabilities(&render_state.adapter).alpha_modes;
        // Prefer pre multiplied over post multiplied!
        if supported_alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if supported_alpha_modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
            wgpu::CompositeAlphaMode::PostMultiplied
        } else {
            log::warn!(
                "A transparent surface was requested, but the active wgpu surface does not support a `CompositeAlphaMode` with transparency."
            );
            wgpu::CompositeAlphaMode::Auto
        }
    }

    fn configure_surface(
        surface_state: &SurfaceState,
        render_state: &RenderState,
        config: &SurfaceConfig,
    ) {
        profiling::function_scope!();

        let SurfaceConfig {
            present_mode,
            desired_maximum_frame_latency,
        } = *config;

        // Transaction presentation can hold a drawable until the transaction commits. Keep the
        // configured low-latency path normally, but use three Metal drawables while presenting
        // with a transaction. Otherwise the frame rate drops to a fraction.
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        let desired_maximum_frame_latency =
            if surface_state.resizing || surface_state.present_with_transaction {
                Some(desired_maximum_frame_latency.unwrap_or(2).max(2))
            } else {
                desired_maximum_frame_latency
            };

        let width = surface_state.width;
        let height = surface_state.height;
        if width == 0 || height == 0 {
            return;
        }

        let Some(default_config) =
            surface_state
                .surface
                .get_default_config(&render_state.adapter, width, height)
        else {
            log::warn!(
                "The surface isn't supported by this adapter or has invalid size ({width}x{height})"
            );
            return;
        };

        let mut surf_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: render_state.target_format,
            present_mode,
            alpha_mode: surface_state.alpha_mode,
            view_formats: vec![render_state.target_format],
            ..default_config
        };

        if let Some(desired_maximum_frame_latency) = desired_maximum_frame_latency {
            surf_config.desired_maximum_frame_latency = desired_maximum_frame_latency;
        }

        surface_state
            .surface
            .configure(&render_state.device, &surf_config);
        surface_state.commit_topmost_visual();
    }

    /// Drop the existing [`wgpu::Surface`] for `viewport_id` and create a fresh one for the
    /// given window via [`wgpu::Instance::create_surface`], then configure it.
    ///
    /// Used to recover from [`wgpu::CurrentSurfaceTexture::Lost`], where reconfiguring the
    /// existing surface object cannot recover.
    ///
    /// On an error the viewport has no surface, and [`Self::set_window`] will try again.
    fn recreate_surface(
        &mut self,
        viewport_id: ViewportId,
        window: &Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::function_scope!();

        let Some(old_state) = self.surfaces.remove(&viewport_id) else {
            return Ok(());
        };
        let SurfaceState {
            width,
            height,
            resizing,
            transparent,
            present_with_transaction,
            ..
        } = old_state;
        // Drop the old surface before creating the new one, because some backends allow only
        // one surface per window. For example, DirectComposition allows only one target per
        // window.
        drop(old_state);

        let (surface, topmost_visual) = self.create_surface(Arc::clone(window))?;
        self.install_surface(
            surface,
            topmost_visual,
            viewport_id,
            width,
            height,
            resizing,
            transparent,
        );
        self.set_present_with_transaction(viewport_id, present_with_transaction);
        Ok(())
    }

    /// Creates the surface of `window`, and the visual it presents into if it presents above
    /// the child windows.
    fn create_surface(
        &self,
        window: Arc<winit::window::Window>,
    ) -> Result<(wgpu::Surface<'static>, Option<TopmostVisual>), crate::WgpuError> {
        if let Some((surface, topmost_visual)) = self.create_topmost_surface(&window) {
            Ok((surface, Some(topmost_visual)))
        } else {
            Ok((self.instance.create_surface(window)?, None))
        }
    }

    /// Creates a surface of `window` that presents above the child windows of the window, if
    /// `WgpuConfiguration::present_above_child_windows` asks for it.
    ///
    /// Returns `None` if it doesn't, or if egui can't present that way. Then the caller creates
    /// a normal surface.
    fn create_topmost_surface(
        &self,
        window: &winit::window::Window,
    ) -> Option<(wgpu::Surface<'static>, TopmostVisual)> {
        cfg_select! {
            all(target_os = "windows", feature = "windows-present-above-child-windows") => {
                if !self.config.present_above_child_windows {
                    return None;
                }
                // With `WgpuSetup::CreateNew`, the first surface decides the adapter, which then
                // supports it.
                let adapter = match (&self.render_state, &self.config.wgpu_setup) {
                    (Some(render_state), _) => Some(&render_state.adapter),
                    (None, crate::WgpuSetup::Existing(existing)) => Some(&existing.adapter),
                    (None, crate::WgpuSetup::CreateNew(_)) => None,
                };
                match TopmostVisual::create_surface(&self.instance, adapter, window) {
                    Ok(surface_and_visual) => Some(surface_and_visual),
                    Err(err) => {
                        log::warn!(
                            "Can't present egui above the child windows of its window, so they \
                             cover egui: {err}"
                        );
                        None
                    }
                }
            }
            _ => {
                _ = (self, window);
                None
            }
        }
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`]
    ///
    /// This creates a [`wgpu::Surface`] for the given Window (as well as initializing render
    /// state if needed) that is used for egui rendering.
    ///
    /// This must be called before trying to render via
    /// [`paint_and_update_textures`](Self::paint_and_update_textures)
    ///
    /// # Portability
    ///
    /// _In particular it's important to note that on Android a it's only possible to create
    /// a window surface between `Resumed` and `Paused` lifecycle events, and Winit will panic on
    /// attempts to query the raw window handle while paused._
    ///
    /// On Android [`set_window`](Self::set_window) should be called with `Some(window)` for each
    /// `Resumed` event and `None` for each `Paused` event. Currently, on all other platforms
    /// [`set_window`](Self::set_window) may be called with `Some(window)` as soon as you have a
    /// valid [`winit::window::Window`].
    ///
    /// # Errors
    /// If the provided wgpu configuration does not match an available device.
    pub async fn set_window(
        &mut self,
        viewport_id: ViewportId,
        window: Option<Arc<winit::window::Window>>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            if !self.surfaces.contains_key(&viewport_id) {
                self.add_window_surface(viewport_id, &window, |instance| {
                    Ok(instance.create_surface(Arc::clone(&window))?)
                })
                .await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.surfaces.clear();
        }
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`] without taking ownership of the window.
    ///
    /// Like [`set_window`](Self::set_window) except:
    ///
    /// # Safety
    /// The user is responsible for ensuring that the window is alive for as long as it is set.
    pub async unsafe fn set_window_unsafe(
        &mut self,
        viewport_id: ViewportId,
        window: Option<&winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_unsafe"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            if !self.surfaces.contains_key(&viewport_id) {
                self.add_window_surface(viewport_id, window, |instance| {
                    // SAFETY: The caller keeps `window` alive while it is set.
                    Ok(unsafe {
                        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::from_window(
                            &window,
                        )?)?
                    })
                })
                .await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.surfaces.clear();
        }
        Ok(())
    }

    /// Creates a surface for `window` and adds it as the surface of `viewport_id`.
    ///
    /// It presents above the child windows if the config asks for it. If no adapter can render
    /// to that surface, it uses `create_normal_surface` instead.
    async fn add_window_surface(
        &mut self,
        viewport_id: ViewportId,
        window: &winit::window::Window,
        create_normal_surface: impl FnOnce(
            &wgpu::Instance,
        ) -> Result<wgpu::Surface<'static>, crate::WgpuError>,
    ) -> Result<(), crate::WgpuError> {
        let mut size = surface_size(window);
        let released_size = self.released_sizes.remove(&viewport_id);
        if size.width == 0 || size.height == 0 {
            size = released_size.unwrap_or(size);
        }
        if let Some((surface, topmost_visual)) = self.create_topmost_surface(window) {
            // This only fails while picking the adapter, before anything is installed.
            // So we can try again with a normal surface.
            match self
                .add_surface(surface, Some(topmost_visual), viewport_id, size)
                .await
            {
                Ok(()) => return Ok(()),
                Err(err) => log::warn!(
                    "No wgpu adapter can present egui above the child windows of its window, \
                     so they cover egui: {err}"
                ),
            }
        }
        let surface = create_normal_surface(&self.instance)?;
        self.add_surface(surface, None, viewport_id, size).await
    }

    async fn add_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        topmost_visual: Option<TopmostVisual>,
        viewport_id: ViewportId,
        size: winit::dpi::PhysicalSize<u32>,
    ) -> Result<(), crate::WgpuError> {
        self.ensure_render_state(&surface).await?;
        self.install_surface(
            surface,
            topmost_visual,
            viewport_id,
            size.width,
            size.height,
            false,
            self.support_transparent_backbuffer,
        );
        Ok(())
    }

    /// Creates the device and the renderer that [`Self::suspend`] released, or the first ones.
    async fn ensure_render_state(
        &mut self,
        surface: &wgpu::Surface<'static>,
    ) -> Result<(), crate::WgpuError> {
        if self.render_state.is_some() {
            return Ok(());
        }
        let start = web_time::Instant::now();
        let reopened = self.reopen_device(surface).await;
        let source = if reopened.is_some() {
            "the previous adapter"
        } else {
            "a list of all adapters"
        };
        let render_state = match reopened {
            Some(render_state) => render_state,
            None => {
                RenderState::create(&self.config, &self.instance, Some(surface), self.options)
                    .await?
            }
        };
        log::info!(
            "Created the wgpu device in {:.0} ms from {source}",
            start.elapsed().as_secs_f32() * 1000.0
        );
        self.max_texture_side =
            Some(render_state.device.limits().max_texture_dimension_2d as usize);
        self.texture_snapshots
            .replay_into(&self.context, &render_state);
        self.render_state = Some(render_state);
        Ok(())
    }

    /// CLEARCPU (#16): gets everything ready for a window that is about to be shown, except for
    /// its surface.
    ///
    /// After [`Self::suspend`] this opens the device again and compiles the pipelines, so the
    /// window's first frame does not have to. If they are still there, it does nothing. Call
    /// [`Self::suspend`] to release them again if the window stays hidden after all.
    ///
    /// # Errors
    /// If there is no surface or no device for this window.
    pub async fn prepare(
        &mut self,
        window: &Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::function_scope!();

        if self.render_state.is_none() {
            // Only to pick a matching adapter and format. It has no swapchain yet.
            // Mirror `add_window_surface`: if no adapter can present to the topmost surface,
            // fall back to probing with a normal surface.
            if let Some((surface, _visual)) = self.create_topmost_surface(window) {
                if let Err(err) = self.ensure_render_state(&surface).await {
                    log::warn!(
                        "No wgpu adapter can present egui above child windows during prepare \
                         ({err}); falling back to a normal surface"
                    );
                    let surface = self.instance.create_surface(Arc::clone(window))?;
                    self.ensure_render_state(&surface).await?;
                }
            } else {
                let surface = self.instance.create_surface(Arc::clone(window))?;
                self.ensure_render_state(&surface).await?;
            }
        }
        if let Some(render_state) = &self.render_state {
            render_state
                .renderer
                .write()
                .ensure_pipelines(&render_state.device);
        }
        Ok(())
    }

    /// CLEARCPU (#16): opens a new device on the adapter that [`Self::suspend`] kept.
    ///
    /// Listing the adapters again is most of the cost of a new device on D3D12, because that
    /// opens a device on each of them.
    ///
    /// Returns `None` if there is no such adapter, or if it doesn't work any more, for example
    /// after a driver update. The adapter is dropped then, so that it can't keep a removed device
    /// alive.
    async fn reopen_device(&mut self, surface: &wgpu::Surface<'static>) -> Option<RenderState> {
        let adapter = self.retained_adapter.take()?;
        let crate::WgpuSetup::CreateNew(setup) = &self.config.wgpu_setup else {
            return None;
        };
        if !adapter.is_surface_supported(surface) {
            log::info!("The previous wgpu adapter can't present to this window");
            return None;
        }

        let descriptor = (*setup.device_descriptor)(&adapter);
        let (device, queue) = adapter
            .request_device(&descriptor)
            .await
            .inspect_err(|err| log::warn!("Failed to reopen the previous wgpu adapter: {err}"))
            .ok()?;
        let config = WgpuConfiguration {
            wgpu_setup: crate::WgpuSetup::Existing(crate::WgpuSetupExisting {
                instance: self.instance.clone(),
                adapter,
                device,
                queue,
            }),
            ..self.config.clone()
        };
        RenderState::create(&config, &self.instance, Some(surface), self.options)
            .await
            .inspect_err(|err| log::warn!("Failed to reuse the previous wgpu adapter: {err}"))
            .ok()
    }

    /// Inserts a freshly created surface into [`Self::surfaces`] and configures it.
    ///
    /// Render state must already be initialised before calling this.
    // NOTE: The same assumption is already required by `resize_and_generate_depth_texture_view_and_msaa_view`.
    #[expect(clippy::too_many_arguments)]
    fn install_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        topmost_visual: Option<TopmostVisual>,
        viewport_id: ViewportId,
        width: u32,
        height: u32,
        resizing: bool,
        transparent: bool,
    ) {
        // The child windows below a topmost visual only show through a surface with alpha.
        // `recreate_surface` can get a topmost visual where the old surface had none.
        let transparent = transparent || topmost_visual.is_some();
        let alpha_mode = {
            // Panic: We use the same failure mode as `resize_and_generate_depth_texture_view_and_msaa_view`
            let render_state = self
                .render_state
                .as_ref()
                .expect("install_surface called before render_state initialization");
            Self::alpha_mode(&surface, render_state, transparent)
        };
        self.surfaces.insert(
            viewport_id,
            SurfaceState {
                surface,
                topmost_visual,
                transparent,
                width,
                height,
                alpha_mode,
                resizing,
                present_with_transaction: false,
                needs_reconfigure: false,
                needs_recreate: false,
            },
        );
        let Some(width) = NonZeroU32::new(width) else {
            log::debug!("The window width was zero; skipping generate textures");
            return;
        };
        let Some(height) = NonZeroU32::new(height) else {
            log::debug!("The window height was zero; skipping generate textures");
            return;
        };
        self.resize_and_generate_depth_texture_view_and_msaa_view(viewport_id, width, height);
    }

    /// Returns the maximum texture dimension supported by the most recently initialized
    /// device, if one has been created.
    ///
    /// This remains available after [`Self::suspend()`] so window systems that need the
    /// capability while creating another window do not have to keep the GPU resident.
    pub fn max_texture_side(&self) -> Option<usize> {
        self.max_texture_side
    }

    /// Drop the surfaces and everything that depends on their size.
    fn drop_all_surfaces(&mut self) {
        self.released_sizes
            .extend(self.surfaces.drain().map(|(id, surface)| {
                let size = winit::dpi::PhysicalSize::new(surface.width, surface.height);
                (id, size)
            }));
        self.depth_texture_view.clear();
        self.msaa_texture_view.clear();
        self.screen_capture_state = None;
    }

    /// Release the swapchain while keeping the device and its pipelines resident.
    ///
    /// The surfaces, their depth and MSAA views and any capture target are dropped. Restoring
    /// then only creates a surface again. A new device and pipelines would leave the window blank
    /// for much longer.
    ///
    /// This deliberately does not wait for the GPU. The blocking
    /// `poll(PollType::Wait { .. })` in [`Self::suspend`] is bounded at 250 ms and would be
    /// spent on the minimize path, exactly when the window is going away; a non-blocking poll
    /// lets wgpu retire submissions that already finished and release the surface's
    /// backbuffers without waiting for a frame that is still in flight.
    pub fn pause(&mut self) {
        self.drop_all_surfaces();

        let Some(render_state) = self.render_state.as_ref() else {
            return;
        };
        if let Err(err) = render_state.device.poll(wgpu::PollType::Poll) {
            log::debug!("WGPU poll while pausing failed: {err}");
        }
    }

    /// Release all resident GPU objects while keeping the painter reusable.
    ///
    /// This is the full teardown: device, renderer, surfaces and capture state all go away.
    /// It is correct after [`Self::pause`] (which only dropped the surfaces), and the next call
    /// to [`Self::set_window()`] recreates the device, renderer and surface lazily. Only the
    /// selected [`wgpu::Adapter`] is kept, so that re-create re-opens it instead of
    /// enumerating every adapter again; [`Self::destroy`] drops it too. Managed
    /// textures are replayed from CPU-side snapshots so egui UI state and the font atlas
    /// survive the interruption. Capabilities needed to create other windows, such as
    /// [`Self::max_texture_side()`], are retained.
    ///
    /// Prefer [`Self::pause`] when the window is coming back: keeping the device and pipelines
    /// is what makes minimize/restore instant.
    pub fn suspend(&mut self) {
        self.drop_all_surfaces();

        // The thread holds the device. It ends once the screenshots it waits for are done.
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.readback_waiter = None;
        }

        if let Some(render_state) = self.render_state.as_ref() {
            // Finish submitted work before explicitly destroying textures. The timeout prevents
            // a wedged GPU from blocking hide/minimize indefinitely; wgpu still defers the
            // destruction safely when a submission takes longer than this.
            if let Err(err) = render_state.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(core::time::Duration::from_millis(250)),
            }) {
                log::debug!("WGPU did not become idle while suspending: {err}");
            }

            let mut renderer = render_state.renderer.write();
            for id in self.texture_snapshots.ids() {
                renderer.free_texture(&id);
            }
        }

        // Keep the selected adapter, and only it. The wgpu device, queue, descriptor heaps,
        // allocator blocks, pipelines and textures all go below; what stays is the adapter's
        // own capability-probe device, which is what re-opening needs to skip enumerating
        // every adapter again. `WgpuSetup::Existing` brings its own device and has no
        // enumeration to skip.
        if matches!(self.config.wgpu_setup, crate::WgpuSetup::CreateNew(_))
            && let Some(render_state) = self.render_state.as_ref()
        {
            self.retained_adapter = Some(render_state.adapter.clone());
        }

        self.render_state = None;
    }

    /// CLEARCPU (#16): presents one frame of `clear_color`, without compiling the pipelines.
    ///
    /// This allows showing a new window at once, with its background, while the first real frame
    /// still needs the pipelines.
    ///
    /// Returns whether the frame reached the screen. If not, the window must stay hidden, or it
    /// shows an undefined image. The next [`Self::paint_and_update_textures`] handles the cause.
    pub fn present_clear(
        &mut self,
        viewport_id: ViewportId,
        clear_color: [f32; 4],
        window: &winit::window::Window,
    ) -> bool {
        profiling::function_scope!();

        let Some(render_state) = &self.render_state else {
            return false;
        };
        let Some(surface_state) = self.surfaces.get_mut(&viewport_id) else {
            return false;
        };
        if surface_state.width == 0 || surface_state.height == 0 || surface_state.needs_recreate {
            return false;
        }
        if surface_state.needs_reconfigure {
            Self::configure_surface(surface_state, render_state, &self.config.surface);
            surface_state.needs_reconfigure = false;
        }

        let frame = match surface_state.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                surface_state.needs_reconfigure = true;
                frame
            }
            _ => return false,
        };

        let mut encoder = render_state
            .device
            .create_command_encoder(&Default::default());
        let view = frame.texture.create_view(&Default::default());
        let [r, g, b, a] = clear_color.map(f64::from);
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("egui_clear_render"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        render_state.queue.submit([encoder.finish()]);

        window.pre_present_notify();
        render_state.queue.present(frame);
        true
    }

    fn resize_and_generate_depth_texture_view_and_msaa_view(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        let width = width_in_pixels.get();
        let height = height_in_pixels.get();

        let render_state = self.render_state.as_ref().unwrap();
        let surface_state = self.surfaces.get_mut(&viewport_id).unwrap();

        surface_state.width = width;
        surface_state.height = height;

        Self::configure_surface(surface_state, render_state, &self.config.surface);

        if let Some(depth_format) = self.options.depth_stencil_format {
            self.depth_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_depth_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: depth_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[depth_format],
                        texture_binding_view_dimension: None,
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }

        if let Some(render_state) = (self.options.msaa_samples > 1)
            .then_some(self.render_state.as_ref())
            .flatten()
        {
            let texture_format = render_state.target_format;
            self.msaa_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_msaa_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: texture_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[texture_format],
                        texture_binding_view_dimension: None,
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }
    }

    /// Handles changes of the resizing state.
    ///
    /// Should be called prior to the first [`Painter::on_window_resized`] call and after the last in
    /// the chain. Used to apply platform-specific logic, e.g. OSX Metal window resize jitter fix.
    pub fn on_window_resize_state_change(&mut self, viewport_id: ViewportId, resizing: bool) {
        profiling::function_scope!();

        let Some(state) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        if state.resizing == resizing {
            if resizing {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call while resizing"
                );
            } else {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call after resizing"
                );
            }
            return;
        }

        // Set before reconfiguring so macOS live resize uses the temporary latency bump above.
        state.resizing = resizing;
        state.update_present_with_transaction();

        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        if let Some(render_state) = &self.render_state {
            Self::configure_surface(state, render_state, &self.config.surface);
        }
    }

    pub fn on_window_resized(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        // CLEARCPU (#22): a live resize can deliver several sizes between two frames
        // (X11 sends one per pointer step), and configuring rebuilds the whole swapchain
        // and waits for the GPU. Only the size the next frame paints at matters, and that
        // frame configures before it acquires. Linux only: Windows paints inside the
        // resize event and macOS ties the configure to its live-resize transaction.
        // The depth and MSAA targets below have to match the surface, so a painter that
        // uses them keeps the immediate path.
        if cfg!(target_os = "linux")
            && self.options.depth_stencil_format.is_none()
            && self.options.msaa_samples <= 1
            && let Some(surface_state) = self.surfaces.get_mut(&viewport_id)
        {
            surface_state.width = width_in_pixels.get();
            surface_state.height = height_in_pixels.get();
            surface_state.needs_reconfigure = true;
            return;
        }

        if self.surfaces.contains_key(&viewport_id) {
            self.resize_and_generate_depth_texture_view_and_msaa_view(
                viewport_id,
                width_in_pixels,
                height_in_pixels,
            );
        } else {
            log::debug!(
                "Ignoring window resize notification with no surface created via Painter::set_window()"
            );
        }
    }

    /// Returns two things:
    ///
    /// The approximate number of seconds spent on vsync-waiting (if any),
    /// and the captures captured screenshot if it was requested.
    ///
    /// If `capture_data` isn't empty, a screenshot will be captured.
    /// Its callbacks run once the GPU is done with the frame, usually on a background thread.
    #[expect(clippy::too_many_arguments)]
    pub fn paint_and_update_textures(
        &mut self,
        viewport_id: ViewportId,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[epaint::ClippedPrimitive],
        textures_delta: &mut epaint::textures::TexturesDelta,
        capture_data: Vec<egui::ScreenshotCallback>,
        window: &Arc<winit::window::Window>,
    ) -> f32 {
        profiling::function_scope!();

        /// Guard to ensure that commands are always submitted to the renderer queue
        /// so that calls to [`write_buffer()`](https://docs.rs/wgpu/latest/wgpu/struct.Queue.html#method.write_buffer)
        /// are completed even if we take a codepath which doesn't submit commands and avoids
        /// internal buffers growing indefinitely.
        ///
        /// This may happen, for example, if no output frame is resolved.
        /// See <https://github.com/emilk/egui/pull/7928> for full context.
        struct RendererQueueGuard<'q> {
            queue: &'q wgpu::Queue,
            commands_submitted: bool,
        }

        impl Drop for RendererQueueGuard<'_> {
            fn drop(&mut self) {
                // Only submit an empty command buffer array if no commands were
                // explicitly submitted.
                if !self.commands_submitted {
                    self.queue.submit([]);
                }
            }
        }

        let capture = !capture_data.is_empty();
        let mut vsync_sec = 0.0;

        // If the previous frame produced `CurrentSurfaceTexture::Lost`, the action match
        // below set `needs_recreate`. Recreate the surface now, before re-borrowing
        // `self.render_state` / `self.surfaces` for the rest of the paint.
        if self
            .surfaces
            .get(&viewport_id)
            .is_some_and(|s| s.needs_recreate)
            && let Err(err) = self.recreate_surface(viewport_id, window)
        {
            log::error!("Failed to recreate surface for {viewport_id:?}: {err}");
            // CLEARCPU: the next frame's `set_window` creates the missing surface.
            self.context
                .request_repaint_after_for(core::time::Duration::from_millis(100), viewport_id);
            return vsync_sec;
        }

        let Some(render_state) = self.render_state.as_mut() else {
            return vsync_sec;
        };

        let mut render_queue_guard = RendererQueueGuard {
            queue: &render_state.queue,
            commands_submitted: false,
        };

        let Some(surface_state) = self.surfaces.get_mut(&viewport_id) else {
            return vsync_sec;
        };
        if surface_state.width == 0 || surface_state.height == 0 {
            if capture {
                log::warn!("Cannot capture a screenshot of a zero-sized surface");
            }
            return vsync_sec;
        }

        let mut encoder =
            render_state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("encoder"),
                });

        // Upload all resources for the GPU.
        let screen_descriptor = renderer::ScreenDescriptor {
            size_in_pixels: [surface_state.width, surface_state.height],
            pixels_per_point,
        };

        // Every text-blend input comes from the atlas's own options, so the way glyphs were
        // rasterized and the way they are blended cannot disagree.
        let text_options = self.context.fonts(|fonts| *fonts.options());

        let user_cmd_bufs = {
            let mut renderer = render_state.renderer.write();
            renderer.set_text_options(&text_options);
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for (id, image_deltas) in textures_delta.set.drain() {
                for image_delta in image_deltas {
                    // Record each texture upload as it is drained so early returns cannot
                    // desynchronize `texture_snapshots` from `renderer`.
                    self.texture_snapshots.record_set(id, &image_delta);
                    renderer.update_texture(
                        &render_state.device,
                        &render_state.queue,
                        id,
                        &image_delta,
                    );
                }
            }

            renderer.update_buffers(
                &render_state.device,
                &render_state.queue,
                &mut encoder,
                clipped_primitives,
                &screen_descriptor,
            )
        };

        if surface_state.needs_reconfigure {
            Self::configure_surface(surface_state, render_state, &self.config.surface);
            surface_state.needs_reconfigure = false;
        }

        let output_frame = {
            profiling::scope!("get_current_texture");
            // This is what vsync-waiting happens on my Mac.
            let start = web_time::Instant::now();
            let output_frame = surface_state.surface.get_current_texture();
            vsync_sec += start.elapsed().as_secs_f32();
            output_frame
        };

        // `None` when there is no frame to present to. A capture is rendered to its own
        // texture and copied back to the cpu, so it is served even then — that is how a hidden
        // window, which the compositor gives no surface texture, is screenshotted at all.
        let output_frame = match output_frame {
            wgpu::CurrentSurfaceTexture::Success(frame) => Some(frame),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                surface_state.needs_reconfigure = true;
                Some(frame)
            }
            other => {
                match (*self.config.on_surface_status)(&other) {
                    SurfaceErrorAction::Reconfigure => {
                        Self::configure_surface(surface_state, render_state, &self.config.surface);
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::RecreateSurface => {
                        // Because of ownership, I could not find an easy way to do a full recovery here,
                        // as that would involve dropping the old surface and creating a new one.
                        // For now, we defer the recreation to the beginning of the next frame (which
                        // we ensure to arrive via `request_repaint_of`). A cleaner solution would be
                        // to untangle the ownership of `RenderState`.
                        surface_state.needs_recreate = true;
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::SkipFrame => {
                        // On D3D12 and Vulkan under heavy memory or GPU contention,
                        // acquiring the next swapchain texture can transiently time
                        // out. Schedule a bounded retry repaint so the window
                        // recovers on its own instead of staying frozen on the old
                        // frame until unrelated input arrives; never wake on
                        // `Occluded` (minimized / hidden windows must stay idle).
                        if matches!(other, wgpu::CurrentSurfaceTexture::Timeout) {
                            self.context.request_repaint_after_for(
                                core::time::Duration::from_millis(50),
                                viewport_id,
                            );
                        }
                    }
                }
                if !capture {
                    return vsync_sec;
                }
                None
            }
        };

        let mut capture_buffer = None;
        {
            let mut renderer = render_state.renderer.write();

            let target_texture = if capture {
                // The frame we would have presented decides the capture, when there is one.
                // Without it we have only the surface we configured, which is the same thing
                // as long as no resize is in flight.
                let (size, format) = match &output_frame {
                    Some(output_frame) => {
                        (output_frame.texture.size(), output_frame.texture.format())
                    }
                    None => (
                        wgpu::Extent3d {
                            width: surface_state.width,
                            height: surface_state.height,
                            depth_or_array_layers: 1,
                        },
                        render_state.target_format,
                    ),
                };
                if size.width == 0 || size.height == 0 {
                    log::warn!("Cannot capture a screenshot of a zero-sized surface");
                    return vsync_sec;
                }

                let capture_state = self
                    .screen_capture_state
                    .get_or_insert_with(|| CaptureState::new(&render_state.device, size, format));
                capture_state.update(&render_state.device, size);

                &capture_state.texture
            } else if let Some(output_frame) = &output_frame {
                &output_frame.texture
            } else {
                // Unreachable: without a frame to present to, and with nothing to capture,
                // we returned above.
                return vsync_sec;
            };
            let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor::default());

            let (view, resolve_target) = (self.options.msaa_samples > 1)
                .then_some(self.msaa_texture_view.get(&viewport_id))
                .flatten()
                .map_or((&target_view, None), |texture_view| {
                    (texture_view, Some(&target_view))
                });

            // CLEARCPU: opaque surfaces can use LCD everywhere, even after a clear.
            let mask = if surface_state.transparent
                && surface_state.alpha_mode != wgpu::CompositeAlphaMode::Opaque
            {
                renderer.prepare_transparent(
                    &render_state.device,
                    &mut encoder,
                    clipped_primitives,
                    &screen_descriptor,
                    clear_color[3],
                )
            } else {
                None
            };
            let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui_render"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear_color[0] as f64,
                            g: clear_color[1] as f64,
                            b: clear_color[2] as f64,
                            a: clear_color[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: self.depth_texture_view.get(&viewport_id).map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_depth_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                // It is very unlikely that the depth buffer is needed after egui finished rendering
                                // so no need to store it. (this can improve performance on tiling GPUs like mobile chips or Apple Silicon)
                                store: wgpu::StoreOp::Discard,
                            }),
                        stencil_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_stencil_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(0),
                                store: wgpu::StoreOp::Discard,
                            }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Forgetting the pass' lifetime means that we are no longer compile-time protected from
            // runtime errors caused by accessing the parent encoder before the render pass is dropped.
            // Since we don't pass it on to the renderer, we should be perfectly safe against this mistake here!
            if let Some(mask) = mask {
                renderer.render_transparent(
                    &mut render_pass.forget_lifetime(),
                    clipped_primitives,
                    &screen_descriptor,
                    &mask,
                );
            } else {
                renderer.render(
                    &mut render_pass.forget_lifetime(),
                    clipped_primitives,
                    &screen_descriptor,
                );
            }

            if capture && let Some(capture_state) = &mut self.screen_capture_state {
                capture_buffer = Some(capture_state.copy_textures(
                    &render_state.device,
                    output_frame.as_ref(),
                    &mut encoder,
                ));
            }
        }

        let encoded = {
            profiling::scope!("CommandEncoder::finish");
            encoder.finish()
        };

        // Submit the commands: both the main buffer and user-defined ones.
        let submission = {
            profiling::scope!("Queue::submit");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            let submission = render_state
                .queue
                .submit(core::iter::chain(user_cmd_bufs, [encoded]));
            vsync_sec += start.elapsed().as_secs_f32();
            submission
        };

        // Ensure that the queue guard does not do unnecessary work when dropped
        render_queue_guard.commands_submitted = true;

        // Free textures marked for destruction **after** queue submit since they might still be used in the current frame.
        // Calling `wgpu::Texture::destroy` on a texture that is still in use would invalidate the command buffer(s) it is used in.
        // However, once we called `wgpu::Queue::submit`, it is up for wgpu to determine how long the underlying gpu resource has to live.
        {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for id in textures_delta.free.drain() {
                self.texture_snapshots.record_free(id);
                renderer.free_texture(&id);
            }
        }

        let reads_back_capture = if let Some(capture_buffer) = capture_buffer
            && let Some(screen_capture_state) = &mut self.screen_capture_state
        {
            screen_capture_state.read_screen_rgba(capture_buffer, capture_data);
            true
        } else {
            false
        };

        if let Some(output_frame) = output_frame {
            window.pre_present_notify();

            profiling::scope!("present");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            render_state.queue.present(output_frame);
            vsync_sec += start.elapsed().as_secs_f32();
        }

        cfg_select! {
            not(target_arch = "wasm32") => {
                if reads_back_capture {
                    if self.readback_waiter.is_none() {
                        match ReadbackWaiter::new(render_state.device.clone()) {
                            Ok(waiter) => self.readback_waiter = Some(waiter),
                            Err(err) => log::warn!("Failed to start the screenshot readback thread: {err}"),
                        }
                    }
                    let sent = self
                        .readback_waiter
                        .as_ref()
                        .is_some_and(|waiter| waiter.submissions.send(submission.clone()).is_ok());
                    if !sent {
                        // Without the thread, wait here. That blocks painting, but the screenshot still arrives.
                        wait_for_readback(&render_state.device, submission);
                    }
                }
            }
            _ => {
                // The browser runs the readback callbacks by itself.
                _ = (reads_back_capture, submission);
            }
        }

        vsync_sec
    }

    pub fn gc_viewports(&mut self, active_viewports: &ViewportIdSet) {
        self.surfaces.retain(|id, _| active_viewports.contains(id));
        self.depth_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.msaa_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.released_sizes
            .retain(|id, _| active_viewports.contains(id));
    }

    pub fn destroy(&mut self) {
        self.suspend();
        // Nothing re-opens after a destroy.
        self.retained_adapter = None;
    }
}

/// The size a window's surface should have: the area egui lays out over.
///
/// That is [`winit::window::Window::inner_size`], except on iOS where it is
/// [`winit::window::Window::outer_size`]: there `inner_size` is only the safe area, while
/// `egui_winit::screen_size_in_pixels` lays egui out over the whole screen. A surface sized
/// to the safe area would be stretched over the screen by the OS.
pub fn surface_size(window: &winit::window::Window) -> winit::dpi::PhysicalSize<u32> {
    if cfg!(target_os = "ios") {
        window.outer_size()
    } else {
        window.inner_size()
    }
}
