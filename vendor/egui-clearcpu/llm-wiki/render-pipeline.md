# Render Pipeline

Last verified: 2026-12-25.

Primary sources: `crates/egui_software/`, `crates/egui-wgpu/src/{renderer.rs,egui_lcd.wgsl}`,
`crates/epaint/src/text/{font_face.rs,subpixel.rs,glyph_blend.rs}`, `crates/eframe/src/native/software_integration.rs`.

## Layers

```
app                      decides sub-pixel mode, filter, gamma, contrast
  |  style.visuals.text_options
epaint                   3x horizontal rasterization -> per-channel coverage in the atlas
egui-wgpu                dual-source or separate channel draws for the font atlas
egui_software::Painter   shapes -> pixels
  |-- text               glyph blit with per-channel blending
  |-- aligned rect       span fill
  \-- anything else      epaint tessellator -> triangle rasterizer
eframe Renderer::Software
  |-- Windows            own DIB section -> WARP swap chain (one BitBlt if there is no WARP)
  \-- X11/Wayland/macOS  softbuffer
```

## What the app has to decide

The fork never reads system settings. Sub-pixel text is off until the app sets
`TextOptions::subpixel`, and it looks worse than grayscale where it does not fit. Turn it on only
if all of these hold:

- **The renderer can blend it.** The software renderer always can. For wgpu, ask
  `Renderer::supports_subpixel_text(&device)`. Glow cannot.
- **The display has horizontal RGB or BGR stripes** and the user has sub-pixel smoothing enabled.
- **Nothing rescales the window afterwards:** no remote desktop, no DPI-unaware process, no
  rotated display.

`text_gamma`, `text_contrast` and `text_grayscale_contrast` normally come from the platform. On
Windows, DirectWrite's `IDWriteRenderingParams1` has all three. For the look of FreeType with cairo,
set gamma 1 and both contrasts 0. For grayscale text they apply only with
`FontColorTransferFunction::AtBlend`.

## Rules that must not break

**A sub-pixel atlas is a contract.** With `SubpixelMode::Off` a texel is `(c, c, c, c)`. With
sub-pixel coverage, every non-empty texel is `(cov_r, cov_g, cov_b, 0)`: zero alpha is the tag,
never coverage. Empty texels are `(0, 0, 0, 0)`; colour glyphs keep a non-zero alpha. Renderers
read the mode from the atlas's own options, so rasterization and blending cannot disagree.

**The LCD pipeline is used only for glyphs.** That means `TextureId::default()`, not all vertices
at `WHITE_UV`, sub-pixel mode on, and an atlas that contains tagged texels. Relaxing any of these
treats plain geometry or images as coverage. If the pipeline is missing, tagged texels are
uploaded as mean coverage, so text becomes grayscale instead of invisible.

**Transformed text is grayscale.** Rotated, scaled or fractionally placed glyphs do not map one
texel to one pixel. Both renderers average the coverage in that case. Keeping the fringes would be
visibly wrong.

**The software renderer reimplements `egui_glow`; it does not invent its own rules.** Gamma-space
multiply, premultiplied blending, the rounding of clip rects and the half-texel offset all match
on purpose. Where a comment says "matches the GPU", changing the code changes output.

**No coverage anti-aliasing in the rasterizer.** epaint already builds anti-aliasing into the
geometry as a feathered edge. Adding coverage would count it twice and soften the whole UI.

**Shared edges are drawn exactly once.** Edge functions use 28.4 fixed point with a strict
top-left rule. Float edge tests leave cracks or blend a pixel twice, which shows as a bright seam
in translucent areas.

**Everything global that changes pixels belongs in `damage::FrameKey`.** A missing entry does not
fail a test by itself; it shows up as a region that is not repainted.
`global_render_state_changes_force_full_damage` changes one input at a time and needs a new case
for each new entry.

**Only the surface knows how old its buffer is.** An incremental repaint is correct only if the
missing frames are repainted too. The age comes from softbuffer or from the DIB, never from a
local "already presented" flag. A DIB that is kept for another window size reports age 0. Wayland
alternates two buffers, so an age of 2 is normal there.

**A clip must not change a pixel inside of it.** Damage tracking repaints single tiles, and with much
to paint, several threads each paint a band of rows (`parallel.rs`). Code whose result depends on where
the clip or the target starts would show seams there. `tests/threads.rs` compares every pixel.

**On Windows, never show a frame with `BitBlt` if there is another way.** Separate copies tear, and so
does a single one now and then, at every window size. So all windows use a WARP swap chain
(`swap_chain.rs`), and `BitBlt` has no effect on a window that ever had one. WARP does
not wait for Windows on its own, so only write to a buffer after the last picture was reported as shown.
Measure tearing from another process than the one that presents. The process is listed in Windows' GPU
counters, but only for the "Microsoft Basic Render Driver", which is WARP.

