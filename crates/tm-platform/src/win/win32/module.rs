//! System DLLs and their exports.

use std::ffi::CStr;

use windows::Win32::Foundation::{HINSTANCE, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    SetDefaultDllDirectories,
};
use windows::core::{PCSTR, PCWSTR, Result};

/// A system DLL that stays loaded for the life of the process.
#[derive(Debug, Clone, Copy)]
pub struct Library(HMODULE);

impl Library {
    /// Load a DLL that belongs to Windows, from System32 and nowhere else.
    ///
    /// A bare `LoadLibraryW` searches the program's own folder first, so a file
    /// planted next to a portable copy would run inside TaskMan. The library
    /// is never unloaded: callers keep its exports in statics.
    pub fn load_system(name: &str) -> Result<Self> {
        let name = super::wide(name);
        // SAFETY: `name` is NUL-terminated and outlives the call. Loading a DLL
        // runs its initialization; this one comes from the protected system
        // directory.
        unsafe { LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .map(Self)
    }

    /// A DLL every process has loaded and never unloads (`ntdll.dll`,
    /// `kernel32.dll`), or one this process links against (`user32.dll`).
    pub fn loaded(name: &str) -> Result<Self> {
        let name = super::wide(name);
        // SAFETY: `name` is NUL-terminated and outlives the call.
        unsafe { GetModuleHandleW(PCWSTR(name.as_ptr())) }.map(Self)
    }

    /// The export `name` as a function pointer of type `F`.
    ///
    /// # Safety
    /// `F` must be an `unsafe extern "system"` function pointer type with the
    /// signature the DLL documents for `name`.
    pub unsafe fn export<F: Copy>(self, name: &CStr) -> Option<F> {
        // SAFETY: passed on to the caller.
        unsafe { self.export_named(PCSTR(name.as_ptr().cast())) }
    }

    /// The export with the number `ordinal`, for functions without a name.
    ///
    /// # Safety
    /// As for [`Self::export`].
    pub unsafe fn export_ordinal<F: Copy>(self, ordinal: u16) -> Option<F> {
        // SAFETY: passed on to the caller.
        unsafe { self.export_named(PCSTR(usize::from(ordinal) as *const u8)) }
    }

    /// # Safety
    /// As for [`Self::export`]; `name` is a NUL-terminated string or an ordinal.
    unsafe fn export_named<F: Copy>(self, name: PCSTR) -> Option<F> {
        const { assert!(size_of::<F>() == size_of::<unsafe extern "system" fn() -> isize>()) };
        // SAFETY: the module stays loaded, and `name` is a NUL-terminated
        // string or an ordinal.
        let address = unsafe { GetProcAddress(self.0, name) }?;
        // SAFETY: the sizes match, and the caller vouches for the signature.
        Some(unsafe { std::mem::transmute_copy(&address) })
    }

    /// Address of an export, for code that never calls it in this process.
    pub fn address_of(self, name: &CStr) -> Option<usize> {
        // SAFETY: as in `export_named`. A bare address is not callable.
        unsafe { GetProcAddress(self.0, PCSTR(name.as_ptr().cast())) }.map(|f| f as usize)
    }
}

/// Look for every DLL this process loads from now on in System32 only, whoever
/// asks for it.
///
/// For setup alone, which starts elevated from a folder its user can write to.
/// TaskMan itself loads graphics drivers, whose DLLs live elsewhere.
pub fn restrict_search_to_system32() -> Result<()> {
    // SAFETY: takes a flag.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

/// The instance handle of this program's own executable.
pub fn own_instance() -> HINSTANCE {
    // SAFETY: a null name asks for the executable, which is always loaded.
    unsafe { GetModuleHandleW(None) }.unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_libraries_load_and_resolve_exports() {
        let library = Library::load_system("version.dll").expect("a DLL Windows ships");
        assert!(library.address_of(c"VerQueryValueW").is_some());
        assert!(library.address_of(c"NoSuchExport").is_none());
        assert!(Library::loaded("ntdll.dll").is_ok());
    }

    /// The folder of the executable must not take part in the search: that is
    /// where a planted DLL would be.
    #[test]
    fn a_dll_beside_the_executable_is_not_found() {
        let exe = std::env::current_exe().expect("own path");
        let name = format!("tm-planted-{}.dll", std::process::id());
        let planted = exe.with_file_name(&name);
        std::fs::copy(
            std::path::Path::new(&std::env::var_os("SystemRoot").expect("SystemRoot"))
                .join("System32\\version.dll"),
            &planted,
        )
        .expect("place a DLL beside the test binary");
        let found = Library::load_system(&name);
        let _ = std::fs::remove_file(&planted);
        assert!(found.is_err(), "loaded a DLL from the program folder");
    }
}
