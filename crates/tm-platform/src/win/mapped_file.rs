//! Read-only file mappings that live as long as the process.

use std::fs::File;
use std::io::{Error, Result};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
};
use windows::core::PCWSTR;

/// The contents of a file, without a private copy of them.
///
/// The pages come from the system's file cache and are shared with every other program
/// that maps the file. The file stays open, so nobody can change it, but it can still be
/// renamed or replaced. Meant for files on the system drive such as fonts: a drive that
/// disappears would take the pages with it.
pub fn map_for_process_lifetime(path: &Path) -> Result<&'static [u8]> {
    Ok(map_for_process_lifetime_if(path, |_| true)?.expect("unconditional accept"))
}

/// Like [`map_for_process_lifetime`], but unmaps the view and closes the file
/// if `accept` rejects the contents — avoiding a permanent handle and address
/// space leak on unreadable or unsupported candidates.
pub fn map_for_process_lifetime_if(
    path: &Path,
    accept: impl FnOnce(&[u8]) -> bool,
) -> Result<Option<&'static [u8]>> {
    let file = File::options()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(path)?;
    let len = usize::try_from(file.metadata()?.len()).map_err(Error::other)?;
    if len == 0 {
        // Windows refuses to map an empty file.
        return Ok(accept(&[]).then_some(&[][..]));
    }
    // SAFETY: the file handle is valid during the call, and the view keeps the mapping alive
    // after its handle is closed.
    let view = unsafe {
        let mapping = CreateFileMappingW(
            HANDLE(file.as_raw_handle()),
            None,
            PAGE_READONLY,
            0,
            0,
            PCWSTR::null(),
        )?;
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        let error = Error::last_os_error();
        let _ = CloseHandle(mapping);
        if view.Value.is_null() {
            return Err(error);
        }
        view
    };
    // SAFETY: the view covers the whole file, which cannot change while `file` is open
    // without `FILE_SHARE_WRITE`.
    let accepted = accept(unsafe { std::slice::from_raw_parts(view.Value.cast::<u8>(), len) });
    if !accepted {
        // SAFETY: `view` was returned by `MapViewOfFile` above and no references to it survive.
        unsafe {
            let _ = UnmapViewOfFile(view);
        }
        drop(file);
        return Ok(None);
    }
    // From here on nobody gets write access to the file.
    std::mem::forget(file);
    // SAFETY: the view covers the whole file, which cannot change while it is open like
    // this, and nothing ever unmaps the view.
    Ok(Some(unsafe {
        std::slice::from_raw_parts(view.Value.cast::<u8>(), len)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mapped_file_reads_like_the_file() {
        let path = std::env::temp_dir().join(format!("tm-mapped-{}", std::process::id()));
        let contents: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &contents).unwrap();
        assert_eq!(map_for_process_lifetime(&path).unwrap(), contents);
        // Nobody can write to it, which is what makes the `'static` slice sound.
        assert!(File::options().write(true).open(&path).is_err());
        let _ = std::fs::remove_file(&path);

        let empty = path.with_extension("empty");
        std::fs::write(&empty, []).unwrap();
        assert!(map_for_process_lifetime(&empty).unwrap().is_empty());
        let _ = std::fs::remove_file(&empty);
        assert!(map_for_process_lifetime(&empty).is_err());
    }

    #[test]
    fn a_rejected_mapping_is_unmapped_and_releases_the_file() {
        let path = std::env::temp_dir().join(format!("tm-mapped-reject-{}", std::process::id()));
        std::fs::write(&path, b"not a valid font").unwrap();
        assert_eq!(map_for_process_lifetime_if(&path, |_| false).unwrap(), None);
        // Rejecting the file must close the handle so it is not locked or leaked.
        assert!(File::options().write(true).open(&path).is_ok());
        let _ = std::fs::remove_file(&path);
    }
}
