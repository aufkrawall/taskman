mod app_icon;
mod epi_integration;
mod event_loop_context;
pub mod run;

// CLEARCPU: the CPU renderer.
#[cfg(all(feature = "software", target_os = "windows"))]
mod display_clock;
#[cfg(feature = "software")]
mod frame_pacer;
#[cfg(feature = "software")]
mod software_integration;
#[cfg(all(feature = "software", target_os = "windows"))]
mod swap_chain;
#[cfg(feature = "software")]
pub(crate) use software_integration::software_frame_stats_take;

#[cfg(target_os = "macos")]
pub(crate) mod macos;

/// File storage which can be used by native backends.
#[cfg(feature = "persistence")]
pub mod file_storage;

pub(crate) mod winit_integration;

#[cfg(feature = "glow")]
mod glow_integration;

#[cfg(feature = "wgpu_no_default_features")]
mod wgpu_integration;
