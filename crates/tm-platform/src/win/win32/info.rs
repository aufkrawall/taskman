//! Win32 queries that fill, and settings that read, one fixed-size structure.
//!
//! Each call takes the structure's size from its type, so the size and the
//! memory behind the pointer cannot disagree. A type that does not belong to
//! the requested class has the wrong size for it and Windows refuses the call.

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
use windows::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, HANDLE, HWND, NTSTATUS, STATUS_INFO_LENGTH_MISMATCH,
};
use windows::Win32::Graphics::Dwm::{
    DWMWINDOWATTRIBUTE, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Storage::FileSystem::{
    FILE_INFO_BY_HANDLE_CLASS, GetFileInformationByHandleEx,
};
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::{FIRMWARE_TABLE_PROVIDER, GetSystemFirmwareTable};
use windows::Win32::System::Threading::{
    GetProcessDefaultCpuSets, GetProcessInformation, GetProcessMitigationPolicy,
    PROCESS_BASIC_INFORMATION, PROCESS_INFORMATION_CLASS, PROCESS_MITIGATION_POLICY,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_PROTECTION_LEVEL_INFORMATION, SetProcessDefaultCpuSets,
    SetProcessInformation, SetThreadInformation, THREAD_INFORMATION_CLASS,
    THREAD_POWER_THROTTLING_STATE,
};
use windows::core::Result;

use super::buffer::{AlignedBuf, Pod, pod, zeroed};

pod! {
    PERFORMANCE_INFORMATION,
    PROCESS_BASIC_INFORMATION,
    PROCESS_POWER_THROTTLING_STATE,
    PROCESS_PROTECTION_LEVEL_INFORMATION,
    THREAD_POWER_THROTTLING_STATE,
    windows::Win32::Storage::FileSystem::FILE_ID_INFO,
    windows::Win32::Storage::FileSystem::FILE_STANDARD_INFO,
}

/// `size_of` in the type Win32 wants it in.
const fn size<T>() -> u32 {
    size_of::<T>() as u32
}

/// `GetProcessInformation`. `value` goes in as well as out: some classes read
/// a version field from it.
pub fn process_information<T: Pod>(
    process: HANDLE,
    class: PROCESS_INFORMATION_CLASS,
    mut value: T,
) -> Result<T> {
    // SAFETY: the pointer and the size describe `value`, and `Pod` accepts
    // whatever Windows stores there.
    unsafe { GetProcessInformation(process, class, (&raw mut value).cast(), size::<T>()) }
        .map(|()| value)
}

/// `SetProcessInformation`.
pub fn set_process_information<T: Pod>(
    process: HANDLE,
    class: PROCESS_INFORMATION_CLASS,
    value: &T,
) -> Result<()> {
    // SAFETY: the pointer and the size describe `value`, which is only read.
    unsafe {
        SetProcessInformation(
            process,
            class,
            std::ptr::from_ref(value).cast(),
            size::<T>(),
        )
    }
}

/// `SetThreadInformation`.
pub fn set_thread_information<T: Pod>(
    thread: HANDLE,
    class: THREAD_INFORMATION_CLASS,
    value: &T,
) -> Result<()> {
    // SAFETY: the pointer and the size describe `value`, which is only read.
    unsafe { SetThreadInformation(thread, class, std::ptr::from_ref(value).cast(), size::<T>()) }
}

/// The flags of one mitigation policy.
pub fn mitigation_policy(process: HANDLE, policy: PROCESS_MITIGATION_POLICY) -> Result<u32> {
    let mut flags = 0u32;
    // SAFETY: the pointer and the size describe `flags`.
    unsafe {
        GetProcessMitigationPolicy(process, policy, (&raw mut flags).cast(), size_of::<u32>())
    }
    .map(|()| flags)
}

/// `NtQueryInformationProcess` for a fixed-size class.
pub fn nt_process<T: Pod>(process: HANDLE, class: PROCESSINFOCLASS) -> Option<T> {
    let mut value: T = zeroed();
    // SAFETY: the pointer and the size describe `value`. It goes in zeroed, so
    // a class that reads pointers from it finds null ones.
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            class,
            (&raw mut value).cast(),
            size::<T>(),
            std::ptr::null_mut(),
        )
    };
    (status.0 == 0).then_some(value)
}

