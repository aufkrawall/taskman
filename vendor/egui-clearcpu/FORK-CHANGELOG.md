# Fork changelog

Changes of this fork relative to upstream egui. Upstream's own changes are in
[CHANGELOG.md](CHANGELOG.md). Tags are named `<egui release>-clearcpu.<n>`.

## 0.38.1-clearcpu.15 - 2026-12-30

### Added

- **Transparent windows** can show a system backdrop through the CPU renderer on Windows
  and Wayland. With subpixel text enabled, CPU and wgpu keep LCD edges on opaque panels
  and use grayscale wherever the compositor contributes to a glyph's background.
- **Subpixel text without dual-source blending** works on Windows and Linux wgpu
  devices by drawing the font atlas once per color channel.

## 0.38.1-clearcpu.14 - 2026-12-29

### Added

- **Guide for Windows apps:** [The CPU renderer in Windows apps](docs/cpu-renderer-on-windows.md)
  explains how to get native looking text and smooth scrolling, and what does not work.

### Fixed

- **CPU renderer, tearing of small windows on Windows:** Windows below 1.5 million pixels could still
  show parts of two pictures together now and then. All windows now get finished pictures through a
  swap chain. A small window takes about 1 MB more memory for this.
- **CPU renderer, windows shown again on Windows:** A large window could show parts of two pictures
  together right after it had been hidden or covered by another window. A picture is now only written
  once Windows is done with the one before. If input arrives faster than the display refreshes, its
  effect can be visible up to one refresh later than before.

## 0.38.1-clearcpu.13 - 2026-12-28

### Improved

- **CPU renderer, large windows:** Up to four threads paint a frame in which much has changed, for
  example a scrolled list. In a window that fills a 4K display, painting takes about half as long.
  Small changes are still painted by one thread. `Painter::set_max_threads` limits their number.

### Fixed

- **CPU renderer, tearing on Windows:** Scrolling could show parts of the old and the new picture
  together, because Windows can read a window while a picture is copied to it. All changes are now
  copied at once, and large windows get finished pictures through a swap chain. That needs neither
  the graphics driver nor a change in the app. A window that fills a 4K display takes about 65 MB
  more memory for this.

## 0.38.1-clearcpu.12 - 2026-12-28

### Improved

- **CPU renderer, smooth motion on Windows:** Scrolling, dragging and animations draw exactly one frame
  per refresh of the monitor that the window is on, and always at the same moment of it. Before,
  they followed a timer that drifted against the display, and a dragged scroll bar drew up to several
  frames per refresh. This was visible as stutter, mostly on fast displays.
- **CPU renderer, scrolled text on Windows:** A changed area reaches the window in one piece. Windows
  could show it half updated before, with text in its old and its new place.
- **Mouse wheel:** Scrolling glides evenly while the wheel turns instead of jumping ahead with every
  notch, and looks the same at every refresh rate. A notch still ends after about 0.1 seconds.

### Changed

- **CPU renderer, input on X11:** While something is animated, a turn of the wheel waits for the next
  display refresh again, like a mouse move. Key presses and clicks are still shown at once.

## 0.38.1-clearcpu.11 - 2026-12-27

### Improved

- **CPU renderer, frame limit on Windows:** Animations such as a spinner or a fading scroll bar draw
  one frame per display refresh instead of as many as the CPU allows. A spinner on a 144 Hz display
  went from about 3,900 to 144 frames per second and no longer keeps a CPU core busy. Key presses,
  clicks and other input are still shown at once.
- **CPU renderer, input on X11:** The first frame after a key press, a click or a turn of the wheel no
  longer waits for the next display refresh while something is animated. Covered by unit tests, but
  not tried on a real X11 desktop yet.

## 0.38.1-clearcpu.10 - 2026-12-27

### Changed

- **Development builds:** Reverted the build I/O change of `0.38.1-clearcpu.9`, which was not meant to
  be released: the dev profile's debug records, the layout of the integration tests and the gate are
  as in `0.38.1-clearcpu.8` again. The library code is the same as in `0.38.1-clearcpu.9`.

## 0.38.1-clearcpu.9 - 2026-12-27

### Fixed

- **CPU renderer, Windows:** Painting a frame waits until GDI has finished presenting the previous
  one, as Windows requires for bitmaps that a program writes to directly. Without this, a present
  still queued in GDI could have shown parts of the next frame.

### Improved

- **Development builds:** Smaller debug records and two shared integration test binaries reduce
  disk writes and linking work. Use `--test suite` with a module filter for individual suites.
  The gate supports optional build measurements and reduced-write checks. A separate cache tool
  previews old incremental builds before pruning.

## 0.38.1-clearcpu.8 - 2026-12-25

### Fixed

