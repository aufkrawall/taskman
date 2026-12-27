//! Real per-file icons via the Windows shell (SHGetFileInfo), decoded to
//! RGBA so the GUI can upload them as egui textures. Mirrors what Task
//! Manager shows in its process lists.

use crate::win::win32::gdi::{Bitmap, Icon};
use crate::win::win32::{com, wide};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows::core::PCWSTR;

/// Give the calling thread a COM apartment before asking the shell for icons.
///
/// `SHGetFileInfo` loads icons through the shell's image lists, which need COM
/// on the calling thread; without it extraction intermittently answers with no
/// icon at all — a process row then lost its icon for no visible reason.
fn initialize_com() {
    com::ensure(COINIT_APARTMENTTHREADED);
}

/// Decoded icon: converted to straight-alpha RGBA, `w*h*4` bytes.
pub struct IconRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Extract the per-user 32x32 icon the shell shows for `path` (an executable
/// or .lnk).
///
/// An image without an icon resource of its own (lsass.exe, ntoskrnl.exe, and
/// with them every kernel pseudo-process) yields the shell's generic
/// application icon — the same "no icon" glyph Explorer draws. There is no
/// substitute drawn here: the icon theme is the shell's to decide.
///
/// Only something that looks like a file path is asked for at all: an empty
/// name makes `SHGetFileInfoW` answer with the icon of the CURRENT DIRECTORY
/// (a folder — that is how App History rows for path-less apps came to show a
/// folder glyph), and a bare name such as the kernel's `MemCompression` is
/// resolved against the working directory.
pub fn extract_icon_rgba(path: &str) -> Option<IconRgba> {
    let path = path.trim();
    if path.is_empty() || !path.contains(['\\', '/']) {
        return None;
    }
    initialize_com();
    let _serial = extract_lock();
    icon_rgba(&shell_icon(path, Default::default(), SHGFI_ICON)?)
}

/// The shell's default application icon: what Explorer shows for an `.exe`
/// that has no icon resource of its own.
///
/// `SHGFI_USEFILEATTRIBUTES` makes the shell answer from the file-type
/// association instead of touching the disk, so no file has to exist — the
/// result is the OS's generic application glyph for the current
/// theme/DPI/icon settings. The GUI paints this wherever a process has no
/// icon it could extract its own.
pub fn default_app_icon_rgba() -> Option<IconRgba> {
    initialize_com();
    let _serial = extract_lock();
    const PROBE: &str = "application.exe";
    let flags = SHGFI_ICON | SHGFI_USEFILEATTRIBUTES;
    icon_rgba(&shell_icon(PROBE, FILE_ATTRIBUTE_NORMAL, flags)?)
}

/// Serializes shell icon extraction process-wide.
///
/// The shell's icon cache is not safe for concurrent extraction: two threads
/// asking at the same time intermittently get "no icon" for a file that has
/// one (reproducible with the icon tests below, gone once the calls are
/// serialized). Extraction is ~ms and runs on one worker thread anyway, so the
/// lock costs nothing it does not already serialize.
fn extract_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// `SHGetFileInfoW` for the icon of `path`. `flags` contains `SHGFI_ICON`.
fn shell_icon(
    path: &str,
    attributes: FILE_FLAGS_AND_ATTRIBUTES,
    flags: SHGFI_FLAGS,
) -> Option<Icon> {
    let path = wide(path);
    let mut info = SHFILEINFOW::default();
    // SAFETY: `path` is NUL-terminated and outlives the call, and the size is
    // that of `info`.
    let found = unsafe {
        SHGetFileInfoW(
            PCWSTR(path.as_ptr()),
            attributes,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if found == 0 {
        return None;
    }
    // SAFETY: with `SHGFI_ICON` the caller owns the icon; without an icon the
    // handle is null.
    unsafe { Icon::own(info.hIcon) }
}

/// Convert an icon to straight-alpha RGBA.
fn icon_rgba(icon: &Icon) -> Option<IconRgba> {
    let (color, mask) = icon.bitmaps()?;
    bitmap_to_rgba(&color?, mask.as_ref())
}

/// Read a 32-bpp copy of `color`, apply the AND `mask` for icons without
/// alpha, and return straight-alpha RGBA.
fn bitmap_to_rgba(color: &Bitmap, mask: Option<&Bitmap>) -> Option<IconRgba> {
    const MAX_SIDE: u32 = 256;
    let (width, height, mut pixels) = color.read_bgra(MAX_SIDE)?;
    let (pixels_bgra, _) = pixels.as_chunks_mut::<4>();

    // Some legacy icons carry garbage/zero alpha; derive coverage from the
    // AND mask in that case.
    let has_alpha = pixels_bgra.iter().any(|px| px[3] != 0);
    let mask = mask
        .filter(|_| !has_alpha)
        .and_then(|mask| mask.read_mask(width, height));

    for (i, px) in pixels_bgra.iter_mut().enumerate() {
        let [b, g, r, a] = *px;
        *px = if has_alpha {
            [r, g, b, a]
        } else {
            // Opaque unless the AND mask bit is set (transparent).
            let (x, y) = (i % width as usize, i / width as usize);
            let transparent = mask
                .as_ref()
                .is_some_and(|(row, bits)| bits[y * row + x / 8] >> (7 - x % 8) & 1 == 1);
            if transparent { [0; 4] } else { [r, g, b, 255] }
        };
    }
    Some(IconRgba {
        width,
        height,
        rgba: pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell answers an empty name with the CURRENT DIRECTORY's folder
    /// icon and resolves a bare name against the working directory, so neither
    /// is ever asked for: both must come back empty instead of as a folder.
    #[test]
    fn blank_and_bare_names_have_no_shell_icon() {
        for name in ["", "   ", ".", "MemCompression", "Registry", "cmd.exe"] {
            assert!(
                extract_icon_rgba(name).is_none(),
                "{name:?} is not a file path"
            );
        }
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        assert!(
            extract_icon_rgba(&format!(r"{system_root}\System32\cmd.exe")).is_some(),
            "a real image path still resolves"
        );
    }

    /// The OS default application icon exists on a real Windows host and is a
    /// 32x32 RGBA image.
    #[test]
    fn default_app_icon_extracts() {
        let ic = default_app_icon_rgba().expect("the shell always has a default application icon");
        assert_eq!((ic.width, ic.height), (32, 32));
        assert_eq!(ic.rgba.len(), (32 * 32 * 4) as usize);
        assert!(
            ic.rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 0),
            "the default icon is not fully transparent"
        );
    }

    /// An image without an icon resource resolves to exactly that default, so
    /// rows for kernel pseudo-processes (no image path at all) and rows for
    /// icon-less system images show the same OS glyph instead of two
    /// different placeholders.
    #[test]
    fn icon_less_image_matches_the_default_app_icon() {
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let image = extract_icon_rgba(&format!(r"{system_root}\System32\lsass.exe"))
            .expect("lsass.exe has no icon resource, the shell returns the generic one");
        let default = default_app_icon_rgba().expect("default icon");
        assert_eq!(
            (image.width, image.height, image.rgba),
            (default.width, default.height, default.rgba),
            "the generic shell icon must be what a path-less row paints"
        );
    }
}
