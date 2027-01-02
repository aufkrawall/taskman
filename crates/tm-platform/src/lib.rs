//! tm-platform — OS-specific collectors and actions behind clean traits.

// Windows FFI needs `unsafe`, so it cannot be denied crate-wide; keep every
// unsafe operation inside an explicit block instead (the edition-2024 default,
// restated here so it cannot be lost to a future edition/toolchain change).
#![deny(unsafe_op_in_unsafe_fn)]

pub mod actions;
/// Linux core-service wire protocol, protected manifest and peer policy.
/// Platform-neutral on purpose so its tests run on every host.
pub mod linux_core_service;
/// Linux physical-disk enumeration and volume grouping.
/// Platform-neutral on purpose so its tests run on every host.
pub mod linux_disks;
/// Linux per-process GPU usage (DRM fdinfo parsing and engine deltas).
/// Platform-neutral on purpose so its tests run on every host.
pub mod linux_gpu_clients;
/// Linux per-process TCP accounting (`sock_diag` decoding and deltas).
/// Platform-neutral on purpose so its tests run on every host.
pub mod linux_net_accounting;
/// Linux sensor reading types and their `/sys` + NVML conversions.
/// Platform-neutral on purpose so its tests run on every host.
pub mod linux_sensors;
/// Linux host-fact parsing and telemetry-demand selection, shared by the
/// Linux backend. Platform-neutral on purpose so its tests run on every host.
pub mod linux_telemetry;
/// SMBIOS Type 16/17 RAM hardware parser shared across Windows and Linux.
pub mod smbios;
/// Freedesktop icon-theme lookup, shared by the Unix backends. Platform-
/// neutral on purpose so its tests run on every host.
pub mod xdg_icons;

/// Shell-free parsing for the Run dialog and typed Linux helper arguments.
#[cfg(any(target_os = "linux", test))]
mod command_line;
#[cfg(any(target_os = "linux", test))]
mod fontconfig_text;
/// Parsing and construction for a future protected Linux helper.
#[cfg(any(target_os = "linux", test))]
mod linux_action_support;
/// Pure decision and mapping logic for the Linux core-service bridge: which
/// failures may fall back to another token, how a broker answer becomes the
/// existing model types, and what the capability state means. Compiled on
/// every host so the normal gate actually runs its tests — the transport
/// itself stays Linux-only.
#[cfg(any(target_os = "linux", test))]
mod linux_core_bridge;

#[cfg(target_os = "windows")]
pub mod win;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

/// Returns true when running inside the write-restricted agent sandbox
/// (RR_SANDBOXED=1), which denies registry writes and token privilege changes.
#[cfg(target_os = "windows")]
pub fn in_agent_sandbox() -> bool {
    std::env::var_os("RR_SANDBOXED").is_some()
}

/// Non-Windows platforms have no Windows registry or token privileges to restrict.
#[cfg(not(target_os = "windows"))]
pub fn in_agent_sandbox() -> bool {
    false
}

/// OS locale detection: number/date formatting rules from regional settings.
/// Windows queries the NLS APIs; other platforms fall back to env vars.
pub fn detect_locale() -> tm_core::locale::LocaleFmt {
    #[cfg(target_os = "windows")]
    {
        win::locale::detect_locale()
            .unwrap_or_else(|| tm_core::locale::detect_env().unwrap_or_default())
    }
    #[cfg(not(target_os = "windows"))]
    {
        tm_core::locale::detect_env().unwrap_or_default()
    }
}

/// Refresh rate of the primary display's current mode in Hz.
///
/// Reads the active DEVMODE via `EnumDisplaySettingsW`; this is what vsync
/// (FIFO present) actually paces frames to, so it is the honest ceiling for
/// frame-rate diagnostics. Returns None when the driver reports nothing
/// useful (some virtual/adapters report 0 or 1).
#[cfg(target_os = "windows")]
pub fn display_refresh_hz() -> Option<f32> {
    win::display_refresh_hz()
}

#[cfg(not(target_os = "windows"))]
pub fn display_refresh_hz() -> Option<f32> {
    None
}

/// Paint the native window caption so it matches what the app draws directly
/// below it, and follow the user's Windows transparency preference.
///
/// `hwnd` is the raw window handle; a non-Windows host ignores it. Call only
/// when the appearance actually changes — every attribute recomposes the
/// window frame.
///
/// `mica` asks for the Windows 11 Mica material behind the window; pass the
/// OR of all configured Mica areas, gated on the presentation path carrying
/// per-pixel alpha. The return value reports whether Mica actually took
/// effect: `true` only when `mica` is requested, the OS supports it
/// (Windows 11 22621+), the user's "Transparency effects" setting is on, and
/// DWM accepted the backdrop attribute. When `true`, the caption colors were
/// reset to DWM's default and the DWM frame was extended over the whole
/// client area, so the caller must paint the configured Mica areas
/// transparent for the material to show through them.
#[cfg(target_os = "windows")]
pub fn apply_title_bar(
    hwnd: isize,
    caption: [u8; 3],
    text: [u8; 3],
    border: [u8; 3],
    dark: bool,
    mica: bool,
) -> bool {
    win::window_chrome::apply(
        hwnd,
        win::window_chrome::TitleBar {
            caption,
            text,
            border,
            dark,
            backdrop: mica,
        },
    )
}

#[cfg(not(target_os = "windows"))]
pub fn apply_title_bar(
    _hwnd: isize,
    _caption: [u8; 3],
    _text: [u8; 3],
    _border: [u8; 3],
    _dark: bool,
    _mica: bool,
) -> bool {
    false
}

