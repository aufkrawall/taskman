//! File operations the standard library has no equivalent for.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, FILE_DISPOSITION_INFO, FILE_RENAME_INFO, FileDispositionInfo, FileRenameInfo,
    GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW, GetLongPathNameW, MOVE_FILE_FLAGS,
    MoveFileExW, QueryDosDeviceW, SetFileInformationByHandle,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
use windows::core::{GUID, PCWSTR, Result};

use super::buffer::AlignedBuf;
use super::security::SecurityDescriptor;

/// `MoveFileExW`. `to` is absent only for a deletion at the next start.
pub fn move_file(from: &Path, to: Option<&Path>, flags: MOVE_FILE_FLAGS) -> Result<()> {
    let from = super::wide(from);
    let to = to.map(super::wide);
    let target = to.as_ref().map_or(PCWSTR::null(), |to| PCWSTR(to.as_ptr()));
    // SAFETY: both paths are NUL-terminated and outlive the call.
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), target, flags) }
}

/// The path behind an open file, written into `scratch`. `None` on failure and
/// when the path does not fit.
pub fn final_path(
    file: HANDLE,
    flags: GETFINALPATHNAMEBYHANDLE_FLAGS,
    scratch: &mut [u16],
) -> Option<String> {
    final_path_units(file, flags, scratch).map(String::from_utf16_lossy)
}

/// [`final_path`] as Windows spells it, for exact comparisons.
pub fn final_path_units(
    file: HANDLE,
    flags: GETFINALPATHNAMEBYHANDLE_FLAGS,
    scratch: &mut [u16],
) -> Option<&[u16]> {
    // SAFETY: the slice carries its own length, and the kernel checks the
    // handle.
    let length = unsafe { GetFinalPathNameByHandleW(file, scratch, flags) } as usize;
    // A result as long as the buffer is the size it would need.
    scratch
        .get(..length)
        .filter(|_| (1..scratch.len()).contains(&length))
}

/// Rename an open file. An existing file at `to` is never replaced.
pub fn rename_open_file(file: HANDLE, to: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    // The structure already holds one UTF-16 unit, which stays zero as the
    // terminator.
    let mut buffer =
        AlignedBuf::zeroed(size_of::<FILE_RENAME_INFO>() + size_of_val(name.as_slice()));
    let size = buffer.len() as u32;
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the buffer is aligned, holds the header, `name` and a terminator,
    // and is zeroed: nothing is replaced, and there is no root directory.
    unsafe {
        (*info).FileNameLength = size_of_val(name.as_slice()) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast::<u16>(),
            name.len(),
        );
        SetFileInformationByHandle(file, FileRenameInfo, info.cast_const().cast(), size)
    }
}

/// Mark an open file for deletion. It goes when its last handle closes.
pub fn delete_open_file(file: HANDLE) -> Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the pointer and the size describe `info`, which is only read.
    unsafe {
        SetFileInformationByHandle(
            file,
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
}

/// Create a directory that has `security` from the start.
pub fn create_directory(path: &Path, security: &SecurityDescriptor) -> Result<()> {
    let path = super::wide(path);
    // SAFETY: `path` is NUL-terminated, and the attributes point to `security`,
    // which outlives the call.
    unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&security.attributes())) }
}

/// The long (non-8.3) form of `path`, for comparing paths that may have been
/// stored as short names. Returns `path` unchanged when it is already long or
/// the conversion fails (the file does not exist, for instance).
pub fn long_path(path: &Path) -> PathBuf {
    let wide_path = super::wide(path);
    // First call: query the required buffer size.
    // SAFETY: `wide_path` is NUL-terminated; a null buffer with size 0 is the
    // documented way to query the required length.
    let needed = unsafe { GetLongPathNameW(PCWSTR(wide_path.as_ptr()), None) } as usize;
    if needed == 0 {
        return path.to_path_buf();
    }
    let mut buffer = vec![0u16; needed + 1];
    // SAFETY: the slice carries its own length and is writable.
    let length =
        unsafe { GetLongPathNameW(PCWSTR(wide_path.as_ptr()), Some(&mut buffer)) } as usize;
    if length == 0 || length >= buffer.len() {
        return path.to_path_buf();
    }
    buffer.truncate(length);
    PathBuf::from(super::from_wide(&buffer))
}

/// The NT name (`\Device\HarddiskVolumeN\...`) of the file that is mapped at
/// `address` in this process. It follows renames.
pub fn mapped_file_name(address: usize) -> Result<Vec<u16>> {
    let mut name = vec![0u16; 32_768];
    // SAFETY: the slice carries its own length. The kernel looks the address
    // up; it is not read.
    let length = unsafe {
        K32GetMappedFileNameW(
            super::api::GetCurrentProcess(),
            address as *const _,
            &mut name,
        )
    };
    if length == 0 || length as usize >= name.len() {
        return Err(windows::core::Error::from_thread());
    }
    name.truncate(length as usize);
    Ok(name)
}

/// One of the `FOLDERID_*` folders of the current user.
pub fn known_folder(id: &GUID) -> Result<PathBuf> {
    known_folder_of(id, None)
}

/// [`known_folder`] for the user of `token`.
pub fn known_folder_of(id: &GUID, token: Option<HANDLE>) -> Result<PathBuf> {
    // SAFETY: on success the call returns a NUL-terminated string from the COM
    // allocator, which is copied and then freed exactly once.
    let path = unsafe {
        let path = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), token)?;
        let copy = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        copy
    };
    Ok(PathBuf::from(path?))
}

/// Every drive letter and the NT device it stands for, such as
/// `(\Device\HarddiskVolume3, C:)`. The longest device name comes first, so
/// that `HarddiskVolume1` cannot shadow `HarddiskVolume10` in a prefix search.
pub fn dos_devices() -> Vec<(String, String)> {
    let mut devices: Vec<(String, String)> = (b'A'..=b'Z')
        .map(|letter| format!("{}:", char::from(letter)))
        .filter_map(|dos| Some((dos_device(&dos)?, dos)))
        .filter(|(device, _)| !device.is_empty())
        .collect();
    devices.sort_by_key(|(device, _)| std::cmp::Reverse(device.len()));
    devices
}

/// The NT device behind a DOS name such as `C:`.
pub fn dos_device(name: &str) -> Option<String> {
    let name = super::wide(name);
    let mut target = [0u16; 512];
    // SAFETY: `name` is NUL-terminated and the slice carries its own length.
    let length = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut target)) };
    (length != 0).then(|| super::from_wide(&target))
}
