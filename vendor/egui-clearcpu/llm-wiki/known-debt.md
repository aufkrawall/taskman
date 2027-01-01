# Known Limitations

Last verified: 2026-12-24

- **Software renderer: one window.** Child viewports are logged and ignored (`FORK.md` #4).
- **Software renderer: no screenshots,** and no cut, copy and paste viewport commands. The callback of
  `ViewportCommand::Screenshot` never runs. Pasting with the keyboard works.
- **Patched winit.** Two fixes are only complete with the winit patches in
  [TaskMan](https://github.com/aufkrawall/taskman/blob/main/vendor/winit/TASKMAN-FORK.md): the
  raw-input filter on Wayland and X11 (#9) and never presenting a hidden Wayland window (#18).
  With stock winit, the fork builds and runs, but these two cases behave as described there.
- **GPU LCD text on sRGB targets assumes a background.** Fixed-function blending cannot read the
  pixel below. `Unorm` targets do not need to know it. See `render-pipeline.md`.
- **One sub-pixel layout per app.** The mode is global, so monitors with different stripe orders
  cannot be served at the same time.
- **GPU coverage is manual.** The hardware suite passed on NVIDIA with D3D12 and Vulkan on
  2026-12-24. AMD, Intel and native Linux Vulkan drivers have not been measured.
- **macOS is not tested.** The software renderer has been type-checked there, but not
  run.
- **Generic eframe cases not covered by the hidden-window work (#16):** an app that keeps a clone of
  `RenderState` keeps the device, and so does `WgpuSetup::Existing`. Hidden immediate viewports and
  hard device loss are not handled either.