/// Whether this Windows can draw the Mica material (Windows 11 22621+).
/// Non-Windows hosts always return `false`.
#[cfg(target_os = "windows")]
pub fn supports_mica() -> bool {
    win::window_chrome::supports_mica()
}

#[cfg(not(target_os = "windows"))]
pub fn supports_mica() -> bool {
    false
}

/// System accent color reported by the host OS (currently Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemAccent {
    /// Base accent RGB (used directly in Light mode and to derive heat tints).
    pub base: [u8; 3],
    /// Optional OS-supplied lightened dark-mode accent (`AccentLight2` on
    /// Windows 11).
    pub light2: Option<[u8; 3]>,
}

/// Read the OS accent color when available (Windows). Returns `None` on
/// non-Windows hosts or when the system value cannot be read.
#[cfg(target_os = "windows")]
pub fn system_accent_color() -> Option<SystemAccent> {
    let a = win::window_chrome::system_accent_color()?;
    Some(SystemAccent {
        base: a.base,
        light2: a.light2,
    })
}

#[cfg(not(target_os = "windows"))]
pub fn system_accent_color() -> Option<SystemAccent> {
    None
}

/// Monotonic counter bumped whenever Windows notifies the window of a
/// colorization or personalization change. Always `0` on non-Windows hosts.
#[cfg(target_os = "windows")]
pub fn system_accent_generation() -> u64 {
    win::titlebar::system_accent_generation()
}

#[cfg(not(target_os = "windows"))]
pub fn system_accent_generation() -> u64 {
    0
}

/// Which caption button the pointer is currently hovering over in the
/// integrated Windows 11 title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitlebarButton {
    Minimize,
    Maximize,
    Close,
}

/// Hit-test geometry for the integrated title bar, in egui points.
#[derive(Debug, Clone, Copy, Default)]
pub struct TitlebarLayout {
    pub bar_height: f32,
    /// Pixels per egui point (`ui.ctx().pixels_per_point()`), combining DPI
    /// scaling and the app's UI zoom factor.
    pub ppp: f32,
    pub search_rect: Option<[f32; 4]>,
    pub min_btn: Option<[f32; 4]>,
    pub max_btn: Option<[f32; 4]>,
    pub close_btn: Option<[f32; 4]>,
}

/// Install the integrated title bar on `hwnd`.
///
/// `wake` is called from inside the window procedure whenever the caption
/// hover changes, and is expected to be something like
/// `egui::Context::request_repaint`: the buttons are non-client areas, so their
/// mouse messages never reach egui and nothing else would repaint the
/// highlight.
#[cfg(target_os = "windows")]
pub fn install_integrated_titlebar(hwnd: isize, wake: std::sync::Arc<dyn Fn() + Send + Sync>) {
    win::titlebar::install(hwnd, wake);
}

#[cfg(not(target_os = "windows"))]
pub fn install_integrated_titlebar(_hwnd: isize, _wake: std::sync::Arc<dyn Fn() + Send + Sync>) {}

#[cfg(target_os = "windows")]
pub fn is_integrated_titlebar_active() -> bool {
    win::titlebar::is_active()
}

#[cfg(not(target_os = "windows"))]
pub fn is_integrated_titlebar_active() -> bool {
    false
}

#[cfg(target_os = "windows")]
pub fn update_titlebar_layout(layout: TitlebarLayout) {
    win::titlebar::update_layout(win::titlebar::TitlebarLayout {
        bar_height: layout.bar_height,
        ppp: layout.ppp,
        search_rect: layout.search_rect,
        min_btn: layout.min_btn,
        max_btn: layout.max_btn,
        close_btn: layout.close_btn,
    });
}

#[cfg(not(target_os = "windows"))]
pub fn update_titlebar_layout(_layout: TitlebarLayout) {}

/// Publish the dialogs and menus that reach into the integrated title bar, as
/// `[min_x, min_y, max_x, max_y]` in egui points. Windows then leaves the mouse
/// to them there instead of dragging the window or pressing a caption button.
#[cfg(target_os = "windows")]
pub fn update_titlebar_overlays(overlays: Vec<[f32; 4]>) {
    win::titlebar::update_overlays(overlays);
}

#[cfg(not(target_os = "windows"))]
pub fn update_titlebar_overlays(_overlays: Vec<[f32; 4]>) {}

#[cfg(target_os = "windows")]
pub fn titlebar_hovered_button() -> Option<TitlebarButton> {
    win::titlebar::hovered_button().map(|b| match b {
        win::titlebar::CaptionButton::Minimize => TitlebarButton::Minimize,
        win::titlebar::CaptionButton::Maximize => TitlebarButton::Maximize,
        win::titlebar::CaptionButton::Close => TitlebarButton::Close,
    })
}

#[cfg(not(target_os = "windows"))]
pub fn titlebar_hovered_button() -> Option<TitlebarButton> {
    None
}

/// Whether the window's frame is the active one, as a native caption would
/// draw it. Always `true` where there is no integrated title bar to dim.
#[cfg(target_os = "windows")]
pub fn titlebar_window_active() -> bool {
    win::titlebar::window_active()
}

#[cfg(not(target_os = "windows"))]
pub fn titlebar_window_active() -> bool {
    true
}

/// Extend the DWM frame into the client area — the sheet-of-glass pattern.
/// With Mica active the frame covers the whole client area (`MARGINS` -1 on
/// every edge) so the material shows through every transparent panel; without
/// Mica the margins shrink back to the 1 px top edge that keeps the rounded
/// corners, drop shadow and border.
///
/// A no-op where there is no integrated title bar (non-Windows hosts, or
/// Windows before the title bar is installed).
#[cfg(target_os = "windows")]
pub fn set_mica_frame_extension(mica_active: bool) {
    win::titlebar::set_mica_frame_extension(mica_active);
}

