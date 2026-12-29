//! Native Windows text, as the ground truth for `text_compare`.
//!
//! DirectWrite rasterizes and Direct2D blends, into a bitmap in memory: no window, no GPU. That
//! is how current Windows apps draw text. GDI interop (`IDWriteBitmapRenderTarget`) blends
//! ClearType with an older formula, so it is not a reference for them.
//!
//! The parameters are Windows' defaults and not this machine's `cttune.exe` values. The app side
//! of the comparison uses the same defaults, and the result must not depend on who runs it.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_CLUSTER_METRICS, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_GLYPH_RUN,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PIXEL_GEOMETRY_RGB, DWRITE_RENDERING_MODE_DEFAULT,
    DWriteCreateFactory, IDWriteFactory1, IDWriteFontCollection, IDWriteFontFace,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, HGDIOBJ, SelectObject,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

/// How the reference antialiases.
#[derive(Clone, Copy, Debug)]
pub enum Antialias {
    ClearType,
    Grayscale,
}

/// Render `text` at `em_px` pixels in the Windows UI face with the given `advances` (pixels, one
/// per character), with the baseline starting at `(x, baseline)`, into a `width`x`height`
/// `0x00RRGGBB` buffer cleared to `bg`.
///
/// The caller passes the advances so that both sides lay the text out alike, kerning included.
#[allow(clippy::too_many_arguments)]
pub fn render(
    text: &str,
    advances: &[f32],
    em_px: f32,
    (x, baseline): (f32, f32),
    (width, height): (u32, u32),
    bg: [u8; 3],
    fg: [u8; 3],
    antialias: Antialias,
) -> windows::core::Result<Vec<u32>> {
    // SAFETY: no arguments that could be wrong.
    let factory: IDWriteFactory1 = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
    let face = system_face(&factory)?;

    let codepoints: Vec<u32> = text.chars().map(u32::from).collect();
    assert_eq!(
        codepoints.len(),
        advances.len(),
        "one advance per character"
    );
    let mut glyphs = vec![0u16; codepoints.len()];
    // SAFETY: both arrays are as long as the count.
    unsafe {
        face.GetGlyphIndices(
            codepoints.as_ptr(),
            codepoints.len() as u32,
            glyphs.as_mut_ptr(),
        )
    }?;
    // Gamma 1.8, contrast 0.5 for ClearType and 1.0 for grayscale, ClearType level 1.
    // SAFETY: takes numbers only.
    let params = unsafe {
        factory.CreateCustomRenderingParams(
            1.8,
            0.5,
            1.0,
            1.0,
            DWRITE_PIXEL_GEOMETRY_RGB,
            DWRITE_RENDERING_MODE_DEFAULT,
        )
    }?;

    let bitmap = Bitmap::new(width, height)?;
    // SAFETY: no options.
    let d2d: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?;
    // SAFETY: the properties are only read.
    let target = unsafe {
        d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        })
    }?;
    let color = |[r, g, b]: [u8; 3]| D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    };
    let run = DWRITE_GLYPH_RUN {
        fontFace: std::mem::ManuallyDrop::new(Some(face)),
        fontEmSize: em_px,
        glyphCount: glyphs.len() as u32,
        glyphIndices: glyphs.as_ptr(),
        glyphAdvances: advances.as_ptr(),
        glyphOffsets: std::ptr::null(),
        isSideways: BOOL(0),
        bidiLevel: 0,
    };
    // SAFETY: the DC and everything the glyph run points to outlive the drawing.
    let drawn = unsafe {
        target
            .BindDC(
                bitmap.dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                },
            )
            .and_then(|()| target.CreateSolidColorBrush(&color(fg), None))
            .and_then(|brush| {
                target.SetTextRenderingParams(&params);
                target.SetTextAntialiasMode(match antialias {
                    Antialias::ClearType => D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
                    Antialias::Grayscale => D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                });
                target.BeginDraw();
                target.Clear(Some(&color(bg)));
                target.DrawGlyphRun(
                    windows_numerics::Vector2 { x, y: baseline },
                    &run,
                    &brush,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                target.EndDraw(None, None)
            })
    };
    drop(std::mem::ManuallyDrop::into_inner(run.fontFace));
    drawn?;
    Ok(bitmap.pixels())
}

