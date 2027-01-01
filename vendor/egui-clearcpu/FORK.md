# The `clearcpu` egui fork

This branch is [emilk/egui](https://github.com/emilk/egui) at upstream commit
[`74e4dac7a`](https://github.com/emilk/egui/commit/74e4dac7ac472446af76e8e6ec85581bb777fdfb)
(`main` on 2026-12-17: version **0.38.1** plus newer commits) and one commit per topic. [TaskMan](https://github.com/aufkrawall/taskman), where the fork was
developed, is its first user, so many reasons below come from it.

- `git log 74e4dac7a..clearcpu` lists the patches. Each commit message names the inventory
  sections below that explain it.
- `main` mirrors upstream and carries no patches.
- The branch is rebased onto newer upstream versions, so its history is rewritten then. Pin a
  tag or a commit, never the branch.
- Two Wayland and X11 fixes (#9, #18) are only complete together with TaskMan's
  [patched winit](https://github.com/aufkrawall/taskman/blob/main/vendor/winit/TASKMAN-FORK.md).

It started for two rendering features that are not reachable from stock egui:

1. **Sub-pixel (ClearType-like) text.** Per-channel glyph coverage needs per-channel alpha
   blending. On a CPU it is a per-channel multiply. `egui-wgpu` uses dual-source
   blending when enabled. On Windows and Linux it can also draw each channel separately.
2. **A native CPU renderer.** eframe offers only glow and wgpu. Without a GPU that leaves a
   software *driver* such as WARP, which took ~14 cores for 2.9 fps in TaskMan.

The CPU backend serves both without a GPU stack; the later WGPU pipeline reuses the same
atlas and falls back cleanly where dual-source blending is unavailable. The inventory
below also carries later, unrelated additions: popups that work from the keyboard (#5) and modal
windows plus public accesskit reparenting (#6), both of which the keyboard and
screen-reader model of TaskMan depends on, a text-cursor blink restart
(#7), text-selection preservation on secondary click (#8), not registering for raw
device input (#9), coalescing pointer-move repaints to the display refresh rate and
skipping moves that cannot change the hover target (#10, with the `hit_test_last_pass`
accessor #11 in `egui` itself), and coalescing wheel repaint requests to the same cadence
(#14). Divergence #15 extends the original sub-pixel feature to a dual-source `egui-wgpu`
font-atlas pipeline and makes transformed software text use a grayscale fallback.

The design, the blend math and the rules that must not break are in
`llm-wiki/render-pipeline.md`. This file is only the *inventory* of what diverges from
upstream, so a rebase is a checklist rather than an investigation.

## Ground rules

- **New files over edits.** New files never conflict in a rebase. Every edit
  to a file that upstream also maintains is permanent rebase surface and must earn its place
  here.
- **The fork must not depend on the `windows` crate.** All platform knowledge (DirectWrite,
  `SystemParametersInfo`, DPI awareness) lives in the app
  and reaches the fork through a plain trait and plain structs. This is what keeps the
  epaint change plausibly upstreamable.
- Rendering must not change while the new features are switched off: the grayscale and GPU
  paths stay byte-identical to upstream. Deliberate behaviour changes that always apply (#9,
  #10, #14, #17) say so in their section and in `FORK-CHANGELOG.md`.

## Divergence inventory

Numbered in the order the changes were first made. In-source `CLEARCPU (#n)` markers use
these numbers, so keep them stable.

### 0. wgpu 31 and glow 0.18 (droppable)

| File | Change | Why |
| --- | --- | --- |
| `Cargo.toml`, `Cargo.lock` | wgpu 30 -> 31, glow 0.17 -> 0.18 (the version of `wgpu-hal`), wasm-bindgen 0.2.130 (needed by wgpu) | Upstream is still on wgpu 30. |
| `crates/egui-wgpu/src/{capture,renderer,winit}.rs`, `crates/eframe/src/web/web_painter_wgpu.rs`, `crates/egui_kittest/src/{texture_to_image,wgpu}.rs` | the new field of `TextureDescriptor`; `Queue::submit` returns an `Option`; `TextureFormat::is_srgb` is gone | API changes of wgpu 31 |
| `scripts/setup_web.sh`, `.github/workflows/rust.yml` | the wasm-bindgen version | has to match `Cargo.toml` |

Drop it once upstream has it (emilk/egui#9018).

### 1. `epaint`: reach the tessellator from outside

`Tessellator::new` is public and takes the atlas size and its prepared discs, but
`Context::fonts` only hands out a `FontsView`, which cannot reach the atlas. `egui_software`
needs it to tessellate the non-text shapes itself.

| File | Change | Why |
| --- | --- | --- |
| `crates/epaint/src/text/fonts.rs` | add `FontsView::texture_atlas()` | the public constructor could not be called with the values that egui itself uses |

Upstreamable as a plain oversight fix. Upstream exports `PreparedDisc` itself now.

### 2. `epaint`: opt-in sub-pixel glyph rasterization

Implemented as the atlas contract below. The customization lives in `font_face.rs`, next to
upstream's rasterizer, with the modes/filter/filtering math in the new `subpixel.rs`.

| File | Nature |
| --- | --- |
| `crates/epaint/src/text/subpixel.rs` | **new** — `SubpixelMode`, LCD filters and coverage filtering |
| `crates/epaint/src/text/font_face.rs` | **edit** — `rasterize_subpixel`: 3x horizontal fill, one-pixel bounds expansion, RGB filtering, explicit zero-alpha LCD tag (`lcd_texel`); `lcd_aware_hinting_target` upgrades `SmoothMode::Lcd` hinting when `subpixel` is enabled, for instruction-hinted fonts only (under the autohinter LCD mode would drop horizontal hinting); `flatten_curves`, because `vello_cpu`'s own lines are up to a quarter pixel off |
| `crates/epaint/src/text/mod.rs` | **edit** — `subpixel`, `lcd_filter`, `cleartype_level`, `text_gamma`, `text_contrast`, `text_grayscale_contrast` |
| `crates/epaint/src/lib.rs` | **edit** — re-exports `LcdFilter` and `SubpixelMode` |
| `crates/epaint/src/text/glyph_atlas.rs` | **edit** — caps the atlas width at 2048 texels, so its first rows do not take several megabytes; LCD glyphs skip the coverage transfer function |
| `crates/egui/src/style/visuals.rs` | **edit** — the style editor destructures the new `TextOptions` fields |

The rasterizer branch is still shaped so grayscale stays isolated:

```rust
if !options.subpixel.is_off() {
    return rasterize_subpixel(/* ... */);
}
// ...byte-identical upstream body, with exact curves under `AtBlend` (#21)...
```

so the conflict, when it comes, is one block and not a merge of two rasterizers. Every
non-empty LCD texel is `(cov_r, cov_g, cov_b, 0)`, so neutral, tinted and full coverage
share one explicit tag. Zero coverage is `(0,0,0,0)`, and premultiplied color glyphs keep
non-zero alpha. Alpha is never treated as LCD coverage; transformed/fallback paths recover
mean coverage from RGB.

### 3. `egui_software`: the CPU painter

`crates/egui_software/` — **entirely new, zero rebase surface.**

### 4. `eframe`: `Renderer::Software`

| File | Nature |
| --- | --- |
| `crates/eframe/src/native/software_integration.rs` | **new**, but a *derived copy* — see below |
| `crates/eframe/src/epi.rs` | **edit** — one enum variant + `Default`/`Display`/`FromStr` arms |
| `crates/eframe/src/lib.rs` | **edit** — dispatch arms |
| `crates/eframe/src/native/mod.rs` | **edit** — one `mod` line |
| `crates/eframe/src/native/run.rs` | **edit** — `run_software{,_and_return}` |
| `crates/eframe/Cargo.toml` | **edit** — `softbuffer` dep + `software` feature |

**Deliberate limitation: the software backend supports the ROOT VIEWPORT ONLY.** Most of
`glow_integration.rs` is multi-window machinery -- deferred viewports, immediate
viewports, per-viewport surfaces, and parent/child repaint routing. Child viewports are
logged and ignored rather than half-supported; a partial implementation of viewport
lifetime is the kind of thing that works in testing and strands a window on someone's
desktop in production. `ViewportCommand`s acting on the root window (title, visibility,
close, decorations, always-on-top) are handled in full through `egui_winit`. Screenshots and
the cut/copy/paste commands are not supported: they are logged and dropped, so the callback of
`ViewportCommand::Screenshot` never runs. TaskMan uses none of these.

`software_integration.rs` is adapted from `glow_integration.rs` with glutin/GL removed. It
is the single largest recurring maintenance cost in this fork: upstream fixes to viewport
lifetime, AccessKit teardown and immediate-viewport handling land in glow's copy and must be
ported by hand. It therefore carries a provenance header:

```rust
//! Derived from eframe's `glow_integration.rs`.
//! UPSTREAM_BASE: <sha of glow_integration.rs at the last rebase>
```

**Three things in that file are easy to get wrong and produce silent breakage.** All
three were shipped broken once and are called out here so a future port does not repeat
them:

- **`egui_winit` does not raise the close event.** `WindowEvent::CloseRequested` only
  returns `repaint: true`; the backend must push `egui::ViewportEvent::Close` into its own
  `ViewportInfo`, or the app never learns the user clicked the close button. TaskMan vetoes
  the close and hides to the tray, so this is the path that feature runs on.
- **Return `EventResult::CloseRequested`, not `Exit`.** The wrapper runs `save_and_destroy`
  only on the former, and windows must be dropped while the event loop still runs.
- **Return `EventResult::Exit` once `running` is `None`.** `CloseRequested` tears the
  window down but does *not* end the loop; the exit comes from the next event arriving
  after the teardown. Returning `Wait` there leaves a live process with no window, which
  looks exactly like "the close button does nothing".

Also: `ViewportInfo::events` must be cleared once handed to egui, or a Close event repeats
every frame.

`git diff <old-base> <new-base> -- crates/eframe/src/native/glow_integration.rs` shows what has to
be ported, so it is a small review, not a re-derivation. **Update `UPSTREAM_BASE` in the same commit as the
port.**

### 5. `egui`: popups opened from the keyboard

| File | Change | Why |
| --- | --- | --- |
| `crates/egui/src/containers/popup.rs` | `Popup::show` remembers `PopupAnchor::Position(pos)` with `open_popup_at` and isolates popup-local scroll targets from surrounding `ScrollArea`s | Keyboard menus must persist across frames, and popup focus/navigation must never scroll the list behind the menu. |

The scroll-target isolation preserves any request that already belonged to the surrounding
UI, builds the popup with a clean target slot, then discards any unconsumed popup-local
request before returning to the surrounding content closure. A `ScrollArea` inside the popup
still consumes its own requests normally. This prevents row context menus from moving the
underlying virtualized list while keeping intentional outer scroll requests intact
(`crates/egui/tests/popup_scroll.rs`).

Keep it until upstream provides equivalent popup/scroll-area separation. The Menu key that used to
be added here is upstream now, as `Key::Menu`.

### 6. `egui`: real modal windows, and public accesskit reparenting

Upstream ships an `egui::Modal` container that TaskMan never used: it is a
separate widget, and it does not give a plain `egui::Window` the modality TaskMan needs
(a dialog must also BLOCK the page behind it, not just paint over it). Two small changes
instead:

| File | Change | Why |
| --- | --- | --- |
| `crates/egui/src/containers/window.rs` | `Window::modal(bool)`; raises the area to `Order::Foreground` and calls `memory.set_modal_layer(area_layer_id)` | Every TaskMan dialog is a `Window`; modality has to be an option on it, and the app keeps choosing its own backdrop style. |
| `crates/egui/src/memory/mod.rs` | `Focus::modal_interested` collects the focusable ids met on the top modal layer in Tab order; `end_pass` redirects a pending focus request into the dialog and clamps Tab to its members | Without this, a focus request for a widget BEHIND an open dialog (e.g. the app handing focus back to a table row) lands behind it, and Tab walks out of the dialog into background chrome. |
| `crates/egui/src/memory/mod.rs` | `Focus::above_modal_interested`: the clamp also accepts widgets on layers above the modal one | A menu or picker opened by a dialog lives on its own layer; Shift+Tab inside it was redirected back into the dialog while the popup stayed open. |
| `crates/egui/src/containers/window.rs` | the title-bar close button outlines itself while focused | It is a Tab stop in every dialog, and the cross's own stroke barely changes with focus. |
| `crates/egui/src/memory/mod.rs` | `Memory::set_focus_lock_filter` allows setting filter when `has_focus(id)` without requiring `had_focus_last_frame(id)` | Widgets gaining focus mid-frame can immediately lock Tab and arrow keys on their landing frame, eliminating 1-frame spatial-arrow and Tab leakage. |
| `crates/egui/src/context.rs` | `register_accesskit_parent` made `pub`, and it repairs the parent link when it changes after the node was already built | TaskMan's rows/cards are deliberately NOT egui focus targets, so their accesskit nodes are attached to the collection by hand. The old `pub(crate)` signature plus insert-before-create ordering silently lost those nodes. |

The `end_pass` clamp is deliberately minimal: it only acts when a top modal layer exists
this frame, and it only redirects `id_next_frame` / `give_to_next`. Spatial focus movement
is untouched, so a TaskMan app-side key contract still owns what a given dialog does with
Tab — see [its wiki](https://github.com/aufkrawall/taskman/blob/main/llm-wiki/current.md)
§ Keyboard interaction model.

Not droppable while TaskMan relies on it. A rebase that touches `Focus::end_pass` or
`Memory::interested_in_focus` is a prompt to check this table: both are hot paths where
upstream refactors freely.

### 7. `egui`: the text cursor blink restarts when the cursor appears

| File | Change | Why |
| --- | --- | --- |
| `crates/egui/src/widgets/text_edit/state.rs` | `TextEditState::cursor_showing` (serde-skipped) | Remembers whether the cursor was painted on the previous run of that `TextEdit`. |
| `crates/egui/src/widgets/text_edit/builder.rs` | resets `last_interaction_time` on the first run that paints the cursor again | Upstream restarts the blink only on a click or an edit. Keyboard focus (TaskMan's Ctrl+F, F6, Tab hand-offs, focus restored after a dialog) and window activation landed in an arbitrary phase, so the focused search box showed no cursor for up to `off_duration`. |

Behaviour-only and tiny; droppable once upstream restarts the blink on focus gain.

### 8. `egui`: text selection preservation on secondary click and queryable label selection

| File | Change | Why |
| --- | --- | --- |
| `crates/egui/src/text_selection/text_cursor_state.rs` | `PointerButton::Primary` instead of `any_pressed()` for drag/click start | Secondary (right) click must not collapse existing text selection to a point. Right click is used for context menus (Copy / Select all). |
| `crates/egui/src/text_selection/label_text_selection.rs` | Primary-only dragging, deselect only on primary click outside and when no popup is open, tracking `selected_text`, `active_selection()`, and `select_all_in_widget()` | Allows context menus to preserve and inspect selected text, copy it, or programmatically select all text in a label widget. |

### 9. `eframe`: do not register for raw device input

| File | Change | Why |
| --- | --- | --- |
| `crates/eframe/src/native/run.rs` | `create_event_loop()` calls `event_loop.listen_device_events(DeviceEvents::Never)` after `builder.build()` | winit registers all mice/keyboards for raw input with its default `DeviceEvents::WhenFocused`, so on Windows every mouse packet system-wide arrives as `WM_INPUT` while any of our windows is in the foreground, and winit dispatches up to three `DeviceEvent`s per packet. TaskMan does not need device events — `egui-winit` feeds pointer positions from window `CursorMoved` events; the raw `MouseMotion` deltas only add `Event::MouseMoved` (for `pointer.motion()`, which nothing in TaskMan reads) and repaint the UI. Measured on Windows 11 at 1 kHz mouse movement: a focused window with the cursor outside burned ~0.14 cores per second of movement in a minimal eframe app (and up to a full core once the tracked pointer position goes stale); with the registration removed the same movement costs ~0. |

One line through winit's public API; on macOS/Android it is a no-op. On Wayland and X11 it takes effect through [TaskMan's winit patches](https://github.com/aufkrawall/taskman/blob/main/vendor/winit/TASKMAN-FORK.md) §7: stock winit ignores the filter on Wayland and applies it on X11 only at the next focus change.

**Behaviour change.** With device events off, eframe never emits `Event::MouseMoved` on Windows and X11, so `PointerState::motion()` stays `None` and `Response::drag_motion()` (documented as raw, unaccelerated, unclamped movement) falls back to the screen-clamped `pointer.delta()`. macOS and Wayland still deliver `DeviceEvent::MouseMotion`, so raw motion remains there. TaskMan reads neither, so nothing regresses here. The call is unconditional, so it is *not* upstreamable as is — upstream would need an opt-out (a `NativeOptions` field defaulting to today's behaviour).

**Coverage.** Pinned on Windows by `native::run::tests::event_loop_creation_unregisters_raw_mouse_and_keyboard_input`, which reads `GetRegisteredRawInputDevices` after `create_event_loop`. `eframe::create_native` with a caller-supplied event loop does not go through `create_event_loop` and is not covered; TaskMan uses `run_native`.

### 10. `egui-winit`: mouse moves repaint only when something changes

| File | Change | Why |
| --- | --- | --- |
| `crates/egui-winit/src/input_pacing.rs` | **new**: `InputPacing` decides for every `CursorMoved` whether to repaint, and when | Upstream runs a full UI pass for each one, and a mouse can send 1,000 per second. |
| `crates/egui-winit/src/lib.rs` | the `CursorMoved` arm asks `InputPacing`; queued `PointerMoved` events are merged | the call site |

- A move does not repaint if the position in points is the same, or if the same widgets are under
  the pointer as in the last pass (`Context::hit_test_last_pass`, #11, which includes
  `interact_radius`).
- Everything else repaints at once, and then at most once per display refresh. The last move is
  always painted, by a repaint that is scheduled for the end of the interval.
- A drag, or anything else that uses the pointer, is never delayed.
- The refresh rate is asked for every 2 seconds, and again after the window moved, was resized or
  got the focus. Rates below 20 Hz are ignored, because Windows reports 1 Hz for "the default of
  the hardware".

An app that changes its image while the pointer stays on one widget has to say so with
`set_pointer_stable_rect`, for example for a table row whose tooltip depends on the cell. It
passes the part that looks the same everywhere, or `Rect::NOTHING` for something that follows the
pointer, and calls `clear_pointer_stable_rect` at the start of each frame.

`pointer_move_stats_take` counts the decisions for an app's own diagnostics.

**Behaviour change:** hover effects and cursor icons update as described above. Upstream would want
this to be optional. **Coverage:** the tests in `input_pacing.rs`.

### 11. `egui`: public hit-test of the previous pass's widgets and AccessKit status

| File | Change | Why |
| --- | --- | --- |
| `crates/egui/src/context.rs` | new `Context::hit_test_last_pass(pos)` and `Context::hit_test_last_pass_for(viewport_id, pos)` that run the same `hit_test` over `prev_pass.widgets` (interactable layers only, sorted, layer transforms applied, `interact_radius`) that `begin_pass` runs for the live pointer; new `Context::is_accesskit_enabled()` | lets integrations answer "would the hovered widgets change if the pointer were at `pos`?" between frames without running a pass (#10), including for secondary viewports, and lets the app log once if UI Automation activates AccessKit |

Plain oversight-style accessors, plausibly upstreamable. **Coverage:** exercised through `egui-winit`'s `hover_target_change_detection` test, which runs a real pass with a widget and checks same-widget/off-widget/interact-radius/blank comparisons.

### 12. `egui_software` + `eframe`: 64×64 tile damage tracking and per-frame stats

| File | Change | Why |
| --- | --- | --- |
| `crates/egui_software/src/damage.rs` | **new** — `DamageTracker`, `DamageStats`, 64×64 tile hashing, disjoint rect merging (`merge_dirty_tiles`), conservative per-shape pixel bounds, ABA-safe `Arc<Galley>` retention, content-hashed `Mesh`es | avoids clearing, rasterizing, and presenting all 3.6M pixels on hover changes or periodic ticks when only a small region changed, and skips painting/presenting completely when zero tiles changed |
| `crates/egui_software/src/texture.rs` | per-texture monotonic `generation` counter (bumped on full upload, on any partial update of a non-atlas texture, on an atlas partial update that rewrites texels which already hold content or changes `TextureOptions`, and on free) | ensures texture replacements/icon loads and sampler-option changes invalidate affected tiles; the extra atlas rule catches epaint's slot reuse (its overflow path restarts the cursor inside the atlas and overwrites live cells), while a fresh glyph slot still costs nothing because filling empty space never bumps |
| `crates/egui_software/src/curves.rs` | `TextCurves::key()` | included in the frame damage key |
| `crates/egui_software/src/lib.rs` | `Painter::paint_shapes_damaged`, `paint_with_scissor`, shared `paint_flat_shapes_in_rects` | clears and repaints only disjoint dirty rects with strict per-rect scissor clipping across fast rects, text + underlines, and tessellated batches |
| `crates/eframe/src/native/software_integration.rs` | uses `paint_shapes_damaged`, forces full paint/present when `!has_presented_once \|\| !presented_while_visible \|\| buffer.age() != 1` where `age()` is `softbuffer::Buffer::age()` on X11/Wayland and the DIB's presented flag on Win32, re-presents immediately once `post_rendering` reveals the initially hidden window, skips `present` when 0 tiles are dirty, calls `present_with_damage` for partial updates, records `SoftwareFrameStats` | eliminates full-window `BitBlt`s when idle or partially damaged while preventing white unblitted tiles on startup/tray-restore/un-occlude |
| `crates/eframe/src/lib.rs`, `src/native/mod.rs` | `SoftwareFrameStats`, `software_frame_stats_take()` (stubbed when `software` feature is off) | exposes pass/paint/present timings and tile-damage counts for an app's own diagnostics |

**Coverage:** `egui_software`'s `damage::tests` (zero-damage identical frames, single-row change partial damage matching full paint bit-for-bit, draw-order swap detection, disjoint tile merging, in-bounds/disjoint rects at a non-tile-multiple size, frame-key invalidation for every render option, texture-patch invalidation), `texture.rs`'s atlas-slot tests (a fresh glyph slot keeps the generation, a rewritten live texel bumps it), `tests/text.rs`'s `rewriting_a_live_atlas_texel_dirties_the_text_tiles` (a real `egui` atlas, patched under an unchanged galley, must damage the text tiles), `eframe`'s `should_force_full_paint`/`rects_to_present`/`a_two_buffer_ring_always_needs_a_full_paint` tests, and, in TaskMan, `render_snapshot::tests::damaged_repaint_matches_full_paint_on_real_widgets` (real `tablekit`/`chart`/`icons` widgets).

**Buffer identity is the whole contract, and only the surface knows it.** `DamageTracker`
compares *shapes*; it cannot know whether the pixels it deliberately left alone still exist
in the buffer it is handed. So the platform surface must report the buffer's own age and the
paint path may only be incremental when that age is exactly 1. A local "we have presented
something" flag is **not** equivalent, and was the cause of the Linux corruption: nothing in
that flag changes when the backend hands out a *different* buffer. `softbuffer`'s Wayland
backend keeps two `wl_shm` buffers and swaps them on every present, so the buffer it returns
holds either unpainted memory (`age == 0`) or the frame from two presents ago (`age == 2`);
painting only the changed tiles into it left every undamaged pixel stale or black, and
`present_with_damage` then published exactly those tiles. X11 keeps one SHM segment per
surface and resets its age when the segment is reallocated, so it keeps the incremental path;
Wayland repaints in full on every frame because its age never reaches 1. Making the
incremental path safe behind a ring needs a damage cache per buffer slot, not a per-frame
one.

The frame key covers every tessellation option that changes pixels for unmodified shapes:
target size, `pixels_per_point`, clear colour, text mode, sub-pixel mode, the text's
alpha correction, `round_rects_to_pixels`, `round_text_to_pixels`, `round_line_segments_to_pixels`,
`coarse_tessellation_culling`, `feathering`, `feathering_size_in_pixels`,
`prerasterized_discs`, `debug_paint_clip_rects`, `debug_ignore_clip_rects`,
`debug_paint_text_rects`, `bezier_tolerance`, `epsilon` and the font atlas size. Only
`parallel_tessellation` (order-only) and `validate_meshes` (invalid meshes only) are omitted.
A missing entry here does not show up as a test failure; it shows up as a stale region.

When an unpresented frame had non-empty tile damage (e.g. a failed present),
`DamageTracker::forget_last_frame()` invalidates `last_key` and clears history so the next
frame forces a full repaint instead of diffing against the unpresented `tile_hashes`.

`Shape::Circle` is hashed together with the font atlas even though the shape names no
texture: a small filled circle can be tessellated through a prerasterized disc that lives in
that atlas. The atlas size and the text options already implied it; the hash now states it.

### 13. `eframe` + `egui-winit` + `egui-wgpu`: window-reliability hardening

Divergences added for the GUI-reliability audit. Everything here exists because a window
could end up blank, stale, invisible or unresponsive without any error surfacing.

| File | Change | Why |
| --- | --- | --- |
| `crates/eframe/src/native/software_integration.rs` | **Windows surface replaced**: `mod platform_surface` now owns a `CreateCompatibleDC` + top-down `CreateDIBSection` buffer instead of `softbuffer`, presents with a `BitBlt` whose result is checked (or a swap chain, #27), calls `GdiFlush` before the CPU touches the pixels again (GDI batches per thread and may still read them), `ValidateRect`s only what it blitted, merges `GetUpdateRect` into the present set (`rects_to_present`), returns `Result` from every GDI step, retries a failed resize/buffer/present after 50 ms instead of aborting (without revealing an unpainted Frame 1 or bypassing the 50 ms backoff), uses `handle_platform_output_with_event_loop`, wakes on `Occluded` transitions, and skips running `ui` at all for hidden/minimized/0×0 windows after the first frame (`update_logic_only`, returning `RepaintNext` if `logic` reveals the window). Non-Windows keeps `softbuffer` behind the same `FrameBuffer`/`SurfaceState` shape where `FrameBuffer::present_rects(self, ...)` consumes and presents the exact painted buffer (required on macOS CoreGraphics, where a second `buffer_mut()` allocates a fresh zeroed buffer) | softbuffer 0.4.8 ignored `BitBlt` failures and validated the whole window, so a failed blit froze garbage; a `WM_PAINT` with no dirty egui tiles skipped the blit entirely; GDI allocation asserted (fatal in release); a second `buffer_mut()` on macOS discarded all painted pixels; and a paint error from inside `WM_PAINT` used to re-enter the paint |
| `crates/eframe/src/native/software_integration.rs` | The DIB may be larger than the window (`buffer_allocation`): a step of a live resize allocates an eighth more pixels, and later steps paint into the same bitmap with a stride (`Win32Buffer::fit`). Opening, maximizing and snapping allocate exactly. A buffer more than 20 % too large is replaced. | A new DIB section consists of zeroed pages that fault in one by one: 1.8 ms for 2240 x 1680 pixels, against 0.3 ms to fill one that is already mapped, on every step. A file mapping with several DIB sections on it would keep the stride tight, but each new view faults again. |
| `crates/eframe/src/native/run.rs` | `throttle_invisible_repaint` (a burst is delayed to `last + 100 ms`, an idle window wakes immediately), `in_check_redraw` re-entrancy guard, `windows_next_repaint_times` cleared before painting | the invisible-window repaint loop could recurse into `check_redraw_requests` and throttled tray-restore/hotkey wakeups to 100 ms+ |
| `crates/eframe/src/native/{epi_integration,glow_integration,wgpu_integration}.rs` | `min_inner_size` clamped to the largest monitor's point size; `is_visible` also honours `window.is_visible()` and a window that `App::logic` shows again returns `EventResult::RepaintNext`; a transient `set_window` failure warns and retries instead of ending the loop; `post_rendering(window, reveal_first_frame)` does not reveal the window when the app itself asked for it to stay hidden in the same frame (`note_visibility_commands` in the software backend) | a 720×480 logical minimum exceeded small/high-zoom viewports, a revealed-but-unpainted window waited for an unrelated event, and a start-in-tray launch had its `ViewportCommand::Visible(false)` overridden by eframe's first-frame reveal — leaving the window visible with nothing left to hide it |
| `crates/egui-wgpu/src/winit.rs` | zero-size surfaces return instead of `expect`-ing a default config; a failed `recreate_surface` schedules a repaint, whose `set_window` creates the missing surface | a lost surface whose recreation failed used to return with the map entry gone, so nothing ever retried and the paused window stayed stale |
| `crates/egui-wgpu/src/{winit,renderer}.rs` | a timed-out frame schedules a repaint after 50 ms; a texture update outside its texture is reported before the upload | the window kept showing an old image until the next input, and wgpu's own error did not name the update |
| `crates/egui-winit/src/lib.rs` | focus loss clears `any_pointer_button_down`; a button release that arrives with `pointer_pos_in_points == None` becomes `Event::PointerButtonReleasedOutside { button }` (no position, so it can never register as a click) followed by `PointerGone` | Windows can take mouse capture away mid-drag (`WM_CAPTURECHANGED`, cursor leaving the window); egui then kept the button pressed forever, and a release forwarded at the press position would have activated the control under it |
| `crates/egui/src/input_state/mod.rs` + `crates/egui/src/data/input/event.rs` | new `Event::PointerButtonReleasedOutside { button }`, handled by `PointerState::begin_pass` as a release with `click: None` (and `WindowFocused(false)` now shares `release_all_buttons_without_click`); the state is cleared without a click | egui-winit synthesizes the release when the platform lost the capture, and a normal `PointerButton { pressed: false }` at the press position would register a **click** under `could_any_button_be_click` — activating a control the user never released over |

**Coverage:** `throttle_invisible_repaint_...` (eframe `run.rs`), `software_integration`'s
`rects_to_present`/`should_force_full_paint`/`buffer_allocation` tests and `a_resized_buffer_is_laid_out_the_way_gdi_reads_it`, `mouse_release_outside_window_after_cursor_left_releases_held_button`
and `window_focus_loss_releases_held_pointer_buttons_without_click` (egui-winit/egui), plus,
in TaskMan, `fit_rect_keeps_windows_fully_inside_the_desktop` and `screen_repairs_ignore_dead_handles`.

### 14. `egui-winit` + `egui`: wheel events repaint once per display refresh

| File | Change | Why |
| --- | --- | --- |
| `crates/egui-winit/src/input_pacing.rs` | wheel events use the same limiter as mouse moves (#10). `RawInput::predicted_dt` is the refresh interval of the display | A fast wheel ran the whole UI several times per refresh, on Windows even synchronously. |
| `crates/egui/src/input_state/mod.rs` | `wants_repaint_after` asks for one frame per refresh while a notch is smoothed, instead of for the next frame at once | The smoothing would bypass the limiter. |
| `crates/egui/src/input_state/wheel_state.rs` | `End` delivers the movement of the same frame instead of dropping it | With fewer frames, the last movement and the end of a gesture often arrive together. |

A wheel event without a movement does not repaint, unless it starts or ends a gesture.
`wheel_repaint_stats_take` counts the decisions.

**Coverage:** `input_pacing.rs`, `input_state` and `crates/egui/tests/wheel_pacing.rs`.

### 15. `egui-wgpu` + software fallback: dual-source LCD text

The WGPU extension consumes the atlas contract from divergence #2. It is opt-in by atlas
contents and by device capability; with sub-pixel text off, or on a device without the
feature, the ordinary pipeline remains selected.

| File | Change | Why |
| --- | --- | --- |
| `crates/egui-wgpu/src/egui_lcd.wgsl` | **new** — dual-source fragment outputs, per-channel alpha, RGB/BGR swap, conversion of the alpha for sRGB (`linear_framebuffer`) surfaces, no dithering on LCD coverage edges (kept on the ordinary branch), one-texel-per-pixel derivative/center test | A fixed-function GPU needs source color and per-channel source alpha separately; the alpha correction (#21) depends on the text color only, so it is exact on every background |
| `crates/egui-wgpu/src/renderer.rs`, `renderer/lcd_text.rs` (**new**) | second optional pipeline; `ONE / ONE_MINUS_SRC1`; managed-atlas sub-pixel state; pipeline selection only for `TextureId::default()` with non-white UVs; 48-byte uniform (`Locals`) with the stripe order and the parameters of `GlyphBlend`, duplicated into a font-atlas bind group (`font_atlas = 1`, see #21); Naga validation and 250 ms-bounded Validation/Internal/OutOfMemory error scopes; an LCD atlas uploaded to a renderer that has no LCD pipeline is converted on the fly to mean-coverage premultiplied gray (`atlas_upload_needs_grayscale`, `lcd_texel_as_grayscale`, one `warn!` per renderer) | Keep non-font textures, all-white solid geometry, color glyphs and unsupported devices on the byte-identical ordinary path, never advertise a pipeline that failed validation, and degrade instead of corrupting: the pipeline is decided from a prediction the backend can still reject, and the ordinary premultiplied blend would draw the atlas's zero alpha as invisible text on a dark background and additive text on a light one |
| `crates/egui-wgpu/src/setup.rs` | request `DUAL_SOURCE_BLENDING` as `adapter.features() & DUAL_SOURCE_BLENDING` | Request only what the selected adapter advertises; never make device creation fail for an unsupported adapter |
| `crates/egui-wgpu/src/winit.rs` | publish the atlas's whole `TextOptions` (`Renderer::set_text_options`) to the renderer each frame; expose whether the LCD pipeline exists | The renderer needs the atlas's stripe order and the text parameters |
| `crates/egui_software/src/{raster.rs,texture.rs,text.rs,lib.rs}` | transformed glyph triangles convert LCD texels to mean coverage before filtering and correct its alpha like upright text; opacity scales the alpha after the correction; direct blits choose LCD vs ordinary blending per texel | Rotated/scaled/italic software text must not smear color fringes while keeping the same weight as upright LCD text and `egui_lcd.wgsl`, solid interiors of translucent text must not change with the contrast, and mixed grayscale/color glyphs must keep their normal blend |
| `crates/egui_kittest/tests/subpixel_text.rs` | **new, manual** — ignored GPU color/BGR/transform/contrast/sampling/dithering/sRGB coverage plus CPU-vs-GPU (`Unorm` & `sRGB`, 1.0-2.0 `ppp`, predictable & hardware-dithered, upright/translucent/italic, across available D3D12/Vulkan adapters) Dark/Light surface parity test; requires `CLEARCPU_RUN_GPU_TESTS=1` and a suitable adapter | Detect shader/pipeline regressions and CPU/GPU blend drift on real dual-source hardware without claiming portable CI coverage or reporting a missing-adapter skip as a pass |

On `Unorm` surfaces the GPU matches the CPU to within 3 of 255. An sRGB surface blends in linear
space, so `alpha_for_linear_blending` converts the alpha for an assumed page behind the text
(luminance 0.13 or 0.96, by the text's own luma).

**Coverage:** `egui-wgpu` unit tests cover feature detection/request, full/partial atlas
state transitions, default-texture/non-white-UV selection, transform mapping, the stripe order,
the 48-byte uniform layout, and Naga parse+validation of both LCD fragment entry points (Naga
cannot run them). `egui_software` covers contrast, tinted/full/zero coverage, mixed-atlas
per-texel direct blits, and transformed grayscale conversion. The `egui_kittest` suite is
ignored/manual and is not part of the shipped fork gate:

```bash
CLEARCPU_RUN_GPU_TESTS=1 cargo test -p egui_kittest --features wgpu \
  --test subpixel_text -- --ignored --test-threads=1
```

It fails if the opt-in variable or a non-CPU D3D12/Vulkan adapter with
`DUAL_SOURCE_BLENDING` is missing. Current epaint has no color-glyph source, so hardware
color-glyph coverage is not practical; synthetic premultiplied color texels are covered in
software and policy tests.

### 16. `egui-wgpu` + `eframe`: show the window before the pipelines exist, free the GPU while hidden

| File | Change | Why |
| --- | --- | --- |
| `crates/egui-wgpu/src/renderer.rs` | `Renderer` compiles its pipelines with the first `update_buffers`, or with the first upload of a sub-pixel atlas (`ensure_pipelines`). It compiles `egui.wgsl` + `egui_pipeline` and `egui_lcd.wgsl` + `lcd_pipeline` side by side (`renderer/side_by_side.rs`, **new**), and compiles `clear.wgsl` (`ensure_clear_pipeline`) lazily only when a frame emits `Primitive::Clear` | Compiling delays the first frame of a new device, and `Primitive::Clear` is unused by most apps. |
| `crates/egui-wgpu/src/egui.wgsl` | the manual texture filter is only compiled with `predictable_texture_filtering` (`override manual_texture_filtering`) | Only snapshot tests use it. On D3D12 it was half of the time for the shaders, once per pipeline. |
| `crates/egui-wgpu/src/winit.rs` | `present_clear` presents one frame of the background colour. `pause` drops the surfaces. `suspend` drops the device too, and keeps only the adapter for `reopen_device`. `prepare` creates the device and the pipelines for a window that is still hidden | On D3D12, listing the adapters opens a device on each of them and takes most of the time. |
| `crates/egui-wgpu/src/texture_snapshots.rs` | **new**: copies of the user textures, and the options of the font atlas | egui sends a texture only once, but a new device needs all of them again. The atlas is taken from the `Context`. |
| `crates/egui-wgpu/src/lib.rs` | `RenderState::create` does not list the adapters for `WgpuSetup::Existing` | used for reopening, see above |
| `crates/eframe/src/native/wgpu_integration.rs` | shows the window with `present_clear`, tracks the visibility the app asked for, and pauses and suspends the painter. A hidden window gets no surface, unless a screenshot needs one | |
| `crates/eframe/src/epi.rs` | `Frame::prepare_to_show`, for `App::logic` of a hidden app that is likely to be shown soon. The device goes away again after 10 seconds if the window stays hidden | An app in the tray can use the time while the mouse button is down on its icon. |
| `crates/eframe/src/native/winit_integration.rs` | `ResidencyTimer`: pause with the first hidden frame, suspend after 10 seconds (`HIDDEN_RESIDENCY_GRACE`) | Hiding is often short, and a new device makes restoring slow. |
| `crates/eframe/src/native/software_integration.rs` | `sync_hidden_residency` drops the CPU renderer's frame buffer after the same 10 seconds, on every platform | A hidden window needs no pixels, and the first frame after a restore is a full paint anyway. |

The API of `RenderState` and `Renderer` is the same as in upstream, so the web painter and apps with
paint callbacks need no changes. An app that keeps a clone of the `RenderState` keeps the device
alive, though.

The window is only shown after a frame really reached the screen: `present_clear` returns whether
it did, and otherwise the first real frame shows it.

**Coverage:** visibility, first reveal, residency and the texture copies have unit tests. Showing,
hiding and restoring needs a window and a GPU. Checked by hand on 2026-12-22 with D3D12: after 2.5
and after 12 seconds in the background, screenshots are equal to the first one, with a user texture,
a partial update of it and sub-pixel text. The log has one line for each new device
(`Created the wgpu device in …`) and for the pipelines (`Compiled the egui pipelines in …`).

Measured on 2026-12-24 (RTX 5070, D3D12, debug build of the app around it): the pipelines take 34 ms
instead of 148 ms. After `prepare` a hidden window's first frame takes 5 ms instead of 130 ms, and
`suspend` brings the video memory back to the 11 MB from before.

### 17. `egui`: a notch of the wheel ends cleanly

Upstream delivers a fixed share of what is left with every frame: 90 % of a notch within 0.1 s and
the rest in ever smaller steps. When a frame comes late, those look like a second, delayed scroll.
Each notch also starts with a jump, so the content moves by fits and starts even while the wheel
turns evenly: 3 to 19 pixels per refresh at 144 Hz and 25 notches per second. Now it is 8 to 13.

| File | Change | Why |
| --- | --- | --- |
| `crates/egui/src/input_state/wheel_state.rs` | `Glide`: a critically damped motion of third order, solved exactly for any frame time. Half of a notch after 33 ms, 99 % after 105 ms. A rest of 0.2 points or less, and whatever is left when the scroll action is over, is delivered at once | Speed and acceleration change without a jump, equally on every display, and a notch is over when it looks like it. |
| `crates/egui/src/input_state/mod.rs` | `wheel_smoothing_dt`: the smoothing uses the measured time instead of the predicted one, except in the first frame of a notch | The frames are requested with a delay, so `stable_dt` hides that they came late. |

**Coverage:** `wheel_state::smoothing_tests` for several refresh rates, an evenly turned wheel, late frames, and
`crates/egui/tests/wheel_pacing.rs`.

### 18. `eframe`: frame-clock the CPU renderer on Wayland

Measured on Wayland (headless sway, 60 Hz output, `TASKMAN_FPS_PROBE=1`): the
CPU renderer repainted uncapped at ~350 fps. The other half of this topic, waiting instead of
polling for a requested redraw, is upstream now.

| File | Change | Why |
| --- | --- | --- |
| `crates/eframe/src/native/software_integration.rs` | `window.pre_present_notify()` before both `present_rects` calls. | Without it winit had no frame callback to throttle on, so every pointer-motion or wheel event of a drag repainted the whole window at the event rate (a 1000 Hz mouse is 1000 fps). `egui-wgpu` already does this. |
| `crates/eframe/src/native/software_integration.rs` | `paintable` no longer makes its first-frame exception for a hidden **Wayland** window (`is_wayland()` from the raw window handle). | On Wayland a present maps the surface. A window the app hid before its first present (start minimized to the tray), or one waiting for its remap configure ([TaskMan's winit patches](https://github.com/aufkrawall/taskman/blob/main/vendor/winit/TASKMAN-FORK.md) §5), must never present. Windows keeps the exception its reveal relies on. |

**Coverage:** behavioural, verified in a headless sway (`WLR_BACKENDS=headless`,
own `XDG_RUNTIME_DIR`) on the 0.36.1 base: continuous-repaint CPU before/after, and a tray round
trip (start minimized → second launch restores → close to tray → restore). The
winit side's transition rule has a unit test; the event-loop and present paths
need a compositor and have no automated test.

### 19. `egui_software`: span-exact triangle fill, libm-free rounding, per-triangle white texel

Profiled with callgrind on a scripted scroll (`TASKMAN_SCROLL_PROBE`, Processes
page): `triangle_impl` alone was ~30 % of the instructions, `roundf` ~13 % and
bilinear sampling ~13 %.

| File | Change | Why |
| --- | --- | --- |
| `crates/egui_software/src/raster.rs` | `row_span` solves each row's covered pixels from the three integer edge functions (one division per edge); all three paths fill only that span. | The per-pixel inside test over the bounding box rejected half of every rect's two triangles and re-tested the same pixels for every triangle of a rounded shape's fan. Same integers, same fill rule, so the covered pixels are identical (`row_span_covers_exactly_the_pixels_the_per_pixel_test_accepts`). |
| `crates/egui_software/src/raster.rs`, `texture.rs` | `round_to_u8` / `floor_exact` replace `round().clamp(0,255)` and `floor()` in blending and bilinear sampling. | Baseline x86-64 has no `roundss`, so each was a libm call per channel. Both are bit-exact (tests sweep the half-integer neighbourhoods and the non-finite values). |
| `crates/egui_software/src/lib.rs` | `paint_mesh` treats a triangle whose three UVs are `WHITE_UV` as untextured even when the mesh is not all-white. | One textured vertex (a prepared disc, an image) in a batch sent every flat fill and feathered edge of that batch through a bilinear fetch of the white texel. This is the same rule the mesh-level check already applied. |

**Coverage:** the unit tests above, plus the existing renderer parity and
watertightness tests. Measured at 1650×1080: 8.8 → 7.0 ms paint per scrolling frame.
Follow-ups in the same files: `round_exact` (vertex snapping, three per triangle) and
a direct 2×2 fetch in `bilinear` when the footprint is inside the texture, where every
wrap mode is the identity.

### 20. `egui_software` + `eframe`: incremental repaint into an older buffer (Wayland)

softbuffer's Wayland backend alternates two `wl_shm` buffers, so every leased buffer
reports age 2. `should_force_full_paint` treated any age other than 1 as a full
repaint, so on Wayland every frame repainted the whole window, an idle one-cell
telemetry tick included.

| File | Change | Why |
| --- | --- | --- |
| `crates/egui_software/src/damage.rs` | `DamageTracker` keeps `history`: the tiles each of the last `MAX_BUFFER_AGE - 1` planned frames changed (bit-packed into reused `Vec<u64>` slots). `plan(.., buffer_age, ..)` repaints this frame's changes ∪ the last `age - 1` entries; age 0, an age beyond the record, or a geometry change is a full repaint. `coalesce_dirty_rects` uses greedy minimum-waste pairwise merging (absorbing overlaps for strict disjointness, capping at `MAX_DIRTY_RECTS = 12`) and collapses to the bounding box when ≥ 3/4 of it is dirty. | A buffer of age `n` holds the frame `n` presents ago, so it lacks exactly those changes. Greedy merging keeps widely separated dirty islands (such as sidebar cards and a chart edge) separate instead of repainting the whole window, while still capping fragmented strip counts. |
| `crates/egui_software/src/{lib.rs,span.rs,raster.rs,text.rs,curves.rs,math.rs,target.rs,texture.rs}` | `paint_shapes_damaged_aged` (with clear-elision via leading opaque `fast_rect` strip subtraction) and `forget_unpresented_frame`; shared libm-free rounding helpers (`math.rs`); persistent `Tessellator` and scratch buffer reuse; fast paths for axis-aligned integer-width `LineSegment`s, axis-aligned non-atlas textured rects (1:1 and scanline-hoisted), and rounded/stroked rect interior splits; 4-pixel auto-vectorizable SWAR integer span blending (shared by `span::fill` and translucent uniform triangles); hoisted per-run text curve lookup, direct 4-vertex glyph quad scanning, single-table achromatic LCD blending, and divide-free integer grayscale blending. | Eliminates redundant 15 MB clears, libm `roundf`/`floorf`/`ceilf` calls, per-frame tessellator/scratch allocations, triangle overhead on icons/dividers/rounded cards, and per-glyph curve/float blending overhead while preserving parity with the tessellator. |
| `crates/eframe/src/native/software_integration.rs` | Passes the buffer age; `should_force_full_paint` forces full only for age 0. An unchanged frame on a visible Wayland window is committed with a 1×1 damage rect; any frame that is not presented calls `forget_unpresented_frame`. | Without the token commit, a repaint request that changes no pixel got no frame callback and spun the loop (the scroll probe hit ~3,500 fps). |

**Coverage:** `tests/buffer_age.rs` simulates 2- and 3-buffer rings (softbuffer's
aging rule), with unchanged frames presented and skipped, and requires every
presented buffer to equal a full repaint bit for bit. The 2-buffer test also
requires the steady-state frames to be partial. Measured (headless sway, 4K at 1.5×):
idle Processes page UI thread 1.4 % → 0.3 %, scripted scroll 45 % → 29 %.

### 21. Alpha correction for glyph coverage (all renderers)

How heavy text looks depends on its color. `epaint::text::GlyphBlend` corrects coverage with the
formula of DirectWrite, which Microsoft published in Windows Terminal under the MIT license. LCD text
always uses it. Grayscale text uses it with `FontColorTransferFunction::AtBlend`: the atlas then
stores raw coverage, because all text colors share it. A renderer that does not know the variant
draws raw coverage. With the variant off, grayscale output is byte-identical to upstream.

| File | Change | Why |
| --- | --- | --- |
| `crates/epaint/src/text/glyph_blend.rs` | **new** — `GlyphBlend`, the formula and its parameters | One definition; the shaders implement the same steps |
| `crates/epaint/src/image.rs` | `AtBlend` variant | |
| `crates/epaint/src/text/{mod.rs,font_face.rs}` | `text_grayscale_contrast`; exact curves (`flatten_curves`) under `AtBlend` | Windows has a separate contrast for grayscale text |
| `crates/egui/src/style/visuals.rs` | destructures the new `TextOptions` field | exhaustive pattern |
| `crates/egui_software/src/{curves.rs,text.rs,raster.rs,lib.rs,damage.rs}` | **new** `TextCurves`: tables for the last 16 text colors, and direct evaluation for interpolated colors; `Painter::set_text_options`; the parameters are part of `FrameKey` | Blit and triangle paths stay in agreement (`tests/text.rs`), a new parameter repaints |
| `crates/egui-wgpu/src/{egui.wgsl,egui_lcd.wgsl,renderer.rs}` | `corrected_text_alpha`, used by the LCD shader and by `gray_text_texel` in `fs_main_*`; the font atlas is drawn with a second uniform bind group whose `font_atlas` flag is 1 (no extra pipeline) | The shader must tell glyph coverage from user textures; a third pipeline would cost startup compile time |
| `crates/egui_glow/src/{painter.rs,shader/fragment.glsl}` | the same formula for grayscale text, set per mesh (only for `TextureId::default()`), `Painter::set_text_options` | OpenGL draws the same weight |
| `crates/egui_glow/{tests/grayscale_text.rs,Cargo.toml}` | **new, manual** — the Glow shader against `egui_software` in a hidden window's context: GLSL 1.20 and 1.40, dithering on and off, 1.0-2.0 `ppp`; dev-dependencies for it | Glow has no wgpu test renderer |
| `crates/eframe/src/native/{software_integration,glow_integration}.rs` | publish the atlas's `TextOptions` to the painter before painting | |
| `crates/egui_kittest/{src/wgpu.rs,tests/subpixel_text.rs}` | `set_text_options`; CPU-vs-GPU parity of LCD and grayscale text, light and dark, corrected and plain, with a bundled and a system font at 1.0-2.0 `ppp`, on every backend; `CLEARCPU_PARITY_DUMP=<dir>` keeps failing frames | Hardware evidence for the shader paths, with bounds taken from measurements |

**Coverage:** `epaint` tests the formula against values measured from Direct2D, and the coverage of
round glyphs against an eight times larger one. `egui_software` covers the tables, the cache and the
damage key; `tests/text.rs` `identical_with_the_grayscale_alpha_correction`; `egui-wgpu` uniform
layout and Naga validation; the manual hardware suite. On sRGB targets the ordinary pipeline blends
every fill in linear space, so grayscale text there is reported but not bounded. A second manual test
(`egui_glow`'s `grayscale_text`) compares the Glow shader.

### 22. `eframe` + `egui-wgpu`: frame pacing on X11, deferred live resize, hidden Wayland start

| File | Change | Why |
| --- | --- | --- |
| `crates/eframe/src/native/frame_pacer.rs` | **new**: `FramePacer` allows one frame per display refresh on Windows and X11. X11 follows a timer (`RawInput::predicted_dt`) | Wayland paces redraws by the frame callback (#18). On Windows and X11 a software present returns at once and winit's `pre_present_notify` does nothing, so continuous repaint requests (a spinner, a fading scroll bar, a tooltip wait) ran uncapped: a spinner drew 3,900 frames per second on a 144 Hz display and used a whole core. |
| `crates/eframe/src/native/display_clock.rs` | **new**, Windows only: `DisplayClock`, a thread that waits for the vertical blank of the window's monitor (`D3DKMTWaitForVerticalBlankEvent`) and then repaints the window. It sleeps while no repaint is wanted. | A timer drifts against the display: Windows reports 143 for 143.98 Hz, so about once per second a refresh showed no new frame or skipped one. `DwmFlush` knows only one clock for all monitors. |
| `crates/eframe/src/native/software_integration.rs` | Damage rects reach the window with one copy, see #27. `RawInput::time` is the start of the refresh | Windows could show a window between two of up to 12 copies: scrolled text next to its old place. The motion of a frame must not depend on when the event loop got to it. |
| `crates/eframe/src/native/{winit_integration,run,software_integration}.rs` | `WinitApp::postpone_frame()` (default `None`); `check_redraw_requests` moves a due repaint to the time it returns. The CPU renderer asks its `FramePacer`, and tells it about input. | the call sites |
| `crates/eframe/src/native/software_integration.rs` | `runs_logic_only()` with a `ran_ui_once` flag: a hidden **Wayland** window drops to `App::logic` after its first UI pass instead of after its first present. | #18 forbids a hidden Wayland window to present, so `has_presented_once` never became true and a start minimized to the tray ran the whole UI on every tick until it was first opened. |
| `crates/egui-wgpu/src/winit.rs` | `on_window_resized` on Linux records the size and sets `needs_reconfigure`; the next paint configures. Painters with a depth or MSAA target keep the immediate path. | X11 can deliver several sizes between two frames, and each `Surface::configure` rebuilt the swapchain and waited for the GPU. |

- A repaint is delayed, never dropped. The first frame of an idle window is immediate.
- Input does not wait: a window event that repaints also opens the slot. Mouse moves and the wheel
  are the exception. They move something over many frames, which only looks even with one frame per
  refresh. The first one after a pause is still shown at once.
- On X11, the slots follow a timer, not the display's vertical blank, so this does not prevent
  tearing or an occasional repeated frame there.
- A frame that takes longer than a refresh is followed by one at the start of the next refresh, so
  a slow machine gets an even, lower rate.
- While the user moves or resizes a window or has its system menu open, Windows runs its own
  message loop and winit's `WaitUntil` never fires. The repaint of the `DisplayClock` arrives
  anyway.
- Without a refresh to wait for (remote session, display asleep), the thread sleeps for the refresh
  interval instead. If nothing comes for 100 ms, the event loop paints on its own.
- macOS is not limited here; whether it needs it was not checked.

**Coverage:** the tests in `frame_pacer.rs` run a spinner and a fade on a simulated clock and count
the frames; `runs_logic_only` has a unit test. The event-loop wiring, the `DisplayClock` and the
swapchain path need a real window and have no automated test. On Windows they were measured with
temporary tracing at 144 Hz, while the wheel turned and while a scroll bar was dragged with 1000
mouse moves per second: one frame per refresh, always 2.5 to 3.2 ms after its start. Other refresh
rates and several monitors were not measured.

### 23. `epaint`: `TexturesDelta` drop assert must not double-panic during unwind

| File | Change | Why |
| --- | --- | --- |
| `crates/epaint/src/textures.rs` | `Drop` skips its `debug_assert!` while `std::thread::panicking()` | A failed UI-test assertion unwinds through a `FullOutput` whose `textures_delta` was not cleared yet; the drop assert then double-panicked into a SIGABRT that killed the whole `tm-app` test binary and hid the failure count (aufkrawall/taskman#7). ~90 `out.textures_delta.clear()` call sites in TaskMan's tests make the test-side direction ("clear before asserting") impractical, so the guard lives here. Std-only and behavior-preserving on normal paths, so this stays plausibly upstreamable. |

### 24. `egui`: fade text without copying its galley

| File | Change | Why |
| --- | --- | --- |
| `crates/egui/src/painter.rs` | `multiply_opacity` sets `TextShape::opacity_factor` for texts, and scales their extra underline, instead of rewriting the vertices | The galley is shared with the galley cache, so rewriting it meant copying the whole layout of every disabled or faded text on every frame. The copy also has a new address each time, and the damage tracker (#12) takes that for a change. |

The colors are the same: the tessellator and the CPU painter multiply with the same function, after
they resolved the fallback and override colors.

**Coverage:** `crates/egui_software/tests/faded_text.rs` compares the tessellated vertices with the
old way, and checks that a static frame with faded text repaints nothing.

### 25. `epaint` + `egui`: allocation-free galley cache hits, reusable glyph raster scratch, lock-free AccessKit checks

| File | Change | Why |
| --- | --- | --- |
| `crates/epaint/src/text/{galley_cache.rs,fonts.rs}` | `GalleyCache::layout_simple` hashes `(text, font_id, color, wrap_width)` directly via a stack-allocated 1-element slice matching `LayoutJob::simple`'s `Hash` impl, avoiding `Vec<LayoutSection>` allocation on cache hits | Every `FontsView::layout` / `layout_no_wrap` hit previously allocated a `Vec<LayoutSection>` only to hash and drop it. |
| `crates/epaint/src/text/{font_face.rs,subpixel.rs}` | Per-thread `RasterScratch` reuses `kurbo::BezPath`, `vello_cpu::RenderContext`, `Pixmap`, `Resources`, and LCD filter row buffer across glyphs; `filter_rgba_alpha_row` reads stride-4 alpha directly without an intermediate `samples: Vec<u8>` | Opening a dialog or warming new font weights rasterizes dozens of glyphs at once; allocating a fresh `vello_cpu` context and pixmap per glyph dominated first-pass frame times. |
| `crates/egui/src/context.rs` | `ContextShared` mirrors `is_accesskit_enabled` / `accesskit_ever_enabled` in atomics so `is_accesskit_enabled`, `accesskit_node_builder`, `has_accesskit_node`, and `register_accesskit_parent` skip the `Context` lock while AccessKit is off | Tables and custom widgets probe AccessKit hooks on every row/cell even when no screen reader is active. |

**Coverage:** `galley_cache::tests::hash_simple_job_matches_layout_job_simple`,
`subpixel::tests::filter_rgba_alpha_row_matches_filter_row_bit_for_bit`,
`context::tests::test_accesskit_enabled_atomic_mirror`, plus all existing `epaint`/`egui` tests.

### 26. `egui_software`: large changes are painted by several threads

| File | Change | Why |
| --- | --- | --- |
| `crates/egui_software/src/parallel.rs` | **new**: splits the target into horizontal bands with about the same number of dirty pixels and paints them with up to four threads | One thread needed 4.7 ms for a scrolled frame of 3840x2110 pixels, more than a refresh of a 240 Hz display takes. Four need 2.7 ms. |
| `crates/egui_software/src/target.rs` | `Target::split()`; a band keeps the coordinates of the whole target and ignores other rows | No `unsafe`, and the painting code does not know about bands. |
| `crates/egui_software/src/lib.rs` | `Brush` holds what one thread needs; `Painter::set_max_threads()` | Glyph tables, tessellator and buffers cannot be shared. |

- Fewer than 800,000 changed pixels are painted by the calling thread alone, so typing, hovering and
  small animations start no thread. The threads end with the frame.
- Together, four threads do 20 to 24 % more work than one, for starting them and for shapes that lie
  in several bands.
- At 2100x1380 pixels, painting takes 0.8 ms instead of 1.8 ms.

**Coverage:** `crates/egui_software/tests/threads.rs` compares every pixel of several frames painted by
one, two, three and five threads. The bands have unit tests in `parallel.rs`. Times were measured on an
8-core Ryzen 7 5700X.

### 27. `eframe`: pictures of the CPU renderer do not tear on Windows

| File | Change | Why |
| --- | --- | --- |
| `crates/eframe/src/native/swap_chain.rs` | **new**: `SwapChain` shows pictures through a flip-model swap chain of WARP, called through hand-written COM tables | Windows starts to read a window about 1 ms after `BitBlt` starts to write to it. A copy of 3840x2088 pixels takes 1.5 ms. |
| `crates/eframe/src/native/software_integration.rs` | every window gets a swap chain with its first picture; without WARP, `BitBlt` copies everything that changed at once | Up to 12 separate copies per frame showed old and new parts of a scrolled list together. |
| `crates/eframe/Cargo.toml` | `windows-sys` features `Win32_System_LibraryLoader` and `Win32_System_Threading` | `d3d11.dll` is loaded only when it is needed. Waiting for Windows. |

- WARP runs on the CPU and only copies here; the painter still draws. The graphics driver is not
  loaded. A swap chain of the driver was as fast, but took 112 MB more private memory.
- Until `.13`, only windows from 1.5 million pixels on had a swap chain. Smaller ones tore less often,
  but they did. For a small window it costs about 1 MB of memory and once 10 to 18 ms.
- Without WARP, the window keeps `BitBlt`. Once a window had a swap chain, `BitBlt` no longer works
  on it. So a surface remembers that while its window is hidden and its memory is freed.
- Nothing keeps WARP from writing to a buffer that Windows still reads. Until `.13`, a large window tore
  because of that when it was shown again after it had been hidden or covered, about once each time.
  So `SwapChain::show` waits until Windows reports the last picture as shown (frame latency object, one
  picture at most, sync interval 1). Both are needed: without the sync interval, Windows reports a
  picture as shown too early, and without the wait, up to 90 % of the pictures tore. A third buffer
  instead of the wait made it rare, but did not prevent it.
- The wait took 0.2 to 0.4 ms on average and 6.5 ms at most (143 Hz). If input repaints faster than the
  display refreshes, a picture can be shown up to one refresh later than before. If Windows reports
  nothing for 100 ms, the picture is shown anyway, and later ones do not wait until it caught up.
- The buffers take turns. Each picture also uploads what changed with the one before.
- Not used: `UpdateLayeredWindow` on a child window. It does not tear either, but takes 1 ms longer
  for each frame and needs an entry in the manifest of the app.

**Coverage:** `swap_chain::tests` shows pictures of changing size in a hidden window, which calls every
function of the COM tables. `a_small_window_gets_a_swap_chain` covers the choice, and
`a_buffer_is_free_only_after_every_picture_was_shown` the counting of reports. Tearing was measured with the desktop duplication API, in another process
than the one that shows the pictures (pictures of one grey level each, 144 Hz):

| Copy | torn |
| --- | --- |
| 2560x1440, `BitBlt` in 12 pieces | 33 % |
| 2560x1440, `BitBlt` in one piece | 0 % |
| 3840x2088, `BitBlt` in one piece, started 2 / 3 / 5 ms after the refresh | 1.8 / 0.9 / 30 % |
| 3840x2088, WARP, the same | 0.3 / 0.3 / 0 % |

A second measurement gave every present a number, which was written into columns of the picture, and
compared each picture on the screen with the presents up to that number. It covers partly changed
pictures as well (143 Hz, present shifted by 0 to 7 ms, or several presents per refresh):

| Window | torn |
| --- | --- |
| 3840x2054, `BitBlt` | 3 of 601 |
| 1458x944, `BitBlt`, one present per refresh | 3 of 1,044 |
| 1458x944, `BitBlt`, several presents per refresh | 10 of 1,151 |
| 2978x1844, WARP without the wait, hidden and shown again and again | 49 of 1,117 |
| 2978x1844, WARP without the wait, covered and uncovered | 21 of 662 |
| 2978x1844, WARP, both of these | 0 of 3,881 |
| all sizes, WARP, scrolled, resized, moved, minimized, with busy CPU cores | 0 of about 18,000 |

The missing wait may also explain the 0.3 % that the first measurement showed for WARP. Not measured:
several monitors, remote sessions, a display that is asleep, and other versions of Windows than 11.

### 28. Preserve subpixel text on opaque parts of transparent windows

- `egui_software::Target::with_format(PixelFormat::Argb)` enables premultiplied
  source-over throughout the painter. The default XRGB target retains its zero high byte.
  At each glyph pixel the destination alpha selects LCD or one corrected grayscale coverage.
- `egui-wgpu` uses an R8 pass over the clipped meshes to prove which pixels are opaque.
  Clears erase that proof. A custom callback invalidates it for the whole viewport.
  `egui_kittest` exercises both sides of the boundary on UNORM and sRGB targets.
  The dual-source and three-channel pipelines share `egui_lcd.wgsl`. The latter
  replays atlas meshes with one write mask per color and writes alpha once.
- `eframe` reports the negotiated root surface via `IntegrationInfo::transparent_surface`.
  The software path uses WARP and DirectComposition on Windows and two ARGB8888
  shared-memory buffers on Wayland. A DX12-only wgpu setup using `DxgiFromVisual`
  shares the Windows creation path. Native materials and text preferences belong to the app.

## Rebase runbook

```
git fetch upstream --tags
git rebase --onto <new-base> <old-base> clearcpu
```

A base is an upstream release tag or a commit of upstream's `main`. The current one is at the top of
this file.

Keep one commit per topic. Between rebases, fixes are ordinary commits with a `Topic:` line, so
published history stays intact. During the rebase, fold each into its topic commit
(`git rebase -i`), and drop a commit once upstream has an equivalent.

The last state on the old base must have a published `<egui version>-clearcpu.<n>` tag before the
branch is replaced, or projects that pinned it lose their commit.

After the rebase:

1. Re-check the inventory above and update the sections whose files changed.
2. Port upstream's changes to `glow_integration.rs` into `software_integration.rs` (#4).
3. Run `python scripts/check_fork.py` and, after changes to GPU text, the manual hardware
   suite. Both are described in `llm-wiki/build.md`.
4. The raw-input test in `cargo test -p eframe` must stay green: it goes red when a conflict
   resolution loses the `listen_device_events(Never)` call (#9) or a winit bump changes where
   raw input is registered. Fix the call site; do not delete the test.
5. In a project that uses the fork, `cargo tree -d` must show no duplicated egui crate. Two copies of egui produce
   errors like ``expected `egui::Context`, found `egui::Context` ``.

### Rebase tripwires

Things that are safe today but would silently break the sub-pixel path:

- **Atlas LCD tag.** Every non-empty LCD texel uses `alpha = 0` with non-zero RGB. Zero
  coverage is `(0,0,0,0)`; premultiplied color/emoji glyphs must retain non-zero alpha or
  gain a separate per-texel coverage/color mask. Do not infer color glyphs from RGB alone.
- **WGPU pipeline selection.** The LCD pipeline must remain restricted to
  `TextureId::default()` with non-`WHITE_UV` geometry, a working per-channel pipeline,
  the active sub-pixel mode and an atlas state that actually contains LCD tags. Relaxing
  any one of those conditions reinterprets solid UI geometry, ordinary textures or
  grayscale/color glyphs as coverage.
- **`TextOptions` gaining fields upstream.** `TextOptions::same_atlas_contents` and
  `TextOptions::same_options` decide whether a change rebuilds the font atlas or updates
  blend-only parameters in place; any new upstream field must be added to both.
- **`GalleyCache::hash_simple_job` vs `LayoutJob::simple`.** `hash_simple_job` (#25) mirrors
  the `Hash` representation of `LayoutJob::simple` without allocating a `Vec<LayoutSection>`.
  If upstream adds or reorders fields on `LayoutJob`, `LayoutSection`, or `TextFormat`,
  `hash_simple_job` must be updated in lockstep (`hash_simple_job_matches_layout_job_simple`
  catches drift).
- **`epaint::Vertex` layout changes.** The software rasterizer reproduces the glow shader
  against this exact layout.
- **`RowVisuals` / `glyph_vertex_range` changes** in `text_layout.rs`. The software text path
  consumes that mesh directly; it is the reason our glyph geometry is provably identical to
  the GPU backends rather than a reimplementation.
- **Hidden GPU suspension.** Do not drop `RenderState` without clearing
  `EpiIntegration::frame.wgpu_render_state` and preserving the copies in `TextureSnapshots`.
  Dropping it without replay loses glyph/icon textures; leaving any render-state clone keeps
  the device and VRAM resident.
- **First-frame reveal.** A final root `Visible(false)` must reach
  `EpiIntegration::post_rendering(..., false)` or a start-in-tray launch flashes and can keep
  a hidden surface allocated.