#[cfg(not(target_os = "windows"))]
pub fn set_mica_frame_extension(_mica_active: bool) {}

/// Make the Windows always-on-top setting win against shell-owned topmost
/// surfaces too. Non-Windows hosts keep using the toolkit's window level.
#[cfg(target_os = "windows")]
pub fn set_strict_topmost(hwnd: isize, enabled: bool) {
    win::window_chrome::set_strict_topmost(hwnd, enabled);
}

#[cfg(not(target_os = "windows"))]
pub fn set_strict_topmost(_hwnd: isize, _enabled: bool) {}

/// Create the main window in native Task Manager's window band (16), which is
/// above the Start menu. Must be called before the GUI window exists; the
/// patched winit reads the band at creation time.
#[cfg(target_os = "windows")]
pub fn request_topmost_band() {
    win::window_chrome::request_topmost_band();
}

#[cfg(not(target_os = "windows"))]
pub fn request_topmost_band() {}

/// Stop advertising the window band to child processes (call once the window
/// exists).
#[cfg(target_os = "windows")]
pub fn clear_topmost_band() {
    win::window_chrome::clear_topmost_band();
}

#[cfg(not(target_os = "windows"))]
pub fn clear_topmost_band() {}

/// Hide or reveal a window at the compositor — see
/// [`win::window_chrome::set_cloaked`]. Non-Windows hosts ignore it.
#[cfg(target_os = "windows")]
pub fn set_window_cloaked(hwnd: isize, cloaked: bool) {
    win::window_chrome::set_cloaked(hwnd, cloaked);
}

#[cfg(not(target_os = "windows"))]
pub fn set_window_cloaked(_hwnd: isize, _cloaked: bool) {}

/// Whether DWM currently cloaks the window (see
/// [`win::window_chrome::is_cloaked`]). Always `false` off Windows.
#[cfg(target_os = "windows")]
pub fn is_window_cloaked(hwnd: isize) -> bool {
    win::window_chrome::is_cloaked(hwnd)
}

#[cfg(not(target_os = "windows"))]
pub fn is_window_cloaked(_hwnd: isize) -> bool {
    false
}

/// Mark the whole client area as needing a repaint, without erasing it — the
/// repair after any cycle that can cost the window its composed content (see
/// [`win::window_chrome::invalidate_client_area`]). Non-Windows hosts ignore
/// it.
#[cfg(target_os = "windows")]
pub fn invalidate_client_area(hwnd: isize) {
    win::window_chrome::invalidate_client_area(hwnd);
}

#[cfg(not(target_os = "windows"))]
pub fn invalidate_client_area(_hwnd: isize) {}

/// Install the presentation gate on the main window: keep it off the compositor
/// until a real frame is on screen, and give its client area the app's own
/// background colour so no erase can show white.
///
/// `wake` is called from the window procedure on every transition that would
/// reveal the window, and is expected to request a repaint. `background` must be
/// the colour the app paints first. See [`win::present_gate`]; non-Windows hosts
/// ignore it.
#[cfg(target_os = "windows")]
pub fn install_present_gate(
    hwnd: isize,
    background: [u8; 3],
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
    win::present_gate::install_present_gate(hwnd, background, wake);
}

#[cfg(not(target_os = "windows"))]
pub fn install_present_gate(
    _hwnd: isize,
    _background: [u8; 3],
    _wake: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
}

/// Take one pending gate transition, answering `true` once per transition.
#[cfg(target_os = "windows")]
pub fn present_gate_take_transition() -> bool {
    win::present_gate::present_gate_take_transition()
}

#[cfg(not(target_os = "windows"))]
pub fn present_gate_take_transition() -> bool {
    false
}

/// Whether the app owes a frame because a gate transition is unanswered.
#[cfg(target_os = "windows")]
pub fn present_gate_needs_frame() -> bool {
    win::present_gate::present_gate_needs_frame()
}

#[cfg(not(target_os = "windows"))]
pub fn present_gate_needs_frame() -> bool {
    false
}

/// Cloak the window and mark the gate as holding it, for a reveal the app is
/// driving itself.
#[cfg(target_os = "windows")]
pub fn present_gate_hold(hwnd: isize) {
    win::present_gate::present_gate_hold(hwnd);
}

#[cfg(not(target_os = "windows"))]
pub fn present_gate_hold(_hwnd: isize) {}

/// Uncloak the window, clear the gate's hold and report whether a hold was
/// released. The only uncloak the gate allows.
#[cfg(target_os = "windows")]
pub fn present_gate_release(hwnd: isize) -> bool {
    win::present_gate::present_gate_release(hwnd)
}

#[cfg(not(target_os = "windows"))]
pub fn present_gate_release(_hwnd: isize) -> bool {
    false
}

/// Whether the presentation gate is currently holding the window invisible.
#[cfg(target_os = "windows")]
pub fn present_gate_held() -> bool {
    win::present_gate::present_gate_held()
}

#[cfg(not(target_os = "windows"))]
pub fn present_gate_held() -> bool {
    false
}

/// Take the presentation gate down: uncloak, remove the window subclass and drop
/// the background brush. Safe to call twice or after the window is gone.
#[cfg(target_os = "windows")]
pub fn remove_present_gate() {
    win::present_gate::remove_present_gate();
}

#[cfg(not(target_os = "windows"))]
pub fn remove_present_gate() {}

