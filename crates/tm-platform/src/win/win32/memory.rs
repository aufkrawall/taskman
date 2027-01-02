//! The address space of another process: regions, reads, and image views to
//! compare them with.

use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::Win32::Foundation::{GENERIC_EXECUTE, GENERIC_READ, HANDLE};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
    MapViewOfFile, PAGE_READONLY, SEC_IMAGE, UnmapViewOfFile, VirtualQueryEx,
};
use windows::Win32::System::ProcessStatus::{
    K32GetMappedFileNameW, K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows::core::{Error, PCWSTR, Result};

use super::buffer::{Pod, zeroed};
use super::handle;

pub const PAGE_SIZE: usize = 0x1000;

/// Read up to `buffer.len()` bytes at `address` of `process`; the number that
/// was read, zero when the address is not readable.
pub fn read_process(process: HANDLE, address: u64, buffer: &mut [u8]) -> usize {
    let mut read = 0usize;
    // SAFETY: `buffer` is writable for its length. The kernel validates the
    // handle and the remote address, which is never followed here.
    let result = unsafe {
        ReadProcessMemory(
            process,
            address as usize as *const _,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            Some(&mut read),
        )
    };
    // A read that ends at an unreadable page fails and copies nothing useful.
    if result.is_ok() {
        read.min(buffer.len())
    } else {
        0
    }
}

/// One whole structure at `address` of `process`.
pub fn read_process_value<T: Pod>(process: HANDLE, address: u64) -> Option<T> {
    let mut value: T = zeroed();
    // SAFETY: a `Pod` value is plain bytes, and any bytes are a valid value.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut((&raw mut value).cast::<u8>(), size_of::<T>()) };
    (read_process(process, address, bytes) == size_of::<T>()).then_some(value)
}

/// The region of `process` that contains `address`. Fails above the last one.
pub fn region(process: HANDLE, address: usize) -> Result<MEMORY_BASIC_INFORMATION> {
    let mut region = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `region` is a live output of the size passed with it.
    let written = unsafe {
        VirtualQueryEx(
            process,
            Some(address as *const _),
            &mut region,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if written == 0 {
        return Err(Error::from_thread());
    }
    Ok(region)
}

/// The NT path of the file mapped at `address` of `process`.
pub fn mapped_file_of(process: HANDLE, address: usize) -> Option<String> {
    let mut name = vec![0u16; 32_768];
    // SAFETY: the slice carries its own length; the address is only looked up.
    let length = unsafe { K32GetMappedFileNameW(process, address as *const _, &mut name) };
    (length != 0 && (length as usize) < name.len())
        .then(|| String::from_utf16_lossy(&name[..length as usize]))
}

/// For each of `pages` pages from `base`: whether the page is this process's
/// own copy and not the one it shares with every other user of the image.
/// Windows copies an image page the first time somebody writes to it.
pub fn private_pages(process: HANDLE, base: u64, pages: usize) -> Result<Vec<bool>> {
    /// `PSAPI_WORKING_SET_EX_BLOCK.Shared`, at the same place for pages that
    /// are resident and for pages that are not.
    const SHARED: usize = 1 << 15;
    let mut query: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = (0..pages)
        .map(|page| PSAPI_WORKING_SET_EX_INFORMATION {
            VirtualAddress: (base as usize + page * PAGE_SIZE) as *mut _,
            ..Default::default()
        })
        .collect();
    // SAFETY: the pointer and the size describe `query`.
    unsafe {
        K32QueryWorkingSetEx(
            process,
            query.as_mut_ptr().cast(),
            size_of_val(query.as_slice()) as u32,
        )
    }
    .ok()?;
    Ok(query
        .iter()
        // SAFETY: every bit pattern is a valid `usize`.
        .map(|page| unsafe { page.VirtualAttributes.Flags } & SHARED == 0)
        .collect())
}

/// A PE file mapped the way the loader maps it, without loading it: no code
/// runs and no import is resolved. Windows relocates an image once per boot and
/// shares those pages, so the view holds the bytes every process starts with.
pub struct ImageView(MEMORY_MAPPED_VIEW_ADDRESS);

impl ImageView {
    pub fn map(path: &Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .access_mode(GENERIC_READ.0 | GENERIC_EXECUTE.0)
            .open(path)?;
        // SAFETY: the file handle is open, and success returns a new handle.
        let section = unsafe {
            CreateFileMappingW(
                HANDLE(file.as_raw_handle()),
                None,
                PAGE_READONLY | SEC_IMAGE,
                0,
                0,
                PCWSTR::null(),
            )
            .map(|section| handle::own(section))?
        };
        use super::RawWin32;
        // SAFETY: the section is open; the view outlives its handle.
        let view = unsafe { MapViewOfFile(section.raw(), FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            return Err(Error::from_thread());
        }
        Ok(Self(view))
    }

    /// Copy bytes at `rva`; the number copied, zero when they are not there.
    /// Goes through the kernel so that a file that became unreadable is an
    /// answer and not a fault.
    pub fn read(&self, rva: u32, buffer: &mut [u8]) -> usize {
        let address = self.0.Value as usize as u64 + u64::from(rva);
        read_process(super::api::GetCurrentProcess(), address, buffer)
    }
}

impl Drop for ImageView {
    fn drop(&mut self) {
        // SAFETY: the view was mapped by `map` and is unmapped exactly once.
        let _ = unsafe { UnmapViewOfFile(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::win32::api::GetCurrentProcess;

    #[test]
    fn an_image_view_holds_what_the_loader_mapped() {
        let root = std::env::var("SystemRoot").expect("SystemRoot");
        let view =
            ImageView::map(&Path::new(&root).join(r"System32\version.dll")).expect("map image");
        let mut head = [0u8; 2];
        assert_eq!(view.read(0, &mut head), 2);
        assert_eq!(&head, b"MZ");
        assert_eq!(view.read(u32::MAX - PAGE_SIZE as u32, &mut head), 0);
    }

    #[test]
    fn unreadable_addresses_read_nothing() {
        let value = 0x1122_3344u32;
        let here = GetCurrentProcess();
        assert_eq!(
            read_process_value::<u32>(here, (&raw const value) as usize as u64),
            Some(value)
        );
        assert_eq!(read_process_value::<u32>(here, 0x10), None);
    }
}