**Paint and present errors are not fatal.** They are logged, the surface counts as unpainted, and
a retry follows after 50 ms. No synchronous repaint may be scheduled from inside `WM_PAINT`; it
would re-enter the paint.

**A hidden window must not keep the GPU alive.** `Frame`'s render state has to be cleared together
with the painter's, and managed textures are replayed from CPU copies afterwards. The font atlas
is replayed from `Context::fonts` instead of being copied.

## Sub-pixel rasterization

- Glyphs are filled at 3x horizontal resolution, then a symmetric 5-tap filter turns the samples
  into RGB coverage. The filter trades some sharpness for much less colour fringing.
- Bounds grow by one whole pixel per side. That keeps glyph offsets on whole pixels, which the 1:1
  blit depends on.
- Hinting runs against the real pixel grid, not at 3x.
- Fonts with their own hinting instructions use the LCD hinting mode. Autohinted fonts keep the
  requested mode, because the LCD mode would drop their horizontal grid-fitting.
- BGR swaps red and blue while blending. The filter is symmetric, so the atlas does not change.

## Curves

`vello_cpu` flattens curves to within a quarter of a pixel, and that is fixed. In 13 px text the
error is visible: round strokes get lighter outside and heavier inside. So the outline is flattened
to 0.01 px first. This is done for sub-pixel text and with `AtBlend` only, so upstream's grayscale
output stays unchanged.

## Composited windows

With an ARGB target, keep the destination alpha through every CPU fast path and partial
repaint. LCD coverage is safe on alpha 255. At lower alpha, average raw coverage and
apply the grayscale curve before text opacity. The wgpu equivalent records a mask after
`update_buffers` and before the color pass. A zero sample proves opaque coverage.
An opaque draw later in the frame also qualifies because it replaces all earlier color.
The R8 resolve requires every MSAA sample to qualify. Keep the mask and color pass
scissors, texture filtering, clear rectangles and buffer slice order in sync.

## From coverage to alpha

Coverage used directly as alpha makes light text on dark surfaces look thin. `GlyphBlend` in
`epaint` corrects it with the formula that Microsoft published in Windows Terminal (MIT license).
Direct2D gives the same pixels: at most 2.2 of 255 apart in seven colour pairs, for ClearType and
grayscale.

```
k     = contrast * clamp(3 - 4 * luma(text), 0, 1)
a     = coverage * (k + 1) / (coverage * k + 1)
alpha = a + a * (1 - a) * ((g0 * f + g1) * a + (g2 * f + g3))   # g0..g3 depend on gamma
out   = mix(background, text, alpha)
```

- The correction depends on the text colour and not on the background. So a GPU can do it with
  fixed-function blending, on every surface, without knowing what is below.
- LCD text takes `f` per channel. Grayscale text takes one weighted mean and has its own contrast.
- The CPU renderer keeps tables for the last 16 text colours. The shaders calculate it per pixel.
- Text opacity is applied after the correction. Before it, fading would change the weight.
- GDI, and DirectWrite's GDI interop (`IDWriteBitmapRenderTarget`), blend ClearType with an older
  formula that is lighter on dark surfaces. Do not measure against them. XAML gives the same weight
  as Direct2D.

Measured with `Unorm` targets, CPU and GPU differ by at most 3 of 255, upright and italic: on D3D12
and Vulkan for LCD and grayscale text, on OpenGL for grayscale text, the only kind it draws.

sRGB targets blend in linear space. There the LCD shader converts the alpha for an assumed page:
luminance 0.13 behind light text, 0.96 behind dark text. On typical pages upright text is then at
most 5 of 255 off, italics up to 16. Grayscale text uses the ordinary pipeline, as in upstream, and
does not match there. Prefer `Unorm`, as eframe does.

LCD edges are not dithered, so CPU and GPU output stay comparable.

## Glyph positions

With `TextOptions::subpixel_binning`, glyphs sit on quarter pixels. Without it each one is rounded to
a whole pixel, and the gaps between letters are off by up to a pixel. At 13 px that is a bigger
difference to native text than everything else on this page together. Vertically, glyphs always sit
on whole pixels.

## wgpu start-up and hiding

- `Renderer` compiles its pipelines when it first needs them. So eframe can present one cleared frame
  and show the window with it before.
- The first hidden frame drops the surfaces (`pause`). After 10 seconds the device goes too
  (`suspend`). Only the chosen adapter is kept, because listing adapters is most of the cost of
  creating a device on D3D12.
- The LCD shader is validated with Naga first. Then the pipeline is compiled inside error scopes
  that wait at most 250 ms. A failure drops only the LCD pipeline.

## Open points

- SIMD span fills could speed up the CPU renderer further.
- Taking glyph bitmaps from DirectWrite would match Windows exactly, but needs unhinted layout
  advances.
- Accepted limitations are in `known-debt.md`.