- **CPU renderer, macOS presentation and `softbuffer` double-acquire:** `FrameBuffer::present_rects`
  now consumes and presents the exact buffer that was painted into rather than calling
  `surface.buffer_mut()` a second time. On macOS (`softbuffer` CoreGraphics), the second call
  allocated a fresh zeroed buffer and presented an all-black window; on X11/Wayland it performed a
  redundant buffer acquisition.
- **CPU renderer, damage recovery after failed presents:** `DamageTracker::forget_last_frame`
  (`Painter::forget_unpresented_frame`) now invalidates cached tile hashes and history whenever the
  dropped frame had non-empty changes, preventing stale regions on subsequent frames.
- **CPU renderer, additive uniform fills and triangles:** `raster::triangle_impl` and
  `span::{fast_rect, fast_line, fast_textured_rect, fast_rect_interior_split}` now check
  `Color32::TRANSPARENT` instead of `a() == 0`, so additive premultiplied fills
  (`Color32::from_rgb_additive`) render identically on fast and slow paths instead of being dropped.
- **CPU renderer, text curve cache and edge-case guards:** `Painter::paint_text` invalidates its
  hoisted color-curve slot across fallback glyph blits and triangle draws so >16 mixed upright and
  italic colors cannot read an evicted curve slot; `fast_rect` and `fast_textured_rect` fall back to
  the tessellator when `feathering_size_in_pixels > 1.0`; `raster::triangle_impl` skips non-finite
  vertices; `text.rs` clamps glyph atlas offsets in `i64`; `target.rs` computes full-fill pixel
  counts in `usize`; `fast_rect_interior_split` guards post-scale coordinates before `i32` casts;
  and `TextureStore::set` bumps the font-atlas generation when `TextureOptions` change on a partial
  update.
- **Software `eframe` integration reliability and parity:** Frame 1 surface/resize/buffer/present
  failures no longer reveal an unpainted window or bypass the 50 ms retry backoff; custom cursors
  are forwarded via `handle_platform_output_with_event_loop`; windows revealed during
  `App::logic` schedule a redraw instead of invoking `App::logic` twice in one turn; `Occluded`
  transitions schedule a pass so hidden-window residency timers start promptly; and enabling
  `eframe/software` no longer breaks `wasm32` compilation.
- **Input pacing, desktop drag tracking, and multi-viewport hover:** `egui-winit` now tracks
  pressed desktop mouse buttons via a bitmask so drags are treated as active input without enabling
  touch simulation; `InputPacing::on_frame` updates the pointer throttle when a trailing move frame
  runs; and `HoverCache` / `set_pointer_stable_rect` / `Context::hit_test_last_pass_for` are scoped
  per `ViewportId` instead of always querying `ViewportId::ROOT`.
- **Modal keyboard focus and AccessKit reparenting:** `Focus::end_pass` partitions focusable widgets
  against the finalized top modal layer and layer z-order so nested modals and Shift+Tab wrapping
  from the first modal widget stay clamped inside the active modal (while keeping popups above it
  reachable); `Context::register_accesskit_parent` guards self-parenting and resolves to the nearest
  existing ancestor so existing nodes are never orphaned.
- **WGPU texture snapshot sync and surface handling:** `egui-wgpu` now records texture uploads and
  frees in lockstep with draining `textures_delta.{set,free}` so early returns cannot desynchronize
  `TextureSnapshots`; `Painter::prepare` falls back to a normal surface if a topmost probe fails;
  `present_clear` marks `Suboptimal` surfaces for reconfigure; and `Renderer::new` initializes
  `previous_uniform_buffer_content` to the exact initial uniform state.
- **Text option `NaN` handling and blend-only updates:** `apply_cleartype_level` treats `NaN` as
  full coverage instead of zeroing channels; `Fonts::begin_pass` updates blend-only `TextOptions`
  (`Rgb` <-> `Bgr`, `text_gamma`, `text_contrast`, `text_grayscale_contrast`) in place without
  rebuilding the font atlas or clearing cached galleys, and treats `NaN` consistently to prevent
  per-frame atlas rebuilds.

### Improved

- **Glyph rasterization scratch memory:** `FontFace` now uses a local `vello_cpu::Resources` for
  `color_fonts` rasterization (avoiding permanent thread-local retention of a 4096×4096 glyph atlas)
  and releases oversized thread-local `RenderContext`/`Pixmap` buffers after unusually large glyphs.
- **Fork quality gate:** `scripts/check_fork.py` now also checks `eframe` with all three native
  renderers (`software,wgpu,glow`), `epaint` with `color_fonts`, and `eframe` on
  `wasm32-unknown-unknown` when that target is installed.

## 0.38.1-clearcpu.7 - 2026-12-25

### Fixed