/// `NtQueryInformationProcess` into `buf`: the status and the length Windows
/// reported, which is the size it needs when `buf` is too small.
pub fn nt_process_bytes(
    process: HANDLE,
    class: PROCESSINFOCLASS,
    buf: &mut AlignedBuf,
) -> (NTSTATUS, usize) {
    clear_input(buf.as_mut_slice());
    let mut length = 0u32;
    let capacity = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    // SAFETY: at most `capacity` bytes are written, and the buffer has them.
    // `clear_input` rules out writes through a pointer in the buffer.
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            class,
            buf.as_mut_ptr().cast(),
            capacity,
            &mut length,
        )
    };
    (status, length as usize)
}

/// `NtQuerySystemInformation` for a fixed-size class.
pub fn nt_system<T: Pod>(class: SYSTEM_INFORMATION_CLASS) -> Option<T> {
    let mut value: T = zeroed();
    // SAFETY: the pointer and the size describe `value`. It goes in zeroed, so
    // a class that reads pointers from it finds null ones.
    let status = unsafe {
        NtQuerySystemInformation(
            class,
            (&raw mut value).cast(),
            size::<T>(),
            std::ptr::null_mut(),
        )
    };
    (status.0 == 0).then_some(value)
}

/// `NtQuerySystemInformation` into `buf`, once: the status and the length
/// Windows reported.
pub fn nt_system_bytes(class: SYSTEM_INFORMATION_CLASS, buf: &mut [u8]) -> (NTSTATUS, usize) {
    clear_input(buf);
    let mut length = 0u32;
    let capacity = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    // SAFETY: at most `capacity` bytes are written, and the slice has them.
    // `clear_input` rules out writes through a pointer in the buffer.
    let status =
        unsafe { NtQuerySystemInformation(class, buf.as_mut_ptr().cast(), capacity, &mut length) };
    (status, length as usize)
}

/// Clear the part of a buffer in which an information class could look for
/// input. A few classes take a structure with a pointer and write through it;
/// with its bytes zeroed that pointer is null and the kernel refuses it.
fn clear_input(buf: &mut [u8]) {
    let input = buf.len().min(256);
    buf[..input].fill(0);
}

/// Repeat [`nt_system_bytes`] with a growing buffer until the answer fits.
/// `None` for any other failure, or for an answer larger than `limit` bytes.
pub fn nt_system_buffer(
    class: SYSTEM_INFORMATION_CLASS,
    initial: usize,
    limit: usize,
) -> Option<AlignedBuf> {
    nt_system_buffer_len(class, initial, limit).map(|(buf, _)| buf)
}

/// [`nt_system_buffer`] that also returns the length Windows actually wrote.
///
/// Some classes (notably `SystemPageFileInformation`) report SUCCESS with a
/// zero length when there is nothing to report; the buffer stays zeroed and
/// parsing it would yield phantom records. Callers walking variable-length
/// data must slice to the returned length, and treat `0` as "no entries".
pub fn nt_system_buffer_len(
    class: SYSTEM_INFORMATION_CLASS,
    initial: usize,
    limit: usize,
) -> Option<(AlignedBuf, usize)> {
    let mut buf = AlignedBuf::zeroed(initial);
    loop {
        let (status, needed) = nt_system_bytes(class, buf.as_mut_slice());
        if status.is_ok() {
            return Some((buf, needed));
        }
        if status != STATUS_INFO_LENGTH_MISMATCH || needed > limit {
            return None;
        }
        // Headroom, because the list can grow before the next call.
        buf.resize(needed.max(buf.len()) + 4096);
    }
}

/// `GetPerformanceInfo`.
pub fn performance_information() -> Option<PERFORMANCE_INFORMATION> {
    let mut info = PERFORMANCE_INFORMATION::default();
    // SAFETY: the pointer and the size describe `info`.
    unsafe { GetPerformanceInfo(&mut info, size::<PERFORMANCE_INFORMATION>()) }
        .ok()
        .map(|()| info)
}

/// `GetFileInformationByHandleEx` for a fixed-size class.
pub fn file_information<T: Pod>(file: HANDLE, class: FILE_INFO_BY_HANDLE_CLASS) -> Result<T> {
    let mut value: T = zeroed();
    // SAFETY: the pointer and the size describe `value`.
    unsafe { GetFileInformationByHandleEx(file, class, (&raw mut value).cast(), size::<T>()) }
        .map(|()| value)
}

