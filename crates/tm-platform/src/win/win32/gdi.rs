//! GDI objects that free themselves, and what the icons need from them.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CombineRgn, CreateRectRgn, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GDI_REGION_TYPE, GetBitmapBits, GetDIBits, GetObjectW, HBITMAP, HDC,
    HRGN, RGN_COPY, RGN_DIFF, RGN_ERROR, SetWindowRgn,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfoExW, HICON, ICONINFOEXW};

use super::api::CreateCompatibleDC;

/// A device context for memory bitmaps.
pub struct MemoryDc(HDC);

impl MemoryDc {
    pub fn new() -> Option<Self> {
        let hdc = CreateCompatibleDC(None);
        (!hdc.is_invalid()).then_some(Self(hdc))
    }

    pub fn hdc(&self) -> HDC {
        self.0
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: created by `new` and owned by this value alone.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

pub struct Bitmap(HBITMAP);

impl Bitmap {
    /// # Safety
    /// Nothing else may delete `handle`.
    pub unsafe fn own(handle: HBITMAP) -> Option<Self> {
        (!handle.is_invalid()).then_some(Self(handle))
    }

    /// Width, height and the pixels as 32-bit BGRA, top row first. `None` for
    /// an empty bitmap or one with a side longer than `limit`.
    pub fn read_bgra(&self, limit: u32) -> Option<(u32, u32, Vec<u8>)> {
        let dc = MemoryDc::new()?;
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            ..Default::default()
        };
        let mut info = BITMAPINFO {
            bmiHeader: header,
            ..Default::default()
        };
        // SAFETY: without a pixel buffer and with a bit count of zero only the
        // header is filled in.
        if unsafe { GetDIBits(dc.0, self.0, 0, 0, None, &mut info, DIB_RGB_COLORS) } == 0 {
            return None;
        }
        let width = u32::try_from(info.bmiHeader.biWidth).ok()?;
        let height = info.bmiHeader.biHeight.unsigned_abs();
        if !(1..=limit).contains(&width) || !(1..=limit).contains(&height) {
            return None;
        }
        let bytes = usize::try_from(u64::from(width) * u64::from(height)).ok()?;
        let mut pixels = vec![0u8; bytes.checked_mul(4)?];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biWidth: width as i32,
                biHeight: -(height as i32), // top row first
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..header
            },
            ..Default::default()
        };
        // SAFETY: `height` rows of `width` 32-bit pixels fit into `pixels`, and
        // rows of whole 32-bit pixels have no padding.
        let rows = unsafe {
            GetDIBits(
                dc.0,
                self.0,
                0,
                height,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        (rows != 0).then_some((width, height, pixels))
    }

    /// Bytes per row of a black-and-white bitmap that covers `width` x
    /// `height` pixels, as [`Self::read_mask`] returns them.
    ///
    /// Rows of a device-dependent bitmap end on 16 bits, not on 32 like those
    /// of a DIB. Assuming the latter sheared the transparency mask of every
    /// icon without alpha whose width is an odd multiple of 16.
    pub fn mask_row_bytes(&self, width: u32, height: u32) -> Option<usize> {
        let mut bitmap = BITMAP::default();
        // SAFETY: the pointer and the size describe `bitmap`.
        let written = unsafe {
            GetObjectW(
                self.0.into(),
                size_of::<BITMAP>() as i32,
                Some((&raw mut bitmap).cast()),
            )
        };
        let row = usize::try_from(bitmap.bmWidthBytes).ok()?;
        (written != 0
            && bitmap.bmBitsPixel == 1
            && row >= width.div_ceil(8) as usize
            && bitmap.bmHeight.unsigned_abs() >= height)
            .then_some(row)
    }

    /// The rows of a black-and-white bitmap, and the bytes in each.
    pub fn read_mask(&self, width: u32, height: u32) -> Option<(usize, Vec<u8>)> {
        let row = self.mask_row_bytes(width, height)?;
        let mut bits = vec![0u8; row.checked_mul(height as usize)?];
        let size = i32::try_from(bits.len()).ok()?;
        // SAFETY: at most `size` bytes are written, and `bits` has them.
        let written = unsafe { GetBitmapBits(self.0, size, bits.as_mut_ptr().cast()) };
        (written != 0).then_some((row, bits))
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: owned by this value alone, see `own`, and never selected
        // into a device context.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

pub struct Icon(HICON);

impl Icon {
    /// # Safety
    /// Nothing else may destroy `handle`, and it must not be a shared icon.
    pub unsafe fn own(handle: HICON) -> Option<Self> {
        (!handle.is_invalid()).then_some(Self(handle))
    }

    /// The color bitmap, absent for a black-and-white icon, and the mask.
    pub fn bitmaps(&self) -> Option<(Option<Bitmap>, Option<Bitmap>)> {
        let mut info = ICONINFOEXW {
            cbSize: size_of::<ICONINFOEXW>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is initialized and carries its size.
        if !unsafe { GetIconInfoExW(self.0, &mut info) }.as_bool() {
            return None;
        }
        // SAFETY: the call creates both bitmaps for its caller.
        Some(unsafe { (Bitmap::own(info.hbmColor), Bitmap::own(info.hbmMask)) })
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: owned by this value alone, see `own`.
        let _ = unsafe { DestroyIcon(self.0) };
    }
}

/// A set of rectangles that limits what a window shows.
pub struct Region(HRGN);

impl Region {
    pub fn rectangle(rect: RECT) -> Option<Self> {
        // SAFETY: takes four numbers.
        let region = unsafe { CreateRectRgn(rect.left, rect.top, rect.right, rect.bottom) };
        (!region.is_invalid()).then_some(Self(region))
    }

    /// A copy of a region this value does not own — the update region a
    /// `WM_NCPAINT` carries in `wParam`, which Windows deletes itself. The
    /// source is only read during the call and stays the caller's.
    pub fn copy_of(source: HRGN) -> Option<Self> {
        // An empty rectangle to copy into.
        // SAFETY: takes four numbers.
        let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
        if region.is_invalid() {
            return None;
        }
        // SAFETY: both regions are alive for the call; `RGN_COPY` ignores
        // the second source and overwrites the empty rectangle.
        let kind = unsafe { CombineRgn(Some(region), Some(source), None, RGN_COPY) };
        if kind == RGN_ERROR {
            // SAFETY: created above and owned by this call alone.
            let _ = unsafe { DeleteObject(region.into()) };
            return None;
        }
        Some(Self(region))
    }

    /// The raw handle, still owned by this value.
    pub fn raw(&self) -> HRGN {
        self.0
    }

    /// Cut `other` out. The kind of region that remains — `NULLREGION`
    /// when nothing is left.
    pub fn subtract(&self, other: &Self) -> GDI_REGION_TYPE {
        // SAFETY: both regions are alive, and the target may be a source.
        unsafe { CombineRgn(Some(self.0), Some(self.0), Some(other.0), RGN_DIFF) }
    }

    /// Limit `hwnd` to this region and repaint it. Whether that worked.
    pub fn limit(self, hwnd: HWND) -> bool {
        // SAFETY: the region is alive.
        let taken = unsafe { SetWindowRgn(hwnd, Some(self.0), true) } != 0;
        if taken {
            // It belongs to the window now, which deletes it.
            std::mem::forget(self);
        }
        taken
    }
}

/// Show all of `hwnd` again.
pub fn remove_limit(hwnd: HWND) {
    // SAFETY: there is no region to hand over; Windows deletes the old one.
    let _ = unsafe { SetWindowRgn(hwnd, None, true) };
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: owned by this value alone; `limit` forgets a region that a
        // window has taken.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::CreateBitmap;

    /// Pins the layout fact the mask decoder depends on: a monochrome DDB
    /// pads rows to 16 bits, not 32 (48 px -> 6 bytes, not 8).
    #[test]
    fn monochrome_rows_are_word_aligned() {
        for (side, expected) in [(16u32, 2usize), (32, 4), (48, 6), (20, 4)] {
            // SAFETY: no initial pixels are passed, and nothing else owns the
            // new bitmap.
            let bitmap = unsafe {
                Bitmap::own(CreateBitmap(side as i32, side as i32, 1, 1, None)).expect("bitmap")
            };
            assert_eq!(bitmap.mask_row_bytes(side, side), Some(expected));
            let (row, bits) = bitmap.read_mask(side, side).expect("mask");
            assert_eq!((row, bits.len()), (expected, expected * side as usize));
            // Taller than the bitmap: the rows would not be there.
            assert_eq!(bitmap.mask_row_bytes(side, side + 1), None);
        }
    }

    #[test]
    fn an_oversized_bitmap_is_not_read() {
        // SAFETY: as above.
        let bitmap = unsafe { Bitmap::own(CreateBitmap(40, 8, 1, 32, None)) }.expect("bitmap");
        assert!(bitmap.read_bgra(39).is_none());
        let (width, height, pixels) = bitmap.read_bgra(40).expect("pixels");
        assert_eq!((width, height, pixels.len()), (40, 8, 40 * 8 * 4));
    }

    /// A `WM_NCPAINT` update region belongs to Windows, so a clip works on
    /// a copy: the copy must carry the source's pixels, and cutting the
    /// source's own rectangle out of it must leave nothing.
    #[test]
    fn a_copied_region_carries_the_sources_area() {
        use windows::Win32::Graphics::Gdi::NULLREGION;

        let rect = RECT {
            left: 0,
            top: 0,
            right: 10,
            bottom: 10,
        };
        let source = Region::rectangle(rect).expect("source");

        let copy = Region::copy_of(source.raw()).expect("copy");
        let same = Region::rectangle(rect).expect("same");
        assert_eq!(copy.subtract(&same), NULLREGION);

        // A copy cut by a disjoint rectangle stays non-empty: it really
        // carried the source's area instead of starting out empty.
        let copy = Region::copy_of(source.raw()).expect("copy");
        let disjoint = Region::rectangle(RECT {
            left: 20,
            top: 20,
            right: 30,
            bottom: 30,
        })
        .expect("disjoint");
        let kind = copy.subtract(&disjoint);
        assert!(kind != NULLREGION && kind != RGN_ERROR);
    }
}