- **CPU renderer, `MAX_BUFFER_AGE` damage history:** `DamageTracker::plan` no longer evicts the
  oldest history entry before ORing `buffer_age - 1` prior frames, preventing stale tiles on
  age-`MAX_BUFFER_AGE` swapchain buffers.
- **CPU renderer, additive blending and bounds guards:** `span::blend_uniform_span`, `span::fill`,
  and textured-rect blitters preserve additive premultiplied colors (`a == 0` with non-zero RGB)
  instead of skipping them; `coalesce_dirty_rects` caps pairwise merging at 64 strips to prevent
  cubic blowup on scattered frames; and `fast_textured_rect` / `fast_rect_interior_split` guard
  against extreme coordinates, UVs, and stroke widths.
- **AccessKit atomic mirror synchronization:** `Context::enable_accesskit` and `disable_accesskit`
  now update the atomic mirrors while holding the `Context` write lock with `Release`/`Acquire`
  ordering, preventing concurrent enable/disable calls from desynchronizing `is_accesskit_enabled`.

## 0.38.1-clearcpu.6 - 2026-12-25

### Improved

- **CPU renderer, damage coalescing and fast paths:** widely separated dirty regions (such as
  sidebar cards and a chart edge) now merge greedily by minimum wasted area instead of collapsing
  into one full-window bounding box; leading opaque panels skip redundant background clears;
  axis-aligned integer-width line segments, non-atlas textured rectangles (icons), and large
  rounded/stroked rectangle interiors take dedicated fast paths instead of full-area triangle
  rasterization; and all remaining libm rounding calls, per-frame tessellator rebuilds, and
  per-frame damage-history allocations are removed.
- **CPU renderer, blending and text blitting:** translucent fills and uniform triangles share a
  4-pixel auto-vectorizable integer SWAR blender; text blitting hoists curve lookups per color run,
  walks standard 4-vertex glyph quads directly, uses a single 256-byte table for achromatic LCD
  text, and uses divide-free integer blending for opaque LCD and grayscale glyphs.
- **Text layout, glyph rasterization, and AccessKit overhead:** `FontsView::layout` /
  `layout_no_wrap` cache hits no longer allocate `Vec<LayoutSection>`; glyph rasterization reuses
  per-thread `vello_cpu` and `kurbo::BezPath` scratch buffers and filters RGBA alpha in place; and
  AccessKit queries skip acquiring the `Context` lock while AccessKit is disabled.
- **GPU renderer startup:** `egui-wgpu` now creates the `egui.wgsl` shader module in parallel with
  the LCD pipeline and compiles the `clear.wgsl` pipeline lazily only when a frame emits
  `Primitive::Clear`.

## 0.38.1-clearcpu.5 - 2026-12-24

### Improved

- **Text like Windows' own:** sub-pixel text and `AtBlend` grayscale text use the blend formula of
  DirectWrite. With Windows' parameters, the pixels match Direct2D up to rounding.
- **GPU and CPU text match on every background:** the GPU no longer has to know the page colour.
  They now differ by at most 3 of 255 on normal (`Unorm`) surfaces; before, up to 8. This includes
  OpenGL's grayscale text.
- **Round letters:** curves in small sub-pixel text are drawn exactly. Their lines were up to a
  quarter of a pixel off.

### Changed

- **`FontColorTransferFunction::AtBlend`** replaces `PolarityGamma`. The weight of grayscale text now
  comes from `text_gamma` and the new `TextOptions::text_grayscale_contrast`.
- **`text_gamma` and `text_contrast`** now mean the same as in DirectWrite. Pass the platform's values
  unchanged. For plain blending, as in FreeType with cairo, use gamma 1 and contrast 0.
- **Removed:** `TextOptions::text_background_luma` and `text_inverse_background_luma`,
  `epaint::polarity_split`, `epaint::text_is_light`, and the separate text setters of the painters.
  Use `set_text_options`.

## 0.38.1-clearcpu.4 - 2026-12-24

### New

- **`eframe::Frame::prepare_to_show`:** an app whose window is hidden can have the GPU device and the
  pipelines created before it shows the window, for example while the mouse button is down on its tray
  icon. The first frame then follows at once. If the window stays hidden, they are released again after
  10 seconds.

### Improved

- **GPU renderer, start and restore:** the shaders compile about four times faster on D3D12 (34 ms
  instead of 148 ms on one PC). This shortens the first start, and showing a window that was hidden for
  more than 10 seconds.
- **CPU renderer, resizing on Windows:** the frame buffer is kept from one step of a resize to the
  next. In a 2240 x 1680 window that saves about 1.5 ms per step.
- **CPU renderer, hidden windows on Windows:** the frame buffer is released 10 seconds after the window
  was hidden or minimized, as on Linux: 15 MB for a window of that size.
