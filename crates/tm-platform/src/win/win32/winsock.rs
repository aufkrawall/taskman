//! The Winsock namespace catalog.

use windows::Win32::Networking::WinSock::{
    WSADATA, WSAStartup, WSCEnableNSProvider, WSCEnableNSProvider32,
};
use windows::core::{Error, GUID, Result};

/// Switch a namespace provider in the catalog of 64-bit or of 32-bit programs.
/// `provider` is the id as the registry stores it.
pub fn enable_namespace_provider(
    provider: [u8; 16],
    catalog_64: bool,
    enabled: bool,
) -> Result<()> {
    let [a0, a1, a2, a3, b0, b1, c0, c1, rest @ ..] = provider;
    let provider = GUID {
        data1: u32::from_le_bytes([a0, a1, a2, a3]),
        data2: u16::from_le_bytes([b0, b1]),
        data3: u16::from_le_bytes([c0, c1]),
        data4: rest,
    };
    // Kept for the life of the process, like the sockets of the standard
    // library do.
    static STARTED: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    let started = *STARTED.get_or_init(|| {
        let mut data = WSADATA::default();
        // SAFETY: `data` is a live output of the expected type.
        unsafe { WSAStartup(0x0202, &mut data) }
    });
    if started != 0 {
        let code = windows::Win32::Foundation::WIN32_ERROR(started as u32);
        return Err(code.to_hresult().into());
    }
    // SAFETY: `provider` is a live input.
    let result = unsafe {
        if catalog_64 {
            WSCEnableNSProvider(&provider, enabled)
        } else {
            WSCEnableNSProvider32(&provider, enabled)
        }
    };
    // Winsock keeps its error where `GetLastError` finds it.
    if result == 0 {
        Ok(())
    } else {
        Err(Error::from_thread())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An id that no catalog has changes nothing and is reported.
    #[test]
    fn an_unknown_provider_is_an_error() {
        for catalog_64 in [true, false] {
            let error = enable_namespace_provider([0x5a; 16], catalog_64, true)
                .expect_err("no such provider");
            // WSANOTINITIALISED would mean the call never looked.
            assert_ne!(error.code().0 & 0xffff, 10093, "{error}");
        }
    }
}
