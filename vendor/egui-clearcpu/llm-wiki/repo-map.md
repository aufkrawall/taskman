# Repo Map

Last verified: 2026-12-25

Only what the fork adds or changes. `git diff --stat <base>..clearcpu` is the authority.

## New code (no rebase conflicts)

| Path | Role |
| --- | --- |
| `crates/egui_software/` | CPU rasterizer: text blits, rect/line/triangle fills, curves, damage tracking (`curves.rs`, `damage.rs`, `math.rs`, `raster.rs`, `span.rs`, `text.rs`) |
| `docs/cpu-renderer-on-windows.md` | guide for apps that use the CPU renderer on Windows |
| `crates/eframe/src/native/swap_chain.rs` | shows the pictures of the CPU renderer on Windows without tearing |
| `crates/egui_software/src/parallel.rs` | paints large changes with several threads |
| `crates/eframe/src/native/software_integration.rs` | eframe backend for it; adapted from `glow_integration.rs` |
| `crates/eframe/src/native/frame_pacer.rs` | one frame per display refresh for the CPU renderer on Windows and X11 |
| `crates/eframe/src/native/display_clock.rs` | follows the refresh of the monitor on Windows |
| `crates/epaint/src/text/subpixel.rs` | sub-pixel modes, LCD filters, coverage filtering |
| `crates/epaint/src/text/glyph_blend.rs` | shared DirectWrite-style gamma/contrast alpha correction |
| `crates/egui-wgpu/src/egui_lcd.wgsl` | dual-source shader for LCD text |
| `crates/egui-wgpu/src/renderer/lcd_text.rs` | helpers and tests for LCD text |
| `crates/egui-wgpu/src/renderer/side_by_side.rs` | concurrent shader/pipeline creation helper |
| `crates/egui-wgpu/src/texture_snapshots.rs` | texture copies for a new device |
| `crates/egui-winit/src/input_pacing.rs` | when mouse moves and wheel events repaint |
| `crates/egui_kittest/tests/subpixel_text.rs` | manual GPU suite for wgpu |
| `crates/egui_glow/tests/grayscale_text.rs` | manual GPU test for OpenGL |
| `crates/egui/tests/wheel_pacing.rs` | smoothing of a wheel notch, frame by frame |
| `crates/egui/tests/popup_scroll.rs` | popup and scroll-area regression test |
| `scripts/check_fork.py`, `scripts/local-checkout.toml` | gate, and building another project against this checkout |

## Heavily changed upstream files (expect conflicts)

| Path | What the fork does there | `FORK.md` |
| --- | --- | --- |
| `crates/egui-winit/src/lib.rs` | button release without a click, calls to `input_pacing` | #10, #13, #14 |
| `crates/egui-wgpu/src/renderer.rs` | LCD pipeline, grayscale curve, late compilation | #15, #16, #21 |
| `crates/egui-wgpu/src/winit.rs` | first cleared frame, pause and suspend, surface recovery | #13, #16, #22 |
| `crates/eframe/src/native/wgpu_integration.rs` | visibility, first reveal, residency | #13, #16 |
| `crates/eframe/src/native/run.rs` | raw input, hidden windows, control flow, software entry points | #4, #9, #13, #18, #22 |
| `crates/egui/src/input_state/` | wheel smoothing, release without a click | #13, #14, #17 |
| `crates/egui/src/memory/mod.rs` | focus inside modal layers | #6 |
| `crates/epaint/src/text/font_face.rs` | sub-pixel rasterization branch | #2 |

## Which test covers what

| Change | Test |
| --- | --- |
| Rasterizer, damage tracking, text blits | `cargo test -p egui_software` |
| Atlas, filters, text options | `cargo test -p epaint` |
| Focus, input, wheel smoothing, popups | `cargo test -p egui` |
| Repaint throttles | `cargo test -p egui-winit` |
| Texture replay, pipeline policy, WGSL validation | `cargo test -p egui-wgpu` |
| Event loop, residency, present policy | `cargo test -p eframe`, once more with `software` |
| Real GPU output | manual suite, see `build.md` |