- **Disabled and faded text:** fading a text no longer copies its layout on every frame. The CPU
  renderer also stops repainting such text while it does not change, for example the disabled entries
  of an open menu.

## 0.38.1-clearcpu.3 - 2026-12-22

### Changed

- **wgpu 31 and glow 0.18** instead of 30 and 0.17. An app that names these crates itself has to move
  along. See wgpu's changelog for its API changes.
- The recursion limit in `egui-wgpu` is gone, because wgpu 31 does not need it.

## 0.38.1-clearcpu.2 - 2026-12-22

Same upstream version as before, with fewer and smaller changes to upstream's files.

### Changed

- **wgpu API:** `RenderState::renderer` is the same field as in upstream again. Gone are
  `RenderState::ensure_renderer`, `create_without_renderer` and `supports_subpixel_text` (use
  `Renderer::supports_subpixel_text(&device)`), `Painter::ensure_renderer`, `needs_primer` and
  `subpixel_text`.
- **GPU memory:** eframe uses upstream's device limits and memory hints again. Apps that want less can
  set them in `WgpuSetupCreateNew::device_descriptor`. Vertex and index buffers no longer shrink.
- **wgpu logs:** one line for each new device and one for the pipelines replace the start-up summary
  and "Revealing the window".
- **Zoom and scroll in one frame:** if Ctrl is pressed or released between two wheel events of the same
  frame, the last state counts for both, as in upstream.

## 0.38.1-clearcpu.1 - 2026-12-22

Based on upstream's `main` of 2026-12-17: egui 0.38.1 plus newer commits
([`74e4dac7a`](https://github.com/emilk/egui/commit/74e4dac7ac472446af76e8e6ec85581bb777fdfb)).
Upstream's [CHANGELOG.md](CHANGELOG.md) lists what changed there since 0.36.1.

### Fixed

- **Start in the tray with glow:** a window the app hides in its first frame no longer appears in
  the second one.
- **Covered windows with glow:** a window behind others no longer repaints without end.

### Changed

- **Menu key:** the fork's `Key::ContextMenu` is gone. Upstream has the key now, as `Key::Menu`.
- **Removed helpers:** `Context::request_repaint_after_at_least_for` is replaced by upstream's
  `request_repaint_after_for`, and `WidgetHits` is no longer exported.
- **Software renderer:** screenshots and the viewport commands for cut, copy and paste are not
  supported. They are now logged instead of being ignored silently.

## 0.36.1-clearcpu.1 - 2026-12-22

First release as a separate repository, based on egui 0.36.1. The fork was developed inside
[TaskMan](https://github.com/aufkrawall/taskman) before.

### New

- **CPU renderer:** `eframe::Renderer::Software` (feature `software`) draws without a GPU, driver
  or shader compiler and repaints only the regions that changed. It supports the root viewport
  only.
- **Sub-pixel text:** ClearType-style text through `TextOptions::subpixel`, on the CPU renderer
  and on `egui-wgpu` devices with dual-source blending. Off by default.
- **Text weight by polarity:** `FontColorTransferFunction::PolarityGamma` keeps light-on-dark and
  dark-on-light grayscale text equally strong, in all three renderers.
- **Modal windows:** `Window::modal` blocks the UI behind a window and keeps keyboard focus
  inside it.
- **Menu key:** `Key::ContextMenu`, and popups that stay open when opened from the keyboard.
- **Label selection:** apps can read the selected label text and select a whole label.
- **AccessKit parents:** custom-painted widgets can set their accessibility parent.

### Improved

- **Mouse movement and scrolling:** repaints follow the display refresh rate instead of the event
  rate of the mouse.
- **Wheel scrolling:** a notch ends cleanly within 0.1 s instead of trailing off.
- **Window start with wgpu:** the window appears before the pipelines are compiled.
- **Hidden windows with wgpu:** surfaces are released at once and the device after 10 seconds.
- **GPU memory with wgpu:** smaller allocations and descriptor heaps, and buffers that shrink
  again.

### Fixed

- **Stuck mouse button:** a button is released, without a click, when the window loses focus or
  the mouse capture.
- **Frozen or blank windows with wgpu:** lost, zero-sized and timed-out surfaces recover.
- **Start in the tray:** a window the app hides in its first frame is no longer revealed.
- **Text selection:** right-clicking no longer clears it.
- **Text cursor:** it is visible immediately when a field gains focus.
- **Lists behind popups:** they no longer scroll while a popup is used.
- **Wayland CPU load:** the event loop no longer spins while waiting for a frame.

### Changed

- **Raw mouse motion:** eframe no longer registers for raw input, so
  `PointerState::motion()` stays `None` on Windows and X11.
- **`egui_wgpu::RenderState::renderer`:** it is now a method that returns an `Option`, because
  the renderer is created on first use.
- **Font atlas:** its width is limited to 2048 texels.