/// The advances DirectWrite's own layout gives `text` (pixels, one per cluster, kerning
/// included), at natural widths: how current Windows apps space text.
///
/// Fails if `family` is not installed, because DirectWrite would silently lay out another one.
pub fn natural_advances(
    text: &str,
    family: &str,
    weight: i32,
    em_px: f32,
) -> windows::core::Result<Vec<f32>> {
    // SAFETY: no arguments that could be wrong.
    let factory: IDWriteFactory1 = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
    let family = HSTRING::from(family);
    face_in(&system_collection(&factory)?, PCWSTR(family.as_ptr()))?;
    // SAFETY: the strings outlive the call.
    let format = unsafe {
        factory.CreateTextFormat(
            &family,
            None,
            DWRITE_FONT_WEIGHT(weight),
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            em_px,
            w!("en-us"),
        )
    }?;
    let utf16: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: the layout copies the text. The box is wide enough for one line.
    let layout = unsafe { factory.CreateTextLayout(&utf16, &format, 1.0e5, 1.0e3) }?;
    // There are at most as many clusters as UTF-16 units.
    let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); utf16.len()];
    let mut count = 0;
    // SAFETY: the slice carries its length, and the count is live.
    unsafe { layout.GetClusterMetrics(Some(&mut clusters), &mut count) }?;
    clusters.truncate(count as usize);
    Ok(clusters.iter().map(|cluster| cluster.width).collect())
}

/// A 32-bit top-down bitmap selected into a memory DC of its own.
struct Bitmap {
    dc: windows::Win32::Graphics::Gdi::HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    previous: HGDIOBJ,
    bits: *const u32,
    len: usize,
}

impl Bitmap {
    fn new(width: u32, height: u32) -> windows::core::Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: no DC to be compatible with means the screen.
        let dc = unsafe { CreateCompatibleDC(None) };
        // SAFETY: a new bitmap, and `bits` receives its pixels' address.
        let bitmap = match unsafe {
            CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        } {
            Ok(bitmap) => bitmap,
            Err(error) => {
                // SAFETY: created above and not used again.
                let _ = unsafe { DeleteDC(dc) };
                return Err(error);
            }
        };
        Ok(Self {
            dc,
            bitmap,
            // SAFETY: both were created above.
            previous: unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) },
            bits: bits.cast(),
            len: (width * height) as usize,
        })
    }

    /// The pixels as `0x00RRGGBB`.
    fn pixels(&self) -> Vec<u32> {
        // SAFETY: `CreateDIBSection` allocated `len` 32-bit pixels, and they live until `drop`.
        unsafe { std::slice::from_raw_parts(self.bits, self.len) }
            .iter()
            .map(|pixel| pixel & 0x00ff_ffff)
            .collect()
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: all three belong to this value and are not used after it.
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Segoe UI Variable Text (the `wght 400`, `opsz 10.5` instance TaskMan renders), else
/// Segoe UI.
fn system_face(factory: &IDWriteFactory1) -> windows::core::Result<IDWriteFontFace> {
    let collection = system_collection(factory)?;
    face_in(&collection, w!("Segoe UI Variable Text"))
        .or_else(|_| face_in(&collection, w!("Segoe UI")))
}

fn system_collection(factory: &IDWriteFactory1) -> windows::core::Result<IDWriteFontCollection> {
    let mut collection: Option<IDWriteFontCollection> = None;
    // SAFETY: writes one interface.
    unsafe { factory.GetSystemFontCollection(&mut collection, false) }?;
    collection.ok_or_else(windows::core::Error::empty)
}

fn face_in(
    collection: &IDWriteFontCollection,
    family: PCWSTR,
) -> windows::core::Result<IDWriteFontFace> {
    let mut index = 0u32;
    let mut exists = BOOL(0);
    // SAFETY: the callers' names are null-terminated and live, and the outputs are live.
    unsafe { collection.FindFamilyName(family, &mut index, &mut exists) }?;
    if !exists.as_bool() {
        return Err(windows::core::Error::empty());
    }
    // SAFETY: the collection checks the index.
    let family = unsafe { collection.GetFontFamily(index) }?;
    // SAFETY: takes numbers only.
    let font = unsafe {
        family.GetFirstMatchingFont(
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
        )
    }?;
    // SAFETY: no arguments.
    unsafe { font.CreateFontFace() }
}