/// Move/shrink the window back inside the work area of its (nearest)
/// monitor — see [`win::window_chrome::ensure_window_on_screen`]. Returns
/// whether it was moved.
#[cfg(target_os = "windows")]
pub fn ensure_window_on_screen(hwnd: isize) -> bool {
    win::window_chrome::ensure_window_on_screen(hwnd)
}

#[cfg(not(target_os = "windows"))]
pub fn ensure_window_on_screen(_hwnd: isize) -> bool {
    false
}

/// Outer position of a normal window in physical screen pixels.
#[cfg(target_os = "windows")]
pub fn window_outer_position_px(hwnd: isize) -> Option<[i32; 2]> {
    win::window_chrome::window_outer_position_px(hwnd)
}

#[cfg(not(target_os = "windows"))]
pub fn window_outer_position_px(_hwnd: isize) -> Option<[i32; 2]> {
    None
}

/// Apply Linux process memory allocator and THP tuning at single-threaded
/// startup so arenas, large scratch buffers, and GPU/icon allocations return to
/// the kernel rather than remaining pinned in per-thread glibc heaps.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn tune_process_allocator() {
    const M_MMAP_THRESHOLD: libc::c_int = -3;
    const M_TRIM_THRESHOLD: libc::c_int = -1;
    const M_ARENA_MAX: libc::c_int = -8;
    unsafe extern "C" {
        fn mallopt(param: libc::c_int, value: libc::c_int) -> libc::c_int;
    }
    // SAFETY: `mallopt` mutates process-wide glibc malloc thresholds and is
    // called once during single-threaded startup; `prctl(PR_SET_THP_DISABLE)`
    // scopes transparent huge pages off for this process only.
    unsafe {
        mallopt(M_ARENA_MAX, 2);
        mallopt(M_MMAP_THRESHOLD, 65_536);
        mallopt(M_TRIM_THRESHOLD, 65_536);
        libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn tune_process_allocator() {}

/// Return freed top-of-heap and small-bin pages from glibc back to the kernel.
/// Call on transitions where transient startup or UI bursts subside (e.g.
/// hiding to the tray).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim_process_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: libc::size_t) -> libc::c_int;
    }
    // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases free heap
    // pages across arenas back to the OS.
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim_process_memory() {}

/// Move the window to a physical-pixel position without resizing it.
#[cfg(target_os = "windows")]
pub fn set_window_outer_position_px(hwnd: isize, pos: [i32; 2]) {
    win::window_chrome::set_window_outer_position_px(hwnd, pos);
}

#[cfg(not(target_os = "windows"))]
pub fn set_window_outer_position_px(_hwnd: isize, _pos: [i32; 2]) {}

/// Show, restore and activate `hwnd` without touching anyone else's input
/// queue. Safe to call from any thread; from a thread that does not own the
/// window every request is posted, never waited on.
#[cfg(target_os = "windows")]
pub fn force_foreground(hwnd: isize) {
    win::window_chrome::force_foreground(hwnd);
}

#[cfg(not(target_os = "windows"))]
pub fn force_foreground(_hwnd: isize) {}

/// Take the foreground for `hwnd` over fullscreen exclusive/borderless 3D
/// games by briefly merging input queues with the foreground thread. Only
/// activates: showing and restoring stay with the window's own thread.
///
/// **Only from a thread that pumps its own message queue.** While the queues
/// are merged the foreground application cannot process input either; see
/// `win::window_chrome::force_foreground_attached` for the full contract.
#[cfg(target_os = "windows")]
pub fn force_foreground_attached(hwnd: isize) {
    win::window_chrome::force_foreground_attached(hwnd);
}

#[cfg(not(target_os = "windows"))]
pub fn force_foreground_attached(_hwnd: isize) {}

/// Ensure `hwnd` owns keyboard focus when it is the system foreground window.
///
/// On Windows, activating a window from the tray, taskbar, or caption click does
/// not always dispatch `WM_SETFOCUS`, which can leave egui's viewport focus flag
/// (`i.focused`) false even while keystrokes arrive. Calling this when in foreground
/// synchronizes Win32 focus and returns whether the window is currently foreground.
#[cfg(target_os = "windows")]
pub fn sync_foreground_focus(hwnd: isize) -> bool {
    win::window_chrome::sync_foreground_focus(hwnd)
}

#[cfg(not(target_os = "windows"))]
pub fn sync_foreground_focus(_hwnd: isize) -> bool {
    false
}

/// Build only the platform action surface (process control, services,
/// startup apps, ...).
///
/// This is deliberately separate from [`create_collector`]: constructing
/// actions must never pay for sampler construction (sysinfo warmup, CPU
/// topology probing, SMBIOS parsing). GUI startup uses this and defers the
/// collector to the engine thread.
pub fn create_actions() -> Box<dyn actions::PlatformActions> {
    #[cfg(target_os = "windows")]
    {
        Box::new(win::create_actions())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::create_actions())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::create_actions())
    }
}

/// Create an inert action backend for `--mock` mode.
pub fn create_mock_actions() -> Box<dyn actions::PlatformActions> {
    Box::new(actions::MockActions)
}

/// Keep the UI/service control plane responsive when heavy CPU or memory
/// workloads saturate the machine.
///
/// Windows raises the process to `ABOVE_NORMAL_PRIORITY_CLASS`, disables
/// Windows 11 EcoQoS/power throttling for the process and control thread, and
/// raises the calling thread to `THREAD_PRIORITY_ABOVE_NORMAL`.
/// Linux performs a best-effort `setpriority(PRIO_PROCESS, 0, -5)` when
/// permitted by `RLIMIT_NICE` or root privileges and ignores permission errors.
pub fn prioritize_control_plane() {
    #[cfg(target_os = "windows")]
    win::prioritize_control_plane();
    #[cfg(target_os = "linux")]
    linux::prioritize_control_plane();
}