/// `DwmGetWindowAttribute`.
pub fn window_attribute<T: Pod>(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE) -> Result<T> {
    let mut value: T = zeroed();
    // SAFETY: the pointer and the size describe `value`.
    unsafe { DwmGetWindowAttribute(hwnd, attribute, (&raw mut value).cast(), size::<T>()) }
        .map(|()| value)
}

/// `DwmSetWindowAttribute`.
pub fn set_window_attribute<T: Pod>(
    hwnd: HWND,
    attribute: DWMWINDOWATTRIBUTE,
    value: &T,
) -> Result<()> {
    // SAFETY: the pointer and the size describe `value`, which is only read.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attribute,
            std::ptr::from_ref(value).cast(),
            size::<T>(),
        )
    }
}

/// One firmware table, or `None` when the firmware has none.
pub fn firmware_table(provider: FIRMWARE_TABLE_PROVIDER, id: u32) -> Option<Vec<u8>> {
    // SAFETY: the function takes a slice or nothing.
    let size = unsafe { GetSystemFirmwareTable(provider, id, None) };
    if size == 0 {
        return None;
    }
    let mut table = vec![0u8; size as usize];
    // SAFETY: as above; the slice carries its own length.
    let written = unsafe { GetSystemFirmwareTable(provider, id, Some(&mut table)) } as usize;
    if written == 0 || written > table.len() {
        return None;
    }
    table.truncate(written);
    Some(table)
}

/// `SetProcessDefaultCpuSets`: the CPU sets that new threads of `process`
/// default to. An empty slice clears the defaults, restoring the scheduler's
/// free choice. These are soft hints that cooperate with Thread Director —
/// not a hard affinity — which is why they are preferred over
/// `SetProcessAffinityMask` for core-type restrictions.
pub fn set_process_default_cpu_sets(process: HANDLE, ids: &[u32]) -> Result<()> {
    // An empty slice has a dangling non-null pointer (0x4); Windows expects
    // NULL to clear the defaults, so map empty to None.
    let ids = (!ids.is_empty()).then_some(ids);
    // SAFETY: the slice carries its own pointer and length, and Windows only
    // reads it for the duration of the call.
    unsafe { SetProcessDefaultCpuSets(process, ids) }.ok()
}

/// `GetProcessDefaultCpuSets`: the default CPU set IDs of `process`. Empty
/// when the process has no defaults — the scheduler chooses freely.
pub fn process_default_cpu_sets(process: HANDLE) -> Result<Vec<u32>> {
    let mut required = 0u32;
    // SAFETY: no ID buffer is passed, and `required` is a valid out pointer.
    let first = unsafe { GetProcessDefaultCpuSets(process, None, &mut required) };
    if first.as_bool() {
        // A null buffer suffices only when there is nothing to write.
        return Ok(Vec::new());
    }
    // Read the error immediately: nothing may run Win32 in between.
    let error = windows::core::Error::from_thread();
    if error.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
        return Err(error);
    }
    let mut ids = vec![0u32; required as usize];
    // SAFETY: the slice has `required` elements for Windows to write, and
    // `required` is a valid out pointer.
    unsafe { GetProcessDefaultCpuSets(process, Some(ids.as_mut_slice()), &mut required) }.ok()?;
    ids.truncate(required as usize);
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::win32::api::GetCurrentProcess;
    use windows::Wdk::System::Threading::ProcessBasicInformation;

    #[test]
    fn a_type_of_the_wrong_size_is_refused() {
        let process = GetCurrentProcess();
        let basic: Option<PROCESS_BASIC_INFORMATION> = nt_process(process, ProcessBasicInformation);
        assert_eq!(
            basic.map(|basic| basic.UniqueProcessId as u32),
            Some(std::process::id())
        );
        assert_eq!(nt_process::<u32>(process, ProcessBasicInformation), None);
    }

    #[test]
    fn a_growing_buffer_receives_the_process_table() {
        use windows::Wdk::System::SystemInformation::SystemProcessInformation;
        let table = nt_system_buffer(SystemProcessInformation, 16, 64 << 20);
        assert!(table.is_some_and(|table| table.len() > 16));
        assert!(nt_system_buffer(SystemProcessInformation, 16, 32).is_none());
    }
}
