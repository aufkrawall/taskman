//! Windows must be able to read the name and version of `taskman-setup.exe`.
//! The other binaries use the same `build_support/version_resource.rs`.
#![cfg(windows)]

use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::core::{PCWSTR, w};

#[test]
fn setup_carries_its_name_and_version() {
    let path: Vec<u16> = env!("CARGO_BIN_EXE_taskman-setup")
        .encode_utf16()
        .chain([0])
        .collect();
    let path = PCWSTR(path.as_ptr());
    let query = |data: &[u8], key: PCWSTR| {
        let (mut value, mut len) = (std::ptr::null_mut(), 0u32);
        // SAFETY: a whole version resource, as Windows returned it, and a
        // NUL-terminated key.
        let found = unsafe { VerQueryValueW(data.as_ptr().cast(), key, &mut value, &mut len) };
        assert!(found.as_bool());
        (value, len as usize)
    };
    // SAFETY: the path is NUL-terminated.
    let mut data = vec![0u8; unsafe { GetFileVersionInfoSizeW(path, None) } as usize];
    assert!(!data.is_empty(), "no version resource");
    // SAFETY: as above, and the length is that of `data`.
    unsafe { GetFileVersionInfoW(path, None, data.len() as u32, data.as_mut_ptr().cast()) }
        .expect("version info");

    let text = |key| {
        let (value, len) = query(&data, key);
        // SAFETY: for a string, the length is the number of UTF-16 units, and
        // they live in `data`.
        let units = unsafe { std::slice::from_raw_parts(value.cast::<u16>(), len) };
        String::from_utf16_lossy(units)
            .trim_end_matches('\0')
            .to_owned()
    };
    assert_eq!(
        text(w!(r"\StringFileInfo\040904B0\FileDescription")),
        "TRusty Task Man Setup"
    );
    assert_eq!(
        text(w!(r"\StringFileInfo\040904B0\ProductVersion")),
        env!("CARGO_PKG_VERSION")
    );
    let (fixed, _) = query(&data, w!(r"\"));
    // SAFETY: the root block of a version resource is this structure.
    let fixed = unsafe { *fixed.cast::<VS_FIXEDFILEINFO>() };
    let version = format!(
        "{}.{}.{}",
        fixed.dwFileVersionMS >> 16,
        fixed.dwFileVersionMS & 0xFFFF,
        fixed.dwFileVersionLS >> 16
    );
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
}