/// Immediately restore the sampling thread's active priority without waiting
/// for an in-flight sampling tick to return.
pub fn wake_sampler_priority() {
    #[cfg(target_os = "windows")]
    win::wake_sampler_priority();
}

/// Build only the system collector.
pub fn create_collector() -> Box<dyn tm_core::engine::SystemCollector> {
    #[cfg(target_os = "windows")]
    {
        Box::new(win::create_collector())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::create_collector())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::create_collector())
    }
}

/// Sub-pixel (`ClearType`) text-rendering parameters for the current display.
///
/// Windows reports the user's font-smoothing choice and their per-monitor `cttune.exe`
/// calibration. Linux reads the desktop's effective fontconfig `antialias`, `rgba` and
/// `lcdfilter` values. Other platforms report "off". Sub-pixel rendering is only correct
/// when our pixels map one-to-one onto the panel's, so this is a capability query rather
/// than a preference.
pub mod text_rendering {
    /// Which LCD FIR filter the desktop asked for.
    ///
    /// This mirrors fontconfig's `lcdfilter` values without making `tm-platform`
    /// depend on epaint. `tm-ui` maps it to the fork's concrete filter tables.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum LcdFilterChoice {
        /// Platform did not specify an explicit LCD filter (Windows, macOS, or Linux
        /// Fontconfig without an explicit `lcdfilter` setting). Allows smoothing profiles
        /// like `Sharp` to choose the best filter table for the profile.
        #[default]
        PlatformDefault,
        /// Explicit Fontconfig `lcdfilter: default` (FreeType's 5-tap default filter).
        Default,
        /// FreeType's light LCD filter.
        Light,
        /// The legacy ClearType-style filter.
        Legacy,
        /// No LCD filtering.
        None,
    }

    /// Which hinting style the desktop asked for (Linux Fontconfig `hinting` / `hintstyle`).
    ///
    /// `Default` means the platform did not specify an explicit Fontconfig override (e.g.
    /// Windows or macOS), so `tm-ui` applies its own smoothing preset.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum HintStyleChoice {
        #[default]
        Default,
        None,
        Slight,
        Medium,
        Full,
    }

    /// Plain data, deliberately free of any platform type so the renderer and the egui
    /// fork stay platform-independent.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Params {
        pub enabled: bool,
        pub bgr: bool,
        /// Gamma of the alpha correction. `1.0` means the platform blends text plainly.
        pub gamma: f32,
        /// Contrast boost for sub-pixel text.
        pub contrast: f32,
        /// Contrast boost for grayscale text. Windows keeps it apart from `contrast`.
        pub grayscale_contrast: f32,
        pub cleartype_level: f32,
        pub lcd_filter: LcdFilterChoice,
        pub hint_style: HintStyleChoice,
    }

    impl Default for Params {
        fn default() -> Self {
            Self {
                enabled: false,
                bgr: false,
                gamma: 1.8,
                contrast: 0.5,
                grayscale_contrast: 1.0,
                cleartype_level: 1.0,
                lcd_filter: LcdFilterChoice::PlatformDefault,
                hint_style: HintStyleChoice::Default,
            }
        }
    }

    /// Cheap identity of the window's current monitor placement.
    ///
    /// The window rectangle makes same-sized moves visible, while the monitor handle,
    /// monitor rectangle and effective DPI cover topology and scaling changes. A caller
    /// can compare this every frame and only run the more expensive monitor-policy query
    /// when it changes.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct WindowPlacementKey {
        /// Outer window rectangle in physical pixels.
        pub window_rect: [i32; 4],
        /// Current monitor identity chosen by the window system.
        pub monitor: isize,
        /// Full rectangle of the current monitor in physical pixels.
        pub monitor_rect: [i32; 4],
        /// Effective DPI reported for the window.
        pub effective_dpi: u32,
    }

    /// Query the display showing `hwnd` (or the primary display when `None`).
    ///
    /// **Only valid once a window exists** -- one of the gates depends on DPI awareness,
    /// which winit sets while building its event loop.
    #[cfg(target_os = "windows")]
    pub fn query(hwnd: Option<isize>) -> Params {
        convert(crate::win::text_rendering::query(hwnd))
    }

    /// Cheap placement/monitor/DPI identity for change detection.
    #[cfg(target_os = "windows")]
    pub fn window_placement_key(hwnd: isize) -> Option<WindowPlacementKey> {
        crate::win::text_rendering::window_placement_key(hwnd)
    }

    /// Non-Windows platforms have no per-window monitor policy.
    #[cfg(not(target_os = "windows"))]
    pub fn window_placement_key(_hwnd: isize) -> Option<WindowPlacementKey> {
        None
    }

    /// Blend parameters only, without the validity gates. Safe to call before a window
    /// exists; ignore `enabled` on the result.
    #[cfg(target_os = "windows")]
    pub fn blend_params(hwnd: Option<isize>) -> Params {
        convert(crate::win::text_rendering::blend_params(hwnd))
    }

    #[cfg(target_os = "windows")]
    fn convert(p: crate::win::text_rendering::TextRenderingParams) -> Params {
        Params {
            enabled: p.enabled,
            bgr: p.bgr,
            gamma: p.gamma,
            contrast: p.contrast,
            grayscale_contrast: p.grayscale_contrast,
            cleartype_level: p.cleartype_level,
            lcd_filter: LcdFilterChoice::PlatformDefault,
            hint_style: HintStyleChoice::Default,
        }
    }

    /// Linux: follow the desktop's fontconfig text settings.
    ///
    /// `fc-match -v` reports the user's effective fontconfig values, including
    /// per-user files and environment overrides. Only horizontal `rgba=rgb|bgr`
    /// with antialiasing enabled can use per-channel coverage; unknown, vertical,
    /// none and malformed values fail closed to grayscale. `lcdfilter` selects the
    /// fork's matching FIR weights.
    #[cfg(target_os = "linux")]
    pub fn query(_hwnd: Option<isize>) -> Params {
        crate::fontconfig_text::query()
    }

    /// Linux: the same fontconfig blend signal; safe before a window exists.
    #[cfg(target_os = "linux")]
    pub fn blend_params(_hwnd: Option<isize>) -> Params {
        crate::fontconfig_text::query()
    }

    /// Other platforms: sub-pixel rendering is off.
    ///
    /// The rasterizer and blend path are platform-independent, so enabling
    /// this elsewhere is a matter of finding the equivalent signal. Guessing
    /// wrong looks worse than grayscale.
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    pub fn query(_hwnd: Option<isize>) -> Params {
        Params::default()
    }

    /// Other platforms: the neutral defaults.
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    pub fn blend_params(_hwnd: Option<isize>) -> Params {
        Params::default()
    }
}

