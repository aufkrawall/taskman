# Recent Log

## 2026-12-29 - Swap chain for windows of every size, and waiting for its buffers (0.38.1-clearcpu.14)

- One `BitBlt` per frame also tears in small windows: 3 of 1,044 pictures at 1458x944 with one present per
  refresh, 10 of 1,151 with several. The limit of 1.5 million pixels rested on a measurement without
  a single torn picture. Removed; with WARP, 0 of 6,222.
- WARP writes to a buffer even while Windows reads it. A large window tore nearly each time it was shown
  again after it was hidden (49 of 1,117 pictures) or covered (21 of 662). The wait for the frame latency
  object with sync interval 1 fixes that. Three buffers without the wait still tore: 1 of 828.
- With the wait, 0 of about 18,000 pictures in all situations that were tried.
- **How it was measured:** a temporary patch wrote the number of each present into every 64th column of
  the changed area and into shared memory. Another process read the screen with the desktop duplication
  API and compared each picture with what the presents up to its highest number should have left.
- **When measuring:** the animations of hiding and minimizing scale and fade the window, which looks like
  tearing in the numbers. Turn them off (`DWMWA_TRANSITIONS_FORCEDISABLED`) and add a checksum.
- Creating the swap chain takes 10 to 18 ms, once per window and after it was hidden for a while.
- Not measured: several monitors, remote sessions, a display that is asleep, other Windows versions.

## 2026-12-28 - No tearing on Windows (0.38.1-clearcpu.13)

- Cause: `present_rects` copied changes that are far apart one by one (11 % of the scrolled frames of
  nvoxide at 2100x1380, 27 % at 2560x1440). Such a frame is torn in one of three cases.
- One `BitBlt` can tear too if it takes longer than 1 ms. In a test program with 3840x2088 pixels that
  happened to 1 to 37 % of the pictures, but in nvoxide only to 1 of 2,100, also when each frame was
  2 ms late. The reason for that difference is unknown.
- With the WARP swap chain, 1.4 instead of 1.5 ms per present, but painting takes 0.4 ms longer, and
  scrolling a maximized 4K window about 20 % more CPU cycles.

## 2026-12-28 - Several threads paint large changes (0.38.1-clearcpu.13)

- `egui_software` (`parallel.rs`): scrolled frame of 3840x2110 pixels: UI 0.8, plan 0.1, paint 3.4, copy
  0.4 ms with one thread. Paint with 2, 3, 4, 6, 8 threads: 2.1, 1.6, 1.4, 1.2, 1.1 ms. Four is the
  default, because more cost work without much gain.
- `std::thread::scope` starts the threads for each frame. A pool that keeps them would need `unsafe` or
  a dependency, and starting them is cheap enough.

## 2026-12-28 - Even motion for the CPU renderer on Windows (0.38.1-clearcpu.12)

Reported as juddering, ghosting text while scrolling on a 240 Hz OLED display. Measured at 144 Hz.

