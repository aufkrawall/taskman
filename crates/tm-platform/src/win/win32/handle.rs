//! Kernel handles that close themselves.

use std::os::windows::io::{AsRawHandle, FromRawHandle};

use windows::Win32::Foundation::{
    DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, ERROR_ALREADY_EXISTS, ERROR_NO_MORE_FILES, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::{SECURITY_ATTRIBUTES, TOKEN_ACCESS_MASK};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CREATE_TOOLHELP_SNAPSHOT_FLAGS, CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW,
    Module32NextW, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
    Thread32Next,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP, OpenFileMappingW, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenMutexW, OpenProcess, OpenProcessToken, OpenThread,
    PROCESS_ACCESS_RIGHTS, PROCESS_NAME_FORMAT, QueryFullProcessImageNameW,
    SYNCHRONIZATION_ACCESS_RIGHTS, THREAD_ACCESS_RIGHTS,
};
use windows::core::{PCWSTR, PWSTR, Result};

use super::api::GetLastError;
use super::security::SecurityDescriptor;

pub use std::os::windows::io::OwnedHandle;

/// The `windows` crate's view of a handle that something else owns.
pub trait RawWin32 {
    fn raw(&self) -> HANDLE;
}

impl<T: AsRawHandle> RawWin32 for T {
    fn raw(&self) -> HANDLE {
        HANDLE(self.as_raw_handle())
    }
}

/// Take ownership of a handle a Win32 call just returned.
///
/// # Safety
/// `handle` must be open, closable with `CloseHandle`, and owned by nobody
/// else.
pub unsafe fn own(handle: HANDLE) -> OwnedHandle {
    // SAFETY: passed on to the caller.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

pub fn open_process(access: PROCESS_ACCESS_RIGHTS, pid: u32) -> Result<OwnedHandle> {
    // SAFETY: no pointers; a successful call returns a new handle.
    unsafe { OpenProcess(access, false, pid).map(|handle| own(handle)) }
}

pub fn open_thread(access: THREAD_ACCESS_RIGHTS, tid: u32) -> Result<OwnedHandle> {
    // SAFETY: no pointers; a successful call returns a new handle.
    unsafe { OpenThread(access, false, tid).map(|handle| own(handle)) }
}

pub fn open_process_token(process: HANDLE, access: TOKEN_ACCESS_MASK) -> Result<OwnedHandle> {
    let mut token = HANDLE::default();
    // SAFETY: `token` is a live output; success stores a new handle in it.
    unsafe { OpenProcessToken(process, access, &mut token).map(|()| own(token)) }
}

/// An unnamed event with default security.
pub fn create_event(manual_reset: bool, signaled: bool) -> Result<OwnedHandle> {
    // SAFETY: the optional pointers are absent; success returns a new handle.
    unsafe { CreateEventW(None, manual_reset, signaled, None).map(|handle| own(handle)) }
}

/// The arguments every call that creates a named object shares: the
/// NUL-terminated name, and the security attributes with the descriptor they
/// point to.
fn named<T>(
    name: &str,
    security: Option<&SecurityDescriptor>,
    create: impl FnOnce(PCWSTR, Option<*const SECURITY_ATTRIBUTES>) -> T,
) -> T {
    let name = super::wide(name);
    let attributes = security.map(SecurityDescriptor::attributes);
    let attributes = attributes.as_ref().map(std::ptr::from_ref);
    create(PCWSTR(name.as_ptr()), attributes)
}

/// Create the named auto-reset event, or open the existing one.
pub fn named_event(name: &str, security: Option<&SecurityDescriptor>) -> Result<OwnedHandle> {
    named(name, security, |name, attributes| {
        // SAFETY: `named` keeps the name, the attributes and the descriptor
        // alive during the call. Success returns a new handle.
        unsafe { CreateEventW(attributes, false, false, name).map(|handle| own(handle)) }
    })
}

/// Create the named mutex, or open the existing one. The second value tells
/// whether it existed; if it did not, the calling thread owns it now.
pub fn named_mutex(
    name: &str,
    security: Option<&SecurityDescriptor>,
) -> Result<(OwnedHandle, bool)> {
    named(name, security, |name, attributes| {
        // SAFETY: as in `named_event`.
        let mutex = unsafe { CreateMutexW(attributes, true, name).map(|handle| own(handle))? };
        Ok((mutex, GetLastError() == ERROR_ALREADY_EXISTS))
    })
}

/// Open an existing mutex.
pub fn open_mutex(access: SYNCHRONIZATION_ACCESS_RIGHTS, name: &str) -> Result<OwnedHandle> {
    named(name, None, |name, _| {
        // SAFETY: as in `named_event`.
        unsafe { OpenMutexW(access, false, name).map(|handle| own(handle)) }
    })
}

/// Create the named section of `size` bytes backed by the paging file, or open
/// the existing one.
pub fn named_section(
    name: &str,
    security: Option<&SecurityDescriptor>,
    size: u32,
) -> Result<OwnedHandle> {
    named(name, security, |name, attributes| {
        // SAFETY: as in `named_event`. `INVALID_HANDLE_VALUE` is the documented
        // way to ask for the paging file.
        unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                attributes,
                PAGE_READWRITE,
                0,
                size,
                name,
            )
            .map(|handle| own(handle))
        }
    })
}