/// Trusted, bounded Fontconfig process helpers.
#[cfg(target_os = "linux")]
pub mod fontconfig {
    /// Resolve a generic family through the same absolute, validated `fc-match` path used
    /// by the text-policy query.
    pub fn match_file(pattern: &str) -> Option<String> {
        crate::fontconfig_text::match_file(pattern)
    }

    /// Resolve a generic family to both its canonical file path and TrueType collection
    /// face index (`%{index}`), so `.ttc` collections load the exact matched face.
    pub fn match_face(pattern: &str) -> Option<(String, u32)> {
        crate::fontconfig_text::match_face(pattern)
    }
}

/// Windows taskbar performance monitor (`UpdateLayeredWindow` + software Direct2D).
/// Non-Windows hosts expose a zero-cost stub so callers stay cross-platform.
pub mod taskbar_monitor {
    #[cfg(not(target_os = "windows"))]
    use std::sync::Arc;
    use tm_core::settings::{Settings, TaskbarColorMode, TaskbarNetUnit};

    #[derive(Debug, Clone, PartialEq)]
    pub struct Config {
        pub enabled: bool,
        pub show_cpu: bool,
        pub show_ram: bool,
        pub show_network: bool,
        pub show_disk: bool,
        /// Mount points selected for the disk metric, in display order.
        /// Empty follows the system volume.
        pub disk_volumes: Vec<String>,
        pub font_family: String,
        pub font_size: f32,
        pub net_unit_bits: bool,
        pub net_unit_mode: TaskbarNetUnit,
        pub color_mode: TaskbarColorMode,
        pub custom_color: [u8; 3],
        pub menu_open_label: String,
        pub menu_settings_label: String,
        pub menu_exit_label: String,
        pub menu_dark: bool,
    }

    impl Default for Config {
        fn default() -> Self {
            Self {
                enabled: false,
                show_cpu: true,
                show_ram: true,
                show_network: true,
                show_disk: false,
                disk_volumes: Vec::new(),
                font_family: "Segoe UI".into(),
                font_size: 9.0,
                net_unit_bits: false,
                net_unit_mode: TaskbarNetUnit::Auto,
                color_mode: TaskbarColorMode::Auto,
                custom_color: [255, 255, 255],
                menu_open_label: tm_core::APP_NAME.into(),
                menu_settings_label: "Settings".into(),
                menu_exit_label: "Exit".into(),
                menu_dark: true,
            }
        }
    }

    impl Config {
        pub fn from_settings(
            s: &Settings,
            menu_open_label: String,
            menu_settings_label: String,
            menu_exit_label: String,
            menu_dark: bool,
        ) -> Self {
            Self {
                enabled: s.taskbar_monitor_enabled,
                show_cpu: s.taskbar_show_cpu,
                show_ram: s.taskbar_show_ram,
                show_network: s.taskbar_show_network,
                show_disk: s.taskbar_show_disk,
                disk_volumes: s.taskbar_disk_volumes.clone(),
                font_family: s.taskbar_font_family.clone(),
                font_size: s.taskbar_font_size,
                net_unit_bits: s.taskbar_net_unit_bits,
                net_unit_mode: s.taskbar_net_unit_mode,
                color_mode: s.taskbar_color_mode,
                custom_color: s.taskbar_custom_color,
                menu_open_label,
                menu_settings_label,
                menu_exit_label,
                menu_dark,
            }
        }

        /// Compare against `Settings` and borrowed labels without allocating.
        pub fn matches_settings(
            &self,
            s: &Settings,
            menu_open_label: &str,
            menu_settings_label: &str,
            menu_exit_label: &str,
            menu_dark: bool,
        ) -> bool {
            self.enabled == s.taskbar_monitor_enabled
                && self.show_cpu == s.taskbar_show_cpu
                && self.show_ram == s.taskbar_show_ram
                && self.show_network == s.taskbar_show_network
                && self.show_disk == s.taskbar_show_disk
                && self.disk_volumes == s.taskbar_disk_volumes
                && self.font_family == s.taskbar_font_family
                && self.font_size == s.taskbar_font_size
                && self.net_unit_bits == s.taskbar_net_unit_bits
                && self.net_unit_mode == s.taskbar_net_unit_mode
                && self.color_mode == s.taskbar_color_mode
                && self.custom_color == s.taskbar_custom_color
                && self.menu_open_label == menu_open_label
                && self.menu_settings_label == menu_settings_label
                && self.menu_exit_label == menu_exit_label
                && self.menu_dark == menu_dark
        }
    }

    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct DiskMetric {
        pub mount: String,
        pub free_bytes: Option<u64>,
        pub total_bytes: Option<u64>,
    }

    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct Metrics {
        pub cpu_pct: Option<f32>,
        pub ram_pct: Option<f32>,
        pub net_sent_bps: Option<f64>,
        pub net_recv_bps: Option<f64>,
        pub disks: Vec<DiskMetric>,
    }