- The timer of `FramePacer` drifted: Windows reports 143 for a display that runs at 143.98 Hz. A dragged
  scroll bar was not limited at all: 25 % of the refreshes got several frames. `display_clock.rs` (#22)
  waits for the vertical blank of the window's monitor instead. Frames are now ready 2.5 to 3.2 ms after
  it, before 0.3 to 6.7 ms.
- Up to 12 separate `BitBlt` calls per frame while scrolling. Now one (`in_one_piece`).
- Each wheel notch started with a jump (22 of 60 pixels in one frame). `Glide` (#17) is even.
- **When measuring:** the window has to be the active one. With G-SYNC, another program in front can
  control the refresh; then it varied between 7 and 20 ms, whatever the test window did.
- Repaints also arrive in Windows' own loop of a window move, at the full rate.
- The judder is gone on the 240 Hz OLED display as well (seen, not measured). Not measured: several
  monitors, remote sessions. A maximized window on a fast 4K display can
  need more than one refresh per frame (about 3.6 ms at 3400x1900); it then runs at half the rate.

## 2026-12-27 - Frame limit for the CPU renderer on Windows (0.38.1-clearcpu.11)

- `eframe` (`frame_pacer.rs`, #22): the X11 slot became `FramePacer` and now covers Windows. Input opens
  the slot, so it no longer waits on X11 either (except a drag).
- "Windows is paced by `WM_PAINT`" was wrong: a spinner ran at 3,900 fps on a 144 Hz display. Now
  144 fps; key latency did not change (median 0.2 ms).
- winit's `WaitUntil` does not fire in the message loop of a window move, resize or system menu. Without
  the fallback `WM_TIMER`, an animation there dropped to the rate of other events. A margin below
  one timer tick (15.6 ms) made that timer fire before the slot and gave 147 to 151 fps.
- Not measured: X11, and other Windows versions than 11.

## 2026-12-27 - Developer build I/O change reverted (0.38.1-clearcpu.10)

- 29c34c7b6 (line tables only in the dev profile, `tests/suite/`, `build_metrics.py`, `cargo_cache.py`)
  was still unpushed when `.9` was released and went out with it by mistake. Reverted as a whole.

## 2026-12-27 - `GdiFlush` before the CPU touches the DIB (0.38.1-clearcpu.9)

- `eframe` (`software_integration.rs`): `Win32Buffer::pixels_mut` calls `GdiFlush` first. GDI batches
  per thread, so the last `BitBlt` may still have to read the bitmap; the documentation of
  `CreateDIBSection` requires the flush. Found in an audit of the fork's `unsafe` code, not as a visible
  bug. The rest of the fork's own `unsafe` was fine.

## 2026-12-25 - Full fork review fixes across all subsystems (0.38.1-clearcpu.8)

- `eframe` (`software_integration.rs`, `epi.rs`): moved `present_rects(self, ...)` onto
  `FrameBuffer` so the painted `softbuffer::Buffer` is presented directly (fixing macOS CoreGraphics
  all-black frames and redundant `buffer_mut()` on X11/Wayland); prevented Frame 1 errors from
  calling `post_rendering` or bypassing the 50 ms backoff; added `handle_platform_output_with_event_loop`,
  `RepaintNext` on reveal from `App::logic`, and `Occluded` change wakeups; gated `Renderer::Software`
  on `not(target_arch = "wasm32")`.
- `egui_software`: invalidated `DamageTracker` on non-empty `forget_last_frame`; preserved additive
  premultiplied colors (`Color32::TRANSPARENT` checks) in `raster.rs` and `span.rs`; cleared
  `cached_color` across `paint_text` fallbacks; rejected wide feathering in `fast_rect` /
  `fast_textured_rect`; added NaN vertex, `i64` atlas-clamp, `usize` fill-size, post-scale split,
  and atlas `TextureOptions` change guards.
- `egui` + `egui-winit`: added `Context::hit_test_last_pass_for` and viewport-scoped `HoverCache` /
  `stable_rect_id`; tracked desktop mouse buttons via a bitmask (`pressed_pointer_buttons`); notified
  `InputPacing::pointer` in `on_frame`; fixed `register_accesskit_parent` ancestor resolution and
  cycle/self guards; partitioned modal focus against finalized layer order in `Focus::end_pass` with
  Shift+Tab first-widget wrap.
- `egui-wgpu` + `epaint`: split `TextureSnapshots` `record_set`/`record_free` to track actual drains
  in `paint_and_update_textures`; added topmost fallback in `prepare`, `Suboptimal` reconfigure in
  `present_clear`, and exact initial `previous_uniform_buffer_content`; added `TextOptions`
  `same_atlas_contents` / `same_options` (keeping atlas & galleys warm across `Rgb <-> Bgr` and
  blend-only changes and guarding `NaN`), `apply_cleartype_level` `NaN` guard, local `Resources` for
  `color_fonts`, and oversized TLS scratch release.
- Updated `FORK.md`, `llm-wiki/{render-pipeline,repo-map,build}.md`, and `scripts/check_fork.py`
  (adding `eframe --features software,wgpu,glow`, `epaint --features color_fonts`, and optional
  `wasm32` check).

## 2026-12-25 - Review fixes for damage history, additive blending, and AccessKit atomics (0.38.1-clearcpu.7)

- `egui_software/src/damage.rs`: allocate/pop the recycled history slot from `history_pool` before
  ORing `missing_frames` and trim `history` after `push_front`, fixing dropped oldest-frame deltas
  at `buffer_age == MAX_BUFFER_AGE`; cap `coalesce_dirty_rects` pairwise merging at 64 strips to
  prevent cubic blowup on scattered frames.
- `egui_software/src/span.rs`: check `(r | g | b | a) == 0` instead of `a == 0` so additive
  premultiplied colors (`Color32::from_rgb_additive`) and additive texels blend identically to
  `raster::blend_over`; add coordinate/UV/stroke-width bounds guards to `fast_textured_rect`,
  `blit_textured_rect`, and `fast_rect_interior_split`.
- `egui/src/context.rs`: update `accesskit_enabled` / `accesskit_ever_enabled` inside the
  `Context` write lock with `Release`/`Acquire` ordering so concurrent enable/disable calls cannot
  reorder them.

## 2026-12-25 - CPU renderer fast paths, damage coalescing, text/epaint/wgpu overhead (0.38.1-clearcpu.6)

- `egui_software`: replaced the all-or-nothing `rects.len() > 6` damage-rect cliff with greedy
  min-waste pairwise merging (with overlap absorption for strict disjointness, `MAX_DIRTY_RECTS = 12`);
  bit-packed tile dirty flags and recycled `history` buffers; added leading-opaque clear elision;
  added fast paths for axis-aligned integer-width `LineSegment`s, axis-aligned non-atlas textured
  rects (1:1 + scanline-hoisted), and rounded/stroked rect interior splits (disjoint interior
  `span::fill` + tiny corner/border clips); removed remaining libm `round`/`floor`/`ceil` calls via
  `math.rs`; cached `Tessellator` and scratch vecs on `Painter`; added 4-pixel SWAR integer span
  blending (fixing `(v + 127)` vs `(v + 128)` rounding in `div_255`) shared with translucent uniform
  triangles; hoisted curve lookups per color run and specialized opaque/achromatic LCD & integer
  grayscale text blitting.
- `epaint` + `egui`: zero-`Vec<LayoutSection>` `GalleyCache::layout_simple` hit path; per-thread
  `RasterScratch` reusing `vello_cpu::RenderContext`/`Pixmap`/`Resources`/`BezPath` and direct
  stride-4 RGBA alpha LCD filtering (`filter_rgba_alpha_row`); atomic fast-path on `Context` for
  AccessKit checks when AccessKit is disabled.
- `egui-wgpu`: moved `egui.wgsl` `create_shader_module` inside `side_by_side` (now 2-way) and made
  `clear.wgsl` pipeline compilation lazy on first `Primitive::Clear`.
- Left out: multithreaded band rasterization in `egui_software` (more total CPU energy and sync
  complexity than single-threaded software paint warrants once fast paths land).

## 2026-12-24 - text matches DirectWrite (0.38.1-clearcpu.5)

- The old blend was fitted by eye, and the GPU needed an announced background for it. Microsoft has
  published the real formula in Windows Terminal. It replaces both the LCD blend and the grayscale
  exponents.
- Checked against Direct2D with TaskMan's options and Segoe UI Variable, 11-31 px at 80-300 %, both
  themes, 308 cases: 6-23 of 255 RMS, and 0.98-1.03 of its ink. Before, 24-56 and 0.98-1.19.
- Checked against FreeType with cairo, Adwaita Sans, 84 cases: 1-6 RMS where cairo's baseline is on a
  whole pixel. Elsewhere cairo shifts the text vertically by a quarter or half pixel. The fork does
  not, so 20-58 are left.
- With the right blend and positions, `vello_cpu`'s curve tolerance made up a quarter of the RMS error
  that was left in LCD text and half of it in grayscale text.
- Tried without gain: skrifa's newer ClearType scaler, the LCD hinting mode for grayscale text.
- The Glow shader is compared too, in 192 cases (GLSL 1.20 and 1.40): at most 3 of 255 off. The new
  test fails without the correction, with other colour weights, and with another contrast fade.
- Not measured: other GPUs than NVIDIA, a real Linux desktop, macOS, OpenGL ES.

## 2026-12-24 - faster shaders, preparing a hidden window (0.38.1-clearcpu.4)

- Time to show a window after 10 s in the background (D3D12): device 44 to 90 ms, pipelines 120 to
  180 ms, the rest 10 ms (FORK.md #16). FXC spent half of the pipeline time on the manual texture
  filter, which only snapshot tests use, and compiled one pipeline after the other.
- An idle device with its pipelines keeps 32 MB of video memory and 5 to 30 MB of private memory, so it
  is still released after 10 s. `Frame::prepare_to_show` brings it back early instead.
- Not used: a cache for the compiled shaders. wgpu has none for D3D12, and its own cache belongs to the
  device. Passing DXBC ourselves needs a second set of shaders.

## 2026-12-24 - faster resizing, less memory while hidden, cheaper faded text

- CPU renderer on Windows: one DIB for several steps of a resize, and none 10 s after hiding (FORK.md
  #13, #16). Measured on a Ryzen 7 5700X with a 2241 x 1680 buffer: new buffer, first fill and free
  1.83 ms, refill 0.32 ms.
- Text is faded by its opacity factor (#24). Before, disabled texts were new galleys on every frame.
- Looked at and left alone: painting only what moved during a resize. The panel backgrounds hash with
  their full size and the text with its clip rect, so nearly every tile changes; hashing per tile
  would be needed first.
- Resizing, hiding and restoring were checked by hand in TaskMan on Windows.

## 2026-12-22 - wgpu 31 (0.38.1-clearcpu.3)

- Upstream has not moved yet, so this is a patch of its own (#0). It took the place of the recursion
  limit, which was tested without: no lint with Rust 1.95 and nightly 1.103.
- Not updated, because upstream holds them back for a reason given in `Cargo.toml`: harfrust, skrifa,
  vello_cpu, fontique, resvg. `windows` has to stay at the version of `wgpu-hal`.

## 2026-12-22 - smaller patches (0.38.1-clearcpu.2)

- Looked at every patch: is it still needed, and is there less to carry for the same result? None could
  be dropped without losing something that TaskMan uses, except for the GPU memory patch.
- Lines added to upstream's own files: 8,446 before, 3,539 now. All code with new files: 18,977 before,
  15,900 now.
- `Renderer` compiles late by itself. That made the shared `OnceLock`, the bookkeeping around it and the
  changes to the web painter, the demo and `egui_kittest` unnecessary.
- The wheel had its own event buffer, a separate zoom delta and a frame cap. None of them was needed.
  Old and new version gave the same scrolling and the same repaint delays in 72,000 frames of random
  wheel and touchpad input, with late frames and all refresh rates from 60 to 240 Hz.
- Rejected: removing the early reveal. It hides 60 ms of compiling in normal starts and 330 ms in the
  first one.
- Also checked: GPU suite with D3D12 and Vulkan, and a window with D3D12 that was hidden and restored.

## 2026-12-22 - rebase onto upstream main (74e4dac7a, after 0.38.1)

- Dropped, because upstream has an equivalent now: the Menu key (`Key::Menu`), waiting instead of
  polling for a requested redraw, and the cleanup of compiler lints except for the recursion limit.
- Smaller: the pointer-move query (only `Context::hit_test_last_pass` is left), the label selection
  (upstream collects the text itself) and the LCD patch (no glyph buffer reuse; upstream reworked
  its rasterizer).
- Upstream also changed these areas, but does not cover the fork's case: hidden windows, surface
  recovery, Wayland frame callbacks, raw mouse motion, touchpad scrolling. The patches were merged
  with that code.
- `glow_integration.rs` and `software_integration.rs` follow upstream's `PassMode`. Two bugs of the
  old glow patch were found on the way; see `FORK-CHANGELOG.md`.
- Checked: every topic commit builds, the gate, a Linux type check, and the GPU suite on
  Windows with D3D12 and Vulkan. Not run: the Wayland and X11 measurements, macOS.

## 2026-12-22 - split out of TaskMan

- The fork used to be vendored in TaskMan as `vendor/egui` (git subtree, squashed), where fork and
  app changes often shared a commit. It was rebuilt as one commit per topic on egui 0.36.1.
  Every topic commit builds on its own.
- The code matches TaskMan's `vendor/egui` at `7cfcaa52`. Differences: wording in comments, the
  names of the manual GPU suite's variables (`TASKMAN_*` became `CLEARCPU_*`), and the author
  field of `egui_software`.
- The 230 LFS pointer files that TaskMan had to delete are back. TaskMan's notes said upstream's
  LFS objects were gone. The one checked is served by upstream's store. A push to an
  unrelated repository fails anyway, because GitHub checks that repository's own store.
- Next: carry the winit patches in their own fork.