/// Open an existing section.
pub fn open_section(access: FILE_MAP, name: &str) -> Result<OwnedHandle> {
    named(name, None, |name, _| {
        // SAFETY: as in `named_event`.
        unsafe { OpenFileMappingW(access.0, false, name).map(|handle| own(handle)) }
    })
}

/// Duplicate `source` of the process `from` into this process.
pub fn duplicate_here(
    from: HANDLE,
    source: HANDLE,
    access: u32,
    options: DUPLICATE_HANDLE_OPTIONS,
) -> Result<OwnedHandle> {
    let mut copy = HANDLE::default();
    let here = super::api::GetCurrentProcess();
    // SAFETY: `copy` is a live output; success stores a new handle in it.
    unsafe {
        DuplicateHandle(from, source, here, &mut copy, access, false, options).map(|()| own(copy))
    }
}

/// Path of the image a process runs, in the Win32 or the native NT form.
pub fn process_image_path(process: HANDLE, format: PROCESS_NAME_FORMAT) -> Result<String> {
    // The longest path Windows supports, so there is no retry on truncation.
    let mut path = vec![0u16; 32_768];
    let mut length = path.len() as u32;
    // SAFETY: `length` holds the capacity of `path` in units, and Windows
    // replaces it with the number of units it wrote.
    unsafe {
        QueryFullProcessImageNameW(process, format, PWSTR(path.as_mut_ptr()), &mut length)?;
    }
    Ok(String::from_utf16_lossy(
        path.get(..length as usize).unwrap_or_default(),
    ))
}

fn snapshot(flags: CREATE_TOOLHELP_SNAPSHOT_FLAGS, pid: u32) -> Result<OwnedHandle> {
    // SAFETY: no pointers; a successful call returns a new handle.
    unsafe { CreateToolhelp32Snapshot(flags, pid).map(|handle| own(handle)) }
}

/// Collect a Tool Help list. `first` and `next` fill an entry whose `dwSize`
/// this module has set, which is what makes the calls sound.
fn walk<T: Copy>(
    mut entry: T,
    first: impl FnOnce(&mut T) -> Result<()>,
    mut next: impl FnMut(&mut T) -> Result<()>,
) -> Result<Vec<T>> {
    let mut entries = Vec::new();
    let mut step = first(&mut entry);
    loop {
        match step {
            Ok(()) => entries.push(entry),
            Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(entries),
            Err(error) => return Err(error),
        }
        step = next(&mut entry);
    }
}

/// Every process, from one Tool Help snapshot.
pub fn processes() -> Result<Vec<PROCESSENTRY32W>> {
    let list = snapshot(TH32CS_SNAPPROCESS, 0)?;
    let entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwSize` matches the entry that is written.
    walk(
        entry,
        |entry| unsafe { Process32FirstW(list.raw(), entry) },
        |entry| unsafe { Process32NextW(list.raw(), entry) },
    )
}

/// Every thread on the machine, from one Tool Help snapshot.
pub fn threads() -> Result<Vec<THREADENTRY32>> {
    let list = snapshot(TH32CS_SNAPTHREAD, 0)?;
    let entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwSize` matches the entry that is written.
    walk(
        entry,
        |entry| unsafe { Thread32First(list.raw(), entry) },
        |entry| unsafe { Thread32Next(list.raw(), entry) },
    )
}

/// A snapshot of the modules one process has loaded. Taking it and reading it
/// are separate steps because only the first one is worth retrying.
pub struct ModuleSnapshot(OwnedHandle);

impl ModuleSnapshot {
    pub fn of(pid: u32) -> Result<Self> {
        snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid).map(Self)
    }

    pub fn modules(&self) -> Result<Vec<MODULEENTRY32W>> {
        let entry = MODULEENTRY32W {
            dwSize: size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: `dwSize` matches the entry that is written.
        walk(
            entry,
            |entry| unsafe { Module32FirstW(self.0.raw(), entry) },
            |entry| unsafe { Module32NextW(self.0.raw(), entry) },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::ERROR_BAD_LENGTH;
    use windows::Win32::System::Threading::{
        PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    #[test]
    fn tool_help_lists_contain_this_process() {
        let pid = std::process::id();
        let processes = processes().expect("process list");
        assert!(processes.iter().any(|entry| entry.th32ProcessID == pid));
        let threads = threads().expect("thread list");
        assert!(threads.iter().any(|entry| entry.th32OwnerProcessID == pid));
        // Tests load DLLs on other threads meanwhile. Windows then answers
        // ERROR_BAD_LENGTH and documents to ask again.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let modules = loop {
            match ModuleSnapshot::of(pid).and_then(|list| list.modules()) {
                Err(error)
                    if error.code() == ERROR_BAD_LENGTH.to_hresult()
                        && std::time::Instant::now() < deadline => {}
                answer => break answer.expect("module list"),
            }
        };
        assert!(modules.len() > 1);
    }

    #[test]
    fn the_image_path_is_the_running_executable() {
        let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, std::process::id())
            .expect("open own process");
        let path = process_image_path(process.raw(), PROCESS_NAME_WIN32).expect("own path");
        let exe = std::env::current_exe().expect("own path");
        assert_eq!(path.to_lowercase(), exe.to_string_lossy().to_lowercase());
    }
}