    impl Metrics {
        pub fn from_snapshot(snap: &tm_core::model::Snapshot) -> Self {
            Self::from_snapshot_impl(snap, Some(&[]))
        }

        pub fn from_snapshot_for_volumes(
            snap: &tm_core::model::Snapshot,
            selections: &[String],
        ) -> Self {
            Self::from_snapshot_impl(snap, Some(selections))
        }

        #[cfg(target_os = "windows")]
        pub(crate) fn from_snapshot_without_disks(snap: &tm_core::model::Snapshot) -> Self {
            Self::from_snapshot_impl(snap, None)
        }

        fn from_snapshot_impl(
            snap: &tm_core::model::Snapshot,
            selections: Option<&[String]>,
        ) -> Self {
            let ram_pct = if snap.memory.total_bytes > 0 {
                let pct =
                    (snap.memory.used_bytes as f64 / snap.memory.total_bytes as f64 * 100.0) as f32;
                pct.is_finite().then_some(pct)
            } else {
                None
            };
            let mut has_net = false;
            let mut sent = 0.0f64;
            let mut recv = 0.0f64;
            for n in &snap.networks {
                if n.kind == "Loopback" {
                    continue;
                }
                has_net = true;
                sent += n.sent_bps;
                recv += n.recv_bps;
            }
            let selected = match selections {
                Some([]) => vec![system_volume_mount()],
                Some(selections) => selections.to_vec(),
                None => Vec::new(),
            };
            let mut disks = Vec::with_capacity(selected.len());
            let mut seen = Vec::new();
            for mount in selected {
                let key = volume_key(&mount);
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key.clone());
                let volume = if key.is_empty() {
                    None
                } else {
                    snap.volumes
                        .iter()
                        .find(|volume| volume_key(&volume.mount) == key)
                };
                let (free_bytes, total_bytes) = match volume {
                    Some(volume) if volume.total_bytes > 0 => {
                        (Some(volume.free_bytes), Some(volume.total_bytes))
                    }
                    _ => (None, None),
                };
                disks.push(DiskMetric {
                    mount: volume.map_or(mount, |volume| volume.mount.clone()),
                    free_bytes,
                    total_bytes,
                });
            }
            Self {
                cpu_pct: (snap.cpu.utilization_pct_available
                    && snap.cpu.utilization_pct.is_finite())
                .then_some(snap.cpu.utilization_pct),
                ram_pct,
                net_sent_bps: (has_net && sent.is_finite()).then_some(sent),
                net_recv_bps: (has_net && recv.is_finite()).then_some(recv),
                disks,
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn system_volume_mount() -> String {
        if let Ok(drive) = std::env::var("SystemDrive") {
            let drive = drive.trim().trim_end_matches(['\\', '/']);
            if drive.len() == 2
                && drive.as_bytes()[0].is_ascii_alphabetic()
                && drive.as_bytes()[1] == b':'
            {
                return format!("{}\\", drive);
            }
        }
        if let Ok(root) = std::env::var("SystemRoot") {
            let bytes = root.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return format!("{}\\", &root[..2]);
            }
        }
        String::new()
    }

    #[cfg(not(target_os = "windows"))]
    fn system_volume_mount() -> String {
        "/".into()
    }

    fn volume_key(value: &str) -> String {
        let value = value.trim();
        if value.is_empty() {
            return String::new();
        }
        let trimmed = value.trim_end_matches(['\\', '/']);
        let normalized = if trimmed.is_empty() { value } else { trimmed };
        #[cfg(target_os = "windows")]
        {
            normalized.to_ascii_lowercase()
        }
        #[cfg(not(target_os = "windows"))]
        {
            normalized.to_string()
        }
    }

    /// Short display label for a mount point (`C:\\` becomes `C:`).
    pub fn volume_label(mount: &str) -> String {
        let mount = mount.trim();
        if mount.len() >= 2
            && mount.as_bytes()[0].is_ascii_alphabetic()
            && mount.as_bytes()[1] == b':'
        {
            return mount[..2].to_string();
        }
        if mount.is_empty() {
            return String::new();
        }
        let trimmed = mount.trim_end_matches(['\\', '/']);
        if trimmed.is_empty() {
            mount.to_string()
        } else {
            trimmed.to_string()
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Action {
        /// The mouse button went down on the display, so `OpenMain` is likely to follow.
        PrepareMain,
        OpenMain,
        OpenSettings,
        Exit,
    }

    #[cfg(target_os = "windows")]
    pub use crate::win::taskbar_monitor::TaskbarMonitorHandle;

    #[cfg(not(target_os = "windows"))]
    pub struct TaskbarMonitorHandle;

    #[cfg(not(target_os = "windows"))]
    impl TaskbarMonitorHandle {
        pub fn new(_callback: Arc<dyn Fn(Action) + Send + Sync>) -> Self {
            Self
        }
        pub fn new_with_visibility_notifier(
            _callback: Arc<dyn Fn(Action) + Send + Sync>,
            _visibility_notifier: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            Self
        }
        pub fn is_visible(&self) -> bool {
            false
        }
        pub fn set_config(&self, _config: Config) {}
        pub fn set_config_with_snapshot(&self, _config: Config, _snap: &tm_core::model::Snapshot) {}
        pub fn update_metrics(&self, _metrics: Metrics) {}
        pub fn update_metrics_from_snapshot(&self, _snap: &tm_core::model::Snapshot) {}
        pub fn request_refresh(&self) {}
        pub fn shutdown(&self) {}
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tm_core::model::{DiskInfo, NetworkInfo, Snapshot, VolumeInfo};

        #[test]
        fn metrics_from_snapshot_excludes_loopback_and_handles_missing_ram() {
            let mut snap = Snapshot::default();
            snap.cpu.utilization_pct_available = true;
            snap.cpu.utilization_pct = 24.5;
            snap.memory.total_bytes = 0;
            snap.networks.push(NetworkInfo {
                name: "lo".into(),
                kind: "Loopback".into(),
                recv_bps: 99_999.0,
                sent_bps: 99_999.0,
                ..Default::default()
            });

            let m = Metrics::from_snapshot(&snap);
            assert_eq!(m.cpu_pct, Some(24.5));
            assert_eq!(m.ram_pct, None);
            assert_eq!(m.net_recv_bps, None);
            assert_eq!(m.net_sent_bps, None);

            snap.memory.total_bytes = 1000;
            snap.memory.used_bytes = 400;
            snap.networks.push(NetworkInfo {
                name: "eth0".into(),
                kind: "Ethernet".into(),
                recv_bps: 1200.0,
                sent_bps: 300.0,
                ..Default::default()
            });
            snap.networks.push(NetworkInfo {
                name: "wlan0".into(),
                kind: "Wi-Fi".into(),
                recv_bps: 800.0,
                sent_bps: 200.0,
                ..Default::default()
            });

            let m2 = Metrics::from_snapshot(&snap);
            assert_eq!(m2.ram_pct, Some(40.0));
            assert_eq!(m2.net_recv_bps, Some(2000.0));
            assert_eq!(m2.net_sent_bps, Some(500.0));

            snap.cpu.utilization_pct = f32::NAN;
            snap.networks[1].recv_bps = f64::NAN;
            let m3 = Metrics::from_snapshot(&snap);
            assert_eq!(m3.cpu_pct, None);
            assert_eq!(m3.net_recv_bps, None);
            assert_eq!(m3.net_sent_bps, Some(500.0));
        }

        #[test]
        fn disk_metrics_select_multiple_volumes_not_aggregated_physical_disks() {
            let mut snap = Snapshot::default();
            snap.disks.push(DiskInfo {
                mount: "C:\\".into(),
                total_bytes: 3_000,
                free_bytes: 1_000,
                ..Default::default()
            });
            snap.volumes = vec![
                VolumeInfo {
                    mount: "C:\\".into(),
                    total_bytes: 1_000,
                    free_bytes: 900,
                },
                VolumeInfo {
                    mount: "D:\\".into(),
                    total_bytes: 2_000,
                    free_bytes: 100,
                },
            ];

            // Drive letters are case-insensitive on Windows, while POSIX
            // mount points remain case-sensitive on other hosts.
            #[cfg(target_os = "windows")]
            let selections = vec![
                "c:".to_string(),
                "D:\\".to_string(),
                "E:\\".to_string(),
                "d:".to_string(),
            ];
            #[cfg(not(target_os = "windows"))]
            let selections = vec![
                "C:\\".to_string(),
                "D:\\".to_string(),
                "E:\\".to_string(),
                "D:\\".to_string(),
            ];
            let metrics = Metrics::from_snapshot_for_volumes(&snap, &selections);
            assert_eq!(metrics.disks.len(), 3, "equivalent mounts are deduplicated");
            assert_eq!(metrics.disks[0].mount, "C:\\");
            assert_eq!(metrics.disks[0].total_bytes, Some(1_000));
            assert_eq!(metrics.disks[0].free_bytes, Some(900));
            assert_eq!(metrics.disks[1].mount, "D:\\");
            assert_eq!(metrics.disks[1].total_bytes, Some(2_000));
            assert_eq!(metrics.disks[1].free_bytes, Some(100));
            assert_eq!(metrics.disks[2].mount, "E:\\");
            assert_eq!(metrics.disks[2].total_bytes, None);
            assert_eq!(metrics.disks[2].free_bytes, None);

            snap.volumes[1].total_bytes = 0;
            let unknown = Metrics::from_snapshot_for_volumes(&snap, &selections[1..2]);
            assert_eq!(unknown.disks[0].total_bytes, None);
            assert_eq!(unknown.disks[0].free_bytes, None);
            assert_eq!(volume_label("C:\\"), "C:");
            assert_eq!(volume_label("/mnt/data/"), "/mnt/data");
        }

        #[cfg(target_os = "windows")]
        #[test]
        fn automatic_disk_metrics_use_the_system_volume() {
            let mount = system_volume_mount();
            assert!(!mount.is_empty(), "Windows must expose a system drive");
            let snap = Snapshot {
                volumes: vec![VolumeInfo {
                    mount,
                    total_bytes: 1_000,
                    free_bytes: 250,
                }],
                ..Default::default()
            };
            let metrics = Metrics::from_snapshot(&snap);
            assert_eq!(metrics.disks.len(), 1);
            assert_eq!(metrics.disks[0].total_bytes, Some(1_000));
            assert_eq!(metrics.disks[0].free_bytes, Some(250));
        }

        #[test]
        fn allocator_tuning_and_trim_hooks_are_safe() {
            crate::tune_process_allocator();
            crate::trim_process_memory();
            let _ = crate::xdg_icons::prune_transient_caches();
            crate::xdg_icons::release_transient_caches();
        }
    }
}
