//! External influence detection: module provenance classification,
//! registry/OS hook enumeration, and anti-cheat detections (debugger,
//! overlay windows, thread start validation, unbacked memory) for Process
//! Properties.
//!
//! Classification is purely path- and signature-based; it never opens the
//! target process. Signature verification goes through
//! [`super::authenticode::verify_file_signature`], which caches per
//! path+mtime process-wide, so classifying a module list costs one cached
//! lookup per distinct module path.
//!
//! The anti-cheat detections (`detect_debugger`, `scan_unbacked_memory`)
//! open the target process with scoped `SeDebugPrivilege`; when access is
//! denied (protected/anti-cheat processes) they report an honest error
//! rather than a false "clean".

use std::path::{Path, PathBuf};

use tm_core::model::{
    AppCompatLayerInfo, DebuggerInfo, InfluenceReason, ModuleProvenance, OverlayWindowInfo,
    SilentProcessExitInfo, ThreadStartIssue, UnbackedRegionInfo,
};

use super::authenticode::SignatureStatus;
use super::process_ops::{acquire_debug_privilege, open_process_verified};
use super::win32::file::long_path;
use super::win32::registry::{self, CURRENT_USER, LOCAL_MACHINE};
use super::win32::{RawWin32, api, handle, info, window};
use crate::actions::{ProcessModule, ProcessThread};
use windows::Wdk::System::Threading::{
    ProcessBasicInformation, ProcessDebugFlags, ProcessDebugObjectHandle, ProcessDebugPort,
};
use windows::Win32::Foundation::{HANDLE, RECT};
use windows::Win32::System::Diagnostics::Debug::{
    CheckRemoteDebuggerPresent, ReadProcessMemory,
};
#[cfg(target_arch = "x86_64")]
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64, GetThreadContext,
};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_PROTECTION_FLAGS, VirtualQueryEx,
};
use windows::Win32::System::Threading as th;
use windows::Win32::System::Threading::PROCESS_BASIC_INFORMATION;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, WS_EX_LAYERED, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

/// The AppInit_DLLs registry key under Windows NT CurrentVersion, in both
/// the native and the 32-bit (WOW6432Node) view. DLLs listed here load into
/// every GUI process that does not opt out — but only while the
/// LoadAppInit_DLLs gate value is 1.
const APPINIT_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows";
const APPINIT_KEY_WOW64: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows NT\CurrentVersion\Windows";
const APPINIT_VALUE: &str = "AppInit_DLLs";
const APPINIT_GATE_VALUE: &str = "LoadAppInit_DLLs";

/// The Image File Execution Options root. Each subkey named after an
/// executable can carry a Debugger, VerifierDlls, GlobalFlag, or
/// MitigationOptions value.
const IFEO_ROOT: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";

/// Read the AppInit_DLLs list: the DLLs that load into every GUI process
/// that does not opt out. Returns an empty list when the mechanism is
/// disabled (LoadAppInit_DLLs is not 1), the value is absent, unreadable,
/// or empty — an absent or gated-off AppInit value means no DLL is injected
/// through it, which is the common case. Both registry views are read:
/// 32-bit processes load from the WOW6432Node key on 64-bit Windows.
///
/// The value is a single REG_SZ holding the DLL paths separated by commas
/// and/or whitespace, not a REG_MULTI_SZ.
pub fn read_appinit_dlls() -> Vec<String> {
    let mut dlls: Vec<String> = Vec::new();
    for key_path in [APPINIT_KEY, APPINIT_KEY_WOW64] {
        // The mechanism is inert unless its gate value is exactly 1.
        if registry::dword(LOCAL_MACHINE, key_path, APPINIT_GATE_VALUE) != Some(1) {
            continue;
        }
        let registry::Text::Text(value) = registry::text(LOCAL_MACHINE, key_path, APPINIT_VALUE)
        else {
            continue;
        };
        for dll in split_appinit_dlls(&value) {
            // The same DLL can be listed in both registry views.
            if !dlls.iter().any(|known| known.eq_ignore_ascii_case(&dll)) {
                dlls.push(dll);
            }
        }
    }
    dlls
}

/// Split an AppInit_DLLs REG_SZ value into its DLL paths: entries are
/// separated by commas and/or whitespace.
fn split_appinit_dlls(value: &str) -> Vec<String> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// Read the IFEO entry for one executable name (e.g. `"notepad.exe"`).
/// Returns `None` when the name is not a plain executable name, no IFEO
/// subkey exists for it, or the subkey carries none of the tracked values.
pub fn read_ifeo_entry(exe_name: &str) -> Option<tm_core::model::IfeoEntry> {
    // The name is interpolated into a registry path: a path separator
    // would escape the IFEO root and read a different key.
    if exe_name.is_empty() || exe_name.contains(['\\', '/']) {
        return None;
    }
    let path = format!("{IFEO_ROOT}\\{exe_name}");
    // Open once to test existence; the value reads below re-open by path.
    LOCAL_MACHINE.open(&path).ok()?;
    let read_text = |name: &str| match registry::text(LOCAL_MACHINE, &path, name) {
        registry::Text::Text(value) => Some(value),
        _ => None,
    };
    let entry = tm_core::model::IfeoEntry {
        exe_name: exe_name.to_string(),
        debugger: read_text("Debugger"),
        global_flag: registry::dword(LOCAL_MACHINE, &path, "GlobalFlag"),
        verifier_dlls: read_text("VerifierDlls"),
        // MitigationOptions is a REG_QWORD bitmask, not text; format it
        // the way the GlobalFlag display does.
        mitigation_options: registry::qword(LOCAL_MACHINE, &path, "MitigationOptions")
            .map(|bits| format!("{bits:#x}")),
    };
    // A subkey with none of the tracked values is not an influence.
    (entry.debugger.is_some()
        || entry.global_flag.is_some()
        || entry.verifier_dlls.is_some()
        || entry.mitigation_options.is_some())
    .then_some(entry)
}

/// Case-insensitive component-wise prefix check for Windows paths: `path`
/// sits under `root` when every component of `root` equals the
/// corresponding component of `path`, ignoring ASCII case.
/// `Path::starts_with` compares component bytes and is case-SENSITIVE —
/// with %SystemRoot% commonly `C:\WINDOWS` and module paths
/// `C:\Windows\System32\...`, every Microsoft DLL was falsely flagged.
fn path_starts_with_ignore_case(path: &Path, root: &Path) -> bool {
    let mut components = path.components();
    for root_component in root.components() {
        let Some(component) = components.next() else {
            return false;
        };
        if !component
            .as_os_str()
            .eq_ignore_ascii_case(root_component.as_os_str())
        {
            return false;
        }
    }
    true
}

/// Whether `path` sits under the Windows directory (%SystemRoot%).
fn is_under_system_root(path: &Path) -> bool {
    let Ok(root) = std::env::var("SystemRoot") else {
        return false;
    };
    path_starts_with_ignore_case(path, Path::new(&root))
}

/// Whether `path` sits under the directory containing `dir` (the target's
/// executable path), case-insensitive and component-wise.
fn is_under_directory(path: &Path, dir: &Path) -> bool {
    let Some(parent) = dir.parent() else {
        return false;
    };
    path_starts_with_ignore_case(path, parent)
}

/// Whether `path` is in a shared runtime location: Program Files\Common
/// Files, the driver store, or the .NET assembly folders.
fn is_shared_runtime_path(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    // Program Files\Common Files (both architectures).
    if lower.contains("\\program files\\common files\\")
        || lower.contains("\\program files (x86)\\common files\\")
    {
        return true;
    }
    // Driver store.
    if lower.contains("\\systemroot\\system32\\driverstore\\")
        || lower.contains("\\windows\\system32\\driverstore\\")
    {
        return true;
    }
    // .NET GAC and assembly folders.
    if lower.contains("\\microsoft.net\\assembly\\") || lower.contains("\\assembly\\gac_") {
        return true;
    }
    // WinSxS manifests and polymorphic binaries.
    if lower.contains("\\winsxs\\") {
        return true;
    }
    false
}

/// Whether `path` is in a location classic malware and injectors favour:
/// temp directories, AppData, Public, or the user profile root.
fn is_suspicious_path(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    lower.contains("\\temp\\")
        || lower.contains("\\tmp\\")
        || lower.contains("\\appdata\\")
        || lower.contains("\\public\\")
        || lower.contains("\\programdata\\")
        || lower.contains("\\users\\public\\")
}

/// Whether `path` is in a location expected for a process whose executable
/// lives at `proc_path`: the exe's own directory tree, the system root, or
/// a shared runtime location.
fn is_expected_location(path: &Path, proc_path: &Path) -> bool {
    is_under_directory(path, proc_path)
        || is_under_system_root(path)
        || is_shared_runtime_path(path)
}

/// Case-insensitive path equality for Windows paths.
fn paths_equivalent(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

/// File names of Windows system DLLs that proxy-DLL sideloading tools
/// (ReShade, Special K, ENB, classic game-directory cheats) shadow by
/// dropping a same-named DLL next to the target executable. The loader
/// resolves these names from the application directory before System32.
/// Matching is case-insensitive on the file name alone.
const KNOWN_SYSTEM_DLL_NAMES: &[&str] = &[
    "d3d8.dll",
    "d3d9.dll",
    "d3d10.dll",
    "d3d10_1.dll",
    "d3d11.dll",
    "d3d12.dll",
    "dxgi.dll",
    "dinput.dll",
    "dinput8.dll",
    "dsound.dll",
    "xinput1_1.dll",
    "xinput1_2.dll",
    "xinput1_3.dll",
    "xinput1_4.dll",
    "xinput9_1_0.dll",
    "version.dll",
    "winmm.dll",
    "opengl32.dll",
    "glu32.dll",
    "ws2_32.dll",
    "wsock32.dll",
    "dbghelp.dll",
    "msimg32.dll",
    "uxtheme.dll",
    "cryptbase.dll",
    "crypt32.dll",
    "winhttp.dll",
    "wininet.dll",
    "urlmon.dll",
    "nvd3d9wrap.dll",
    "nvapi.dll",
    "d3dcompiler_47.dll",
    "vulkan-1.dll",
    "openal32.dll",
    "bink2w64.dll",
    "steam_api.dll",
    "steam_api64.dll",
];

/// Whether `module_path`'s file name collides with a known system DLL name.
fn is_known_system_dll_name(module_path: &Path) -> bool {
    let Some(name) = module_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    KNOWN_SYSTEM_DLL_NAMES
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

/// The system's System32 directory (`%SystemRoot%\System32`).
fn system32_dir() -> Option<PathBuf> {
    std::env::var("SystemRoot")
        .ok()
        .map(|root| Path::new(&root).join("System32"))
}

/// Normalize a path for comparison: resolve 8.3 short names to their long
/// form via `GetLongPathNameW`. Paths that do not exist on disk (or already
/// long) are returned unchanged.
fn normalize_path(path: &Path) -> PathBuf {
    long_path(path)
}

/// Whether an AppInit_DLLs entry matches a loaded module path. AppInit
/// entries are frequently 8.3 short paths (`C:\PROGRA~1\...`) or bare DLL
/// names resolved against System32, while the module enumerator reports
/// canonical long paths. Both sides are normalized through
/// `GetLongPathNameW`; bare names are additionally resolved against
/// System32 before comparison.
fn appinit_entry_matches(entry: &str, module_path: &Path) -> bool {
    let entry_path = Path::new(entry);
    // A bare file name (no directory component) resolves against System32.
    let resolved: PathBuf = if entry_path.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        match system32_dir() {
            Some(dir) => dir.join(entry_path),
            None => entry_path.to_path_buf(),
        }
    } else {
        entry_path.to_path_buf()
    };
    let normalized_entry = normalize_path(&resolved);
    let normalized_module = normalize_path(module_path);
    paths_equivalent(&normalized_entry, &normalized_module)
}

/// Whether an IFEO VerifierDlls entry matches a loaded module path.
/// VerifierDlls is a whitespace-separated list of DLL paths (frequently bare
/// names resolved against System32); the same normalization as AppInit
/// applies.
fn ifeo_verifier_dll_matches(entry: &str, module_path: &Path) -> bool {
    appinit_entry_matches(entry, module_path)
}

/// Split an IFEO VerifierDlls REG_SZ value into its DLL paths: entries are
/// separated by whitespace.
pub fn split_verifier_dlls(value: &str) -> Vec<String> {
    value
        .split_whitespace()
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// Sentinel for `origin_thread_count` when thread evidence is unavailable:
/// the NoOriginThreads reason is skipped rather than falsely raised.
pub const ORIGIN_THREADS_UNKNOWN: usize = usize::MAX;

/// Classify one loaded module by provenance.
///
/// The classification order is deliberate — each step is strictly more
/// specific than the next:
/// 1. System: under %SystemRoot% AND Microsoft-signed. A Microsoft-signed
///    binary in System32 is the OS, full stop.
/// 2. AppOwned: in the target's executable directory or subtree — unless the
///    module shadows a known system DLL name without being Microsoft-signed
///    (proxy DLL sideloading: ReShade, Special K, ENB, cheat proxies).
/// 3. SharedRuntime: Program Files\\Common Files, driver store, .NET GAC,
///    WinSxS — but only when signed; an unsigned DLL in a shared location is
///    external, not shared.
/// 4. Everything else is InjectedOrExternal, with the reasons accumulated.
///
/// `origin_thread_count` is the number of threads whose start address lies
/// inside this module. Zero is a classic injected-hook signal: the DLL
/// executes on threads that were already running. [`ORIGIN_THREADS_UNKNOWN`]
/// skips the check entirely.
///
/// `ifeo_verifier_dlls` is the split contents of the target executable's IFEO
/// `VerifierDlls` value; matching modules are tagged with
/// [`InfluenceReason::IFEOVerifierDll`] even when they would otherwise
/// classify as AppOwned or System.
pub fn classify_module(
    proc_path: &Path,
    module_path: &Path,
    signature: SignatureStatus,
    origin_thread_count: usize,
    appinit_dlls: &[String],
    ifeo_verifier_dlls: &[String],
) -> ModuleProvenance {
    let under_system_root = is_under_system_root(module_path);
    let under_app_dir = is_under_directory(module_path, proc_path);
    let in_shared_runtime = is_shared_runtime_path(module_path);

    // IFEO VerifierDlls and AppInit_DLLs mark a module as externally
    // influenced regardless of where it resides — even in System32 or the
    // app directory, which is exactly where AppVerifier places its DLLs.
    let ifeo_match = ifeo_verifier_dlls
        .iter()
        .any(|dll| ifeo_verifier_dll_matches(dll, module_path));
    let appinit_match = appinit_dlls
        .iter()
        .any(|dll| appinit_entry_matches(dll, module_path));

    // 1. System: under %SystemRoot% AND Microsoft-signed, with no registry
    //    hook naming it.
    if under_system_root && signature == SignatureStatus::Microsoft && !ifeo_match && !appinit_match
    {
        return ModuleProvenance::System;
    }

    // 2. AppOwned: in the target's exe directory or subtree. A module whose
    //    file name shadows a known system DLL without being Microsoft-signed
    //    is a proxy DLL sideload (ReShade, Special K, ENB) and is external.
    if under_app_dir && !ifeo_match && !appinit_match {
        if is_known_system_dll_name(module_path) && signature != SignatureStatus::Microsoft {
            let mut reasons = vec![InfluenceReason::ProxyDllSideload];
            if matches!(
                signature,
                SignatureStatus::Unsigned | SignatureStatus::Unknown
            ) {
                reasons.push(InfluenceReason::Unsigned);
            }
            return ModuleProvenance::InjectedOrExternal {
                reasons,
                source_process: None,
            };
        }
        return ModuleProvenance::AppOwned;
    }

    // 3. SharedRuntime: common files, driver store, .NET, WinSxS. Only
    //    signed modules earn the shared classification; an unsigned DLL
    //    dropped into Common Files or WinSxS is external.
    if in_shared_runtime
        && !ifeo_match
        && !appinit_match
        && matches!(
            signature,
            SignatureStatus::Signed | SignatureStatus::Microsoft
        )
    {
        return ModuleProvenance::SharedRuntime;
    }

    // 4. InjectedOrExternal: accumulate every applicable reason.
    let mut reasons = Vec::new();

    if ifeo_match {
        reasons.push(InfluenceReason::IFEOVerifierDll);
    }
    if appinit_match {
        reasons.push(InfluenceReason::AppInitDLL);
    }
    if under_app_dir
        && is_known_system_dll_name(module_path)
        && signature != SignatureStatus::Microsoft
    {
        reasons.push(InfluenceReason::ProxyDllSideload);
    }
    if !is_expected_location(module_path, proc_path) {
        reasons.push(InfluenceReason::ExternalDirectory);
    }
    if matches!(
        signature,
        SignatureStatus::Unsigned | SignatureStatus::Unknown
    ) {
        reasons.push(InfluenceReason::Unsigned);
    }
    // A signed non-Microsoft DLL under %SystemRoot% would otherwise produce
    // an empty reason list: it is in an expected location, signed, and not
    // in a suspicious path. Name the condition explicitly.
    if under_system_root && signature == SignatureStatus::Signed && !ifeo_match && !appinit_match {
        reasons.push(InfluenceReason::NonMicrosoftSystemDll);
    }
    // ORIGIN_THREADS_UNKNOWN (usize::MAX) is not 0, so the NoOriginThreads
    // reason is skipped when thread evidence is unavailable.
    if origin_thread_count == 0 {
        reasons.push(InfluenceReason::NoOriginThreads);
    }
    if is_suspicious_path(module_path) {
        reasons.push(InfluenceReason::KnownSuspiciousPath);
    }

    ModuleProvenance::InjectedOrExternal {
        reasons,
        source_process: None,
    }
}

// ============================================================================
// Anti-cheat detections (Phase 2)
// ============================================================================

/// PEB field offsets. `BeingDebugged` is at 0x002 on both x86 and x64;
/// `NtGlobalFlag` is at 0x0BC on x64 and 0x068 on x86.
const PEB_BEING_DEBUGGED_OFFSET: usize = 0x002;
const PEB_NT_GLOBAL_FLAG_OFFSET_X64: usize = 0x0BC;
const PEB_NT_GLOBAL_FLAG_OFFSET_X86: usize = 0x068;
/// How much of the PEB to read: enough to cover NtGlobalFlag on both
/// architectures.
const PEB_READ_SIZE: usize = 0x100;

/// Detect debugger attachment on the target process across all available
/// signals. Every field is `None` when the corresponding query was
/// unavailable — a protected process that denies `PROCESS_QUERY_INFORMATION`
/// yields `error: Some(..)` and all-`None` fields, never a false "clean".
///
/// `threads` supplies the TIDs for the hardware-breakpoint check; when
/// `None`, that check is skipped (the field stays empty, which callers must
/// not read as "no breakpoints").
pub fn detect_debugger(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    threads: Option<&[ProcessThread]>,
) -> DebuggerInfo {
    let mut result = DebuggerInfo::default();
    let _debug_priv = acquire_debug_privilege();

    // Full query access unlocks the debug-port and PEB reads; fall back to
    // limited access so at least CheckRemoteDebuggerPresent still runs.
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_INFORMATION | th::PROCESS_VM_READ,
        expected_start_epoch_s,
    )
    .or_else(|_| {
        open_process_verified(
            pid,
            th::PROCESS_QUERY_LIMITED_INFORMATION,
            expected_start_epoch_s,
        )
    });
    let process = match process {
        Ok(process) => process,
        Err(error) => {
            result.error = Some(format!("{error}"));
            return result;
        }
    };
    let handle = process.raw();

    // 1. CheckRemoteDebuggerPresent — the Win32 wrapper around the debug port.
    let mut present = BOOL::default();
    // SAFETY: `present` is a live output; the kernel validates the handle.
    result.check_remote_present = unsafe { CheckRemoteDebuggerPresent(handle, &mut present) }
        .ok()
        .map(|()| present.as_bool());

    // 2. ProcessDebugPort — non-zero means a user-mode debugger is attached.
    result.debug_port = info::nt_process::<usize>(handle, ProcessDebugPort).map(|port| port != 0);

    // 3. ProcessDebugObjectHandle — succeeds only when a kernel debug object
    //    exists. STATUS_PORT_NOT_SET is a clean "no kernel debugger".
    let mut debug_object = HANDLE::default();
    // SAFETY: the pointer and size describe `debug_object`.
    let status = unsafe {
        windows::Wdk::System::Threading::NtQueryInformationProcess(
            handle,
            ProcessDebugObjectHandle,
            (&raw mut debug_object).cast(),
            size_of::<HANDLE>() as u32,
            std::ptr::null_mut(),
        )
    };
    result.debug_object = if status.0 == 0 {
        Some(!debug_object.is_invalid())
    } else if status == windows::Win32::Foundation::STATUS_PORT_NOT_SET {
        Some(false)
    } else {
        None
    };

    // 4. ProcessDebugFlags — 0 means the process is being debugged.
    result.debug_flags = info::nt_process::<u32>(handle, ProcessDebugFlags);

    // 5. PEB BeingDebugged + NtGlobalFlag, read from the target's address
    //    space. Needs PROCESS_VM_READ; skipped when only limited access was
    //    granted.
    if let Some(basic) =
        info::nt_process::<PROCESS_BASIC_INFORMATION>(handle, ProcessBasicInformation)
        && !basic.PebBaseAddress.is_null()
    {
        let peb_address = basic.PebBaseAddress as *const u8;
        let mut peb_bytes = [0u8; PEB_READ_SIZE];
        let mut bytes_read = 0usize;
        // SAFETY: `peb_bytes` is a live output buffer of PEB_READ_SIZE bytes;
        // the kernel validates the process handle and the remote address.
        let read_ok = unsafe {
            ReadProcessMemory(
                handle,
                peb_address.cast(),
                peb_bytes.as_mut_ptr().cast(),
                PEB_READ_SIZE,
                Some(&mut bytes_read),
            )
        }
        .is_ok();
        if read_ok && bytes_read > PEB_BEING_DEBUGGED_OFFSET {
            result.peb_being_debugged = Some(peb_bytes[PEB_BEING_DEBUGGED_OFFSET] != 0);
            // NtGlobalFlag offset depends on the target's bitness.
            let mut wow64 = BOOL::default();
            // SAFETY: `wow64` is a live output; the kernel validates the handle.
            let is_wow64 =
                unsafe { windows::Win32::System::Threading::IsWow64Process(handle, &mut wow64) }
                    .is_ok()
                    && wow64.as_bool();
            let flag_offset = if is_wow64 {
                PEB_NT_GLOBAL_FLAG_OFFSET_X86
            } else {
                PEB_NT_GLOBAL_FLAG_OFFSET_X64
            };
            if bytes_read >= flag_offset + 4 {
                result.peb_nt_global_flag = Some(u32::from_le_bytes(
                    peb_bytes[flag_offset..flag_offset + 4]
                        .try_into()
                        .unwrap_or([0; 4]),
                ));
            }
        }
    }

    // 6. Hardware breakpoints: DR0-DR3 set on any thread. GetThreadContext is
    //    a point-in-time kernel snapshot; it does not suspend the thread.
    if let Some(threads) = threads {
        for thread in threads {
            if thread_has_hardware_breakpoint(thread.tid) {
                result.hardware_breakpoint_threads.push(thread.tid);
            }
        }
    }

    result
}

/// Whether one thread has any hardware breakpoint (DR0-DR3) set. Opens the
/// thread with `THREAD_GET_CONTEXT`; returns `false` when the thread cannot
/// be opened (protected process, exited thread) — the caller treats the
/// absence as "no evidence", not as a clean bill.
///
/// x86_64-only: the `CONTEXT` struct exposes `Dr0`-`Dr3` only on x86/x86_64.
/// ARM64 uses DBGBVR/DBGBCR debug registers that the windows crate does not
/// surface through `CONTEXT`, so the check is skipped there.
#[cfg(target_arch = "x86_64")]
fn thread_has_hardware_breakpoint(tid: u32) -> bool {
    let Ok(thread) = handle::open_thread(th::THREAD_GET_CONTEXT, tid) else {
        return false;
    };
    let mut context = CONTEXT {
        ContextFlags: CONTEXT_DEBUG_REGISTERS_AMD64,
        ..Default::default()
    };
    // SAFETY: `context` carries its own size via ContextFlags; the kernel
    // validates the thread handle. GetThreadContext does not suspend the
    // thread — it is a point-in-time register snapshot.
    let ok = unsafe { GetThreadContext(thread.raw(), &mut context) }.is_ok();
    ok && (context.Dr0 != 0 || context.Dr1 != 0 || context.Dr2 != 0 || context.Dr3 != 0)
}

/// ARM64 stub: hardware breakpoint registers (DBGBVR/DBGBCR) are not exposed
/// via the standard `CONTEXT` struct in the windows crate, so this check
/// always reports no evidence on non-x86_64 targets.
#[cfg(not(target_arch = "x86_64"))]
fn thread_has_hardware_breakpoint(_tid: u32) -> bool {
    false
}

/// Scan for overlay windows drawn on top of the target process's windows:
/// top-level windows with `WS_EX_TOPMOST` plus (`WS_EX_LAYERED` or
/// `WS_EX_TRANSPARENT`) whose rectangle overlaps one of the target's window
/// rectangles. Catches Discord/Steam/OBS overlays and external ESP cheat
/// overlays that inject zero DLLs. No process handle is needed — EnumWindows
/// is session-wide.
pub fn scan_overlay_windows(target_pid: u32) -> Vec<OverlayWindowInfo> {
    use std::ops::ControlFlow;

    // First pass: collect the target's own top-level window rectangles.
    let mut target_rects: Vec<RECT> = Vec::new();
    window::enum_windows(|hwnd| {
        let mut pid = 0u32;
        api::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == target_pid && api::IsWindowVisible(hwnd).as_bool() {
            let mut rect = RECT::default();
            if api::GetWindowRect(hwnd, &mut rect).is_ok() && !rect_is_empty(&rect) {
                target_rects.push(rect);
            }
        }
        ControlFlow::Continue(())
    });
    if target_rects.is_empty() {
        return Vec::new();
    }

    // Second pass: find topmost+layered/transparent windows overlapping the
    // target that belong to a different process.
    let mut overlays: Vec<OverlayWindowInfo> = Vec::new();
    window::enum_windows(|hwnd| {
        let mut pid = 0u32;
        api::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == target_pid || pid == 0 {
            return ControlFlow::Continue(());
        }
        if !api::IsWindowVisible(hwnd).as_bool() {
            return ControlFlow::Continue(());
        }
        let ex_style = api::GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let is_topmost = ex_style & WS_EX_TOPMOST.0 != 0;
        let is_layered_or_transparent = ex_style & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) != 0;
        if !is_topmost || !is_layered_or_transparent {
            return ControlFlow::Continue(());
        }
        let mut rect = RECT::default();
        if api::GetWindowRect(hwnd, &mut rect).is_err() || rect_is_empty(&rect) {
            return ControlFlow::Continue(());
        }
        if !target_rects
            .iter()
            .any(|target| rects_overlap(target, &rect))
        {
            return ControlFlow::Continue(());
        }
        // Resolve the owning process name for the report.
        let owner_name = handle::open_process(th::PROCESS_QUERY_LIMITED_INFORMATION, pid)
            .ok()
            .and_then(|process| {
                handle::process_image_path(process.raw(), th::PROCESS_NAME_WIN32).ok()
            })
            .and_then(|path| {
                Path::new(&path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        let mut title_buffer = [0u16; 512];
        let title_len = api::InternalGetWindowText(hwnd, &mut title_buffer);
        let title_len = usize::try_from(title_len)
            .unwrap_or(0)
            .min(title_buffer.len());
        overlays.push(OverlayWindowInfo {
            title: String::from_utf16_lossy(&title_buffer[..title_len]),
            owner_pid: pid,
            owner_name,
            ex_style,
        });
        ControlFlow::Continue(())
    });
    overlays
}

/// Whether a window rectangle has zero area.
fn rect_is_empty(rect: &RECT) -> bool {
    rect.right <= rect.left || rect.bottom <= rect.top
}

/// Whether two rectangles overlap (intersection has non-zero area).
fn rects_overlap(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Find threads whose start address lies outside every loaded module's
/// range. A thread starting in unbacked memory is a manual-map / shellcode
/// signal: legitimate threads start inside a mapped image (the exe, a DLL,
/// or a system module). Pure function: the caller supplies both lists.
///
/// Threads with no recorded start address (`None`) are skipped — the kernel
/// zeroes Win32StartAddress for callers without SeDebugPrivilege on current
/// Windows 11 builds, and "unknown" must not read as "suspicious".
pub fn find_invalid_thread_starts(
    threads: &[ProcessThread],
    modules: &[ProcessModule],
) -> Vec<ThreadStartIssue> {
    threads
        .iter()
        .filter_map(|thread| {
            let start = thread.start_address?;
            let inside_any_module = modules.iter().any(|module| {
                start >= module.base_address && start - module.base_address < module.size_bytes
            });
            (!inside_any_module).then_some(ThreadStartIssue {
                tid: thread.tid,
                start_address: start,
            })
        })
        .collect()
}

/// Page-protection bits that make a region executable.
const EXECUTE_PROTECTIONS: &[PAGE_PROTECTION_FLAGS] = &[
    PAGE_EXECUTE,
    PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY,
];

/// Whether `protect` is one of the PAGE_EXECUTE* values.
fn is_executable_protection(protect: PAGE_PROTECTION_FLAGS) -> bool {
    EXECUTE_PROTECTIONS.contains(&protect)
}

/// Scan the target's virtual address space for executable regions not backed
/// by any loaded module: `MEM_PRIVATE` or `MEM_MAPPED` regions with
/// `PAGE_EXECUTE*` protection. These are the footprint of reflective DLL
/// injection, manual mapping, and shellcode. Regions whose base holds an
/// MZ/PE header are flagged separately.
///
/// Returns an error when the process cannot be opened or queried — the
/// caller must render that as "unavailable", never as "no unbacked memory".
pub fn scan_unbacked_memory(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    modules: &[ProcessModule],
) -> Result<Vec<UnbackedRegionInfo>, tm_core::TmError> {
    let _debug_priv = acquire_debug_privilege();
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_INFORMATION | th::PROCESS_VM_READ,
        expected_start_epoch_s,
    )?;
    let handle = process.raw();

    // The scan walks from address 0 upward; VirtualQueryEx fails at the top
    // of the user-mode address space, which ends the loop.
    let mut regions = Vec::new();
    let mut address: usize = 0;
    // Cap the region count so a hostile or corrupt address space cannot keep
    // the scanner busy indefinitely.
    const MAX_REGIONS: usize = 4096;
    while regions.len() < MAX_REGIONS {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `mbi` is a live output of the size VirtualQueryEx expects;
        // the kernel validates the process handle and the address.
        let queried = unsafe {
            VirtualQueryEx(
                handle,
                Some(address as *const core::ffi::c_void),
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 {
            break;
        }
        let base = mbi.BaseAddress as usize;
        let size = mbi.RegionSize;
        let Some(next) = base.checked_add(size) else {
            break;
        };
        if next <= address {
            break;
        }
        address = next;

        // Only committed regions have meaningful protection/type.
        if mbi.State != MEM_COMMIT {
            continue;
        }
        // Only MEM_PRIVATE and MEM_MAPPED can be unbacked; MEM_IMAGE regions
        // are file-backed by definition (module stomping is a Phase 3 check).
        if mbi.Type != MEM_PRIVATE && mbi.Type != MEM_MAPPED {
            continue;
        }
        if !is_executable_protection(mbi.Protect) {
            continue;
        }
        let region_base = base as u64;
        let region_end = region_base.saturating_add(size as u64);
        // Skip regions that overlap any loaded module.
        let overlaps_module = modules.iter().any(|module| {
            let module_end = module.base_address.saturating_add(module.size_bytes);
            region_base < module_end && region_end > module.base_address
        });
        if overlaps_module {
            continue;
        }
        // Read the first bytes to check for an MZ/PE header.
        let has_pe_header = region_has_pe_header(handle, base, size);
        regions.push(UnbackedRegionInfo {
            base_address: region_base,
            size_bytes: size as u64,
            protection: mbi.Protect.0,
            is_mapped: mbi.Type == MEM_MAPPED,
            has_pe_header,
        });
    }
    Ok(regions)
}

/// Whether the region at `base` starts with an MZ header (`0x5A4D`) whose
/// PE header offset points at a `PE\0\0` signature. Reads at most the first
/// page; returns `false` when the read fails.
fn region_has_pe_header(handle: HANDLE, base: usize, region_size: usize) -> bool {
    let read_size = region_size.min(0x1000);
    if read_size < 0x40 {
        return false;
    }
    let mut buffer = vec![0u8; read_size];
    let mut bytes_read = 0usize;
    // SAFETY: `buffer` is a live output of `read_size` bytes; the kernel
    // validates the process handle and the remote address.
    let ok = unsafe {
        ReadProcessMemory(
            handle,
            base as *const core::ffi::c_void,
            buffer.as_mut_ptr().cast(),
            read_size,
            Some(&mut bytes_read),
        )
    }
    .is_ok();
    ok && bytes_read >= 0x40 && bytes_have_pe_header(&buffer[..bytes_read])
}

/// Whether `bytes` starts with an MZ header whose `e_lfanew` points at a
/// `PE\0\0` signature. Pure parsing logic, split out for unit tests.
fn bytes_have_pe_header(bytes: &[u8]) -> bool {
    if bytes.len() < 0x40 {
        return false;
    }
    // MZ signature.
    if bytes[0] != 0x4D || bytes[1] != 0x5A {
        return false;
    }
    // e_lfanew at 0x3C points at the PE signature.
    let pe_offset = u32::from_le_bytes(bytes[0x3C..0x40].try_into().unwrap_or([0; 4])) as usize;
    if pe_offset + 4 > bytes.len() {
        return false;
    }
    bytes[pe_offset] == 0x50
        && bytes[pe_offset + 1] == 0x45
        && bytes[pe_offset + 2] == 0
        && bytes[pe_offset + 3] == 0
}

// ============================================================================
// Registry-based influence detection (Phase 2, Addition 5)
// ============================================================================

/// The AppCertDlls key: DLLs listed here load into every process that calls
/// CreateProcess/WinExec. A classic stealth-injection persistence vector.
const APPCERT_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\AppCertDlls";

/// Read all AppCertDlls entries. Value names are decimal indices ("0", "1",
/// ...); the value data is the DLL path. Entries are returned sorted by
/// their numeric index so the report order is stable.
pub fn read_appcert_dlls() -> Vec<String> {
    let mut dlls = Vec::new();
    let Ok(key) = LOCAL_MACHINE.open(APPCERT_KEY) else {
        return dlls;
    };
    let Ok(values) = key.values() else {
        return dlls;
    };
    let mut entries: Vec<(u32, String)> = Vec::new();
    for (name, value) in values {
        if value.ty() != registry::Type::String {
            continue;
        }
        let path = registry::decode(&value);
        if path.is_empty() {
            continue;
        }
        // Numeric value names sort by their index; anything else sorts last.
        let index = name.parse::<u32>().unwrap_or(u32::MAX);
        entries.push((index, path));
    }
    entries.sort_by_key(|(index, _)| *index);
    for (_, path) in entries {
        if !dlls.iter().any(|known| known.eq_ignore_ascii_case(&path)) {
            dlls.push(path);
        }
    }
    dlls
}

/// The SilentProcessExit root, in both registry views.
const SILENT_EXIT_ROOT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\SilentProcessExit";
const SILENT_EXIT_ROOT_WOW64: &str =
    r"SOFTWARE\WOW6432Node\Microsoft\Windows NT\CurrentVersion\SilentProcessExit";

/// Read the SilentProcessExit entry for one executable name. Returns `None`
/// when no subkey exists for it. `MonitorProcess` paired with IFEO
/// `GlobalFlag & 0x200` is a classic persistence/injection vector.
pub fn read_silent_process_exit(exe_name: &str) -> Option<SilentProcessExitInfo> {
    // Same injection-safety rule as the IFEO reader: a path separator would
    // escape the SilentProcessExit root.
    if exe_name.is_empty() || exe_name.contains(['\\', '/']) {
        return None;
    }
    for root in [SILENT_EXIT_ROOT, SILENT_EXIT_ROOT_WOW64] {
        let path = format!("{root}\\{exe_name}");
        if LOCAL_MACHINE.open(&path).is_err() {
            continue;
        }
        let read_text = |name: &str| match registry::text(LOCAL_MACHINE, &path, name) {
            registry::Text::Text(value) => Some(value),
            _ => None,
        };
        let info = SilentProcessExitInfo {
            exe_name: exe_name.to_string(),
            reporting_mode: registry::dword(LOCAL_MACHINE, &path, "ReportingMode"),
            monitor_process: read_text("MonitorProcess"),
            local_dump_folder: read_text("LocalDumpFolder"),
            dump_type: registry::dword(LOCAL_MACHINE, &path, "DumpType"),
        };
        if info.reporting_mode.is_some()
            || info.monitor_process.is_some()
            || info.local_dump_folder.is_some()
            || info.dump_type.is_some()
        {
            return Some(info);
        }
    }
    None
}

/// The AppCompatFlags Layers key path, identical in both hives.
const APPCOMPAT_LAYERS_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";

/// Read the AppCompatFlags Layers entries for one executable path. The value
/// name is the full exe path; the value data is the space-separated shim
/// flags (e.g. `RUNASADMIN WIN8RTM HIGHDPIAWARE`). Both HKLM and HKCU views
/// are read.
pub fn read_appcompat_layers(exe_path: &str) -> Vec<AppCompatLayerInfo> {
    let mut layers = Vec::new();
    if exe_path.is_empty() {
        return layers;
    }
    for (root, per_user) in [(LOCAL_MACHINE, false), (CURRENT_USER, true)] {
        if let registry::Text::Text(flags) = registry::text(root, APPCOMPAT_LAYERS_KEY, exe_path)
            && !flags.is_empty()
        {
            layers.push(AppCompatLayerInfo {
                exe_path: exe_path.to_string(),
                flags,
                per_user,
            });
        }
    }
    layers
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn p(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    #[test]
    fn system_root_microsoft_signed_is_system() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\System32\kernel32.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Microsoft, 5, &[], &[]);
        assert_eq!(result, ModuleProvenance::System);
    }

    #[test]
    fn system_root_unsigned_is_not_system() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\System32\evil.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Unsigned, 5, &[], &[]);
        // Under SystemRoot but not Microsoft-signed: falls through to
        // InjectedOrExternal with Unsigned reason.
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::Unsigned));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn app_directory_is_app_owned() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Apps\MyApp\helper.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Signed, 3, &[], &[]);
        assert_eq!(result, ModuleProvenance::AppOwned);
    }

    #[test]
    fn app_subdirectory_is_app_owned() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Apps\MyApp\plugins\plugin.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Unsigned, 0, &[], &[]);
        assert_eq!(result, ModuleProvenance::AppOwned);
    }

    #[test]
    fn common_files_is_shared_runtime() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Program Files\Common Files\Vendor\runtime.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Signed, 2, &[], &[]);
        assert_eq!(result, ModuleProvenance::SharedRuntime);
    }

    #[test]
    fn winsxs_is_shared_runtime() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\WinSxS\amd64_microsoft.vc90.crt_abc123\msvcr90.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Microsoft, 1, &[], &[]);
        // WinSxS under SystemRoot + Microsoft-signed hits the System rule
        // first; without the signature it is SharedRuntime.
        assert_eq!(result, ModuleProvenance::System);

        let result = classify_module(&proc, &module, SignatureStatus::Signed, 1, &[], &[]);
        assert_eq!(result, ModuleProvenance::SharedRuntime);
    }

    #[test]
    fn temp_path_is_suspicious() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Users\Bob\AppData\Local\Temp\inject.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Unsigned, 0, &[], &[]);
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::ExternalDirectory));
                assert!(reasons.contains(&InfluenceReason::Unsigned));
                assert!(reasons.contains(&InfluenceReason::NoOriginThreads));
                assert!(reasons.contains(&InfluenceReason::KnownSuspiciousPath));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn appinit_dll_is_flagged() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Tools\hook.dll");
        let appinit = vec![r"C:\Tools\hook.dll".to_string()];
        let result = classify_module(&proc, &module, SignatureStatus::Signed, 4, &appinit, &[]);
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::AppInitDLL));
                assert!(reasons.contains(&InfluenceReason::ExternalDirectory));
                // Signed and has origin threads: no Unsigned/NoOriginThreads.
                assert!(!reasons.contains(&InfluenceReason::Unsigned));
                assert!(!reasons.contains(&InfluenceReason::NoOriginThreads));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn external_signed_with_threads_has_minimal_reasons() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Vendor\SDK\vendor.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Signed, 7, &[], &[]);
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert_eq!(reasons, vec![InfluenceReason::ExternalDirectory]);
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn provenance_priority_system_before_app_before_shared() {
        let proc = p(r"C:\Windows\System32\svchost.exe");
        // A module in the same directory as a System32 process: System wins
        // because the process itself lives under SystemRoot.
        let module = p(r"C:\Windows\System32\ntdll.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Microsoft, 10, &[], &[]);
        assert_eq!(result, ModuleProvenance::System);
    }

    #[test]
    fn is_suspicious_path_detects_temp_and_appdata() {
        assert!(is_suspicious_path(&p(
            r"C:\Users\Bob\AppData\Local\Temp\x.dll"
        )));
        assert!(is_suspicious_path(&p(r"C:\Windows\Temp\x.dll")));
        assert!(is_suspicious_path(&p(r"C:\Users\Public\x.dll")));
        assert!(is_suspicious_path(&p(r"C:\ProgramData\x.dll")));
        assert!(!is_suspicious_path(&p(r"C:\Windows\System32\x.dll")));
        assert!(!is_suspicious_path(&p(r"C:\Program Files\App\x.dll")));
    }

    #[test]
    fn is_shared_runtime_detects_common_files_and_winsxs() {
        assert!(is_shared_runtime_path(&p(
            r"C:\Program Files\Common Files\microsoft shared\VC\msvcr120.dll"
        )));
        assert!(is_shared_runtime_path(&p(
            r"C:\Program Files (x86)\Common Files\Vendor\runtime.dll"
        )));
        assert!(is_shared_runtime_path(&p(
            r"C:\Windows\WinSxS\amd64_netfx4\System.dll"
        )));
        assert!(is_shared_runtime_path(&p(
            r"C:\Windows\System32\DriverStore\FileRepository\nvapi.dll"
        )));
        assert!(!is_shared_runtime_path(&p(r"C:\Apps\MyApp\helper.dll")));
        assert!(!is_shared_runtime_path(&p(
            r"C:\Windows\System32\kernel32.dll"
        )));
    }

    #[test]
    fn paths_equivalent_ignores_case() {
        assert!(paths_equivalent(
            &p(r"C:\Tools\Hook.dll"),
            &p(r"c:\tools\hook.DLL")
        ));
        assert!(!paths_equivalent(
            &p(r"C:\Tools\a.dll"),
            &p(r"C:\Tools\b.dll")
        ));
    }

    #[test]
    fn module_provenance_is_external_only_for_injected() {
        assert!(
            ModuleProvenance::InjectedOrExternal {
                reasons: vec![],
                source_process: None,
            }
            .is_external()
        );
        assert!(!ModuleProvenance::AppOwned.is_external());
        assert!(!ModuleProvenance::System.is_external());
        assert!(!ModuleProvenance::SharedRuntime.is_external());
    }

    #[test]
    fn path_prefix_match_ignores_case() {
        // %SystemRoot% is commonly C:\WINDOWS while module paths use
        // C:\Windows\System32 — the prefix check must not depend on case.
        assert!(path_starts_with_ignore_case(
            &p(r"C:\Windows\System32\kernel32.dll"),
            &p(r"C:\WINDOWS")
        ));
        assert!(path_starts_with_ignore_case(
            &p(r"c:\windows\system32\kernel32.dll"),
            &p(r"C:\Windows")
        ));
        // Component-wise: a sibling directory sharing a string prefix is
        // NOT under the root, and neither is a different drive.
        assert!(!path_starts_with_ignore_case(
            &p(r"C:\WindowsOld\kernel32.dll"),
            &p(r"C:\Windows")
        ));
        assert!(!path_starts_with_ignore_case(
            &p(r"D:\Windows\System32\kernel32.dll"),
            &p(r"C:\Windows")
        ));
        // A root deeper than the path cannot match.
        assert!(!path_starts_with_ignore_case(
            &p(r"C:\Windows"),
            &p(r"C:\Windows\System32")
        ));
    }

    #[test]
    fn app_directory_prefix_ignores_case() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        assert!(is_under_directory(&p(r"c:\apps\myapp\helper.dll"), &proc));
        assert!(is_under_directory(
            &p(r"C:\APPS\MYAPP\plugins\plugin.dll"),
            &proc
        ));
        assert!(!is_under_directory(&p(r"C:\Apps\MyAppX\helper.dll"), &proc));
        assert!(!is_under_directory(&p(r"D:\Apps\MyApp\helper.dll"), &proc));
    }

    #[test]
    fn system_root_classification_ignores_case() {
        // A Microsoft-signed module under %SystemRoot% is System whatever
        // case the enumerated path uses; before the case-insensitive prefix
        // check it fell through to InjectedOrExternal.
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"c:\windows\system32\kernel32.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Microsoft, 5, &[], &[]);
        assert_eq!(result, ModuleProvenance::System);
    }

    #[test]
    fn appinit_value_splits_on_commas_and_whitespace() {
        assert_eq!(
            split_appinit_dlls(r"C:\Tools\hook.dll, C:\Tools\other.dll"),
            [r"C:\Tools\hook.dll", r"C:\Tools\other.dll"]
        );
        assert_eq!(
            split_appinit_dlls(r"C:\Tools\hook.dll C:\Tools\other.dll"),
            [r"C:\Tools\hook.dll", r"C:\Tools\other.dll"]
        );
        assert_eq!(
            split_appinit_dlls("C:\\Tools\\hook.dll,\tC:\\Tools\\other.dll"),
            [r"C:\Tools\hook.dll", r"C:\Tools\other.dll"]
        );
        assert!(split_appinit_dlls("").is_empty());
        assert!(split_appinit_dlls(" , ").is_empty());
    }

    #[test]
    fn ifeo_rejects_names_with_path_separators() {
        // A separator would escape the IFEO root and read a different key;
        // these return None before any registry access.
        assert!(read_ifeo_entry(r"sub\key").is_none());
        assert!(read_ifeo_entry("sub/key").is_none());
        assert!(read_ifeo_entry(r"..\..\Evil").is_none());
        assert!(read_ifeo_entry("").is_none());
        // A plain name with no IFEO subkey is also None.
        assert!(read_ifeo_entry("taskman-no-such-exe-xyz123.exe").is_none());
    }

    #[test]
    fn proxy_dll_sideload_in_app_dir_is_external() {
        // ReShade/Special K drop a d3d11.dll next to the game exe. It must
        // not classify as AppOwned.
        let proc = p(r"C:\Games\MyGame\mygame.exe");
        let module = p(r"C:\Games\MyGame\d3d11.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Signed, 3, &[], &[]);
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::ProxyDllSideload));
                assert!(!reasons.contains(&InfluenceReason::Unsigned));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn proxy_dll_sideload_unsigned_also_flags_unsigned() {
        let proc = p(r"C:\Games\MyGame\mygame.exe");
        let module = p(r"C:\Games\MyGame\dxgi.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Unsigned, 0, &[], &[]);
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::ProxyDllSideload));
                assert!(reasons.contains(&InfluenceReason::Unsigned));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn microsoft_signed_system_dll_name_in_app_dir_is_app_owned() {
        // A Microsoft-signed d3d11.dll in the app dir (e.g. a redistributable)
        // is not a proxy sideload.
        let proc = p(r"C:\Games\MyGame\mygame.exe");
        let module = p(r"C:\Games\MyGame\d3d11.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Microsoft, 3, &[], &[]);
        assert_eq!(result, ModuleProvenance::AppOwned);
    }

    #[test]
    fn non_system_dll_name_in_app_dir_is_app_owned() {
        let proc = p(r"C:\Games\MyGame\mygame.exe");
        let module = p(r"C:\Games\MyGame\helper.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Unsigned, 0, &[], &[]);
        assert_eq!(result, ModuleProvenance::AppOwned);
    }

    #[test]
    fn unsigned_shared_runtime_is_external() {
        // An unsigned DLL dropped into Common Files must not classify as
        // SharedRuntime.
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Program Files\Common Files\Vendor\evil.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Unsigned, 3, &[], &[]);
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::Unsigned));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn signed_shared_runtime_is_shared() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Program Files\Common Files\Vendor\runtime.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Signed, 3, &[], &[]);
        assert_eq!(result, ModuleProvenance::SharedRuntime);
    }

    #[test]
    fn signed_non_microsoft_under_system_root_has_reason() {
        // A third-party signed DLL in System32 must not produce an empty
        // reason list.
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\System32\vendor.dll");
        let result = classify_module(&proc, &module, SignatureStatus::Signed, 5, &[], &[]);
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(
                    reasons.contains(&InfluenceReason::NonMicrosoftSystemDll),
                    "reasons: {reasons:?}"
                );
                assert!(!reasons.is_empty());
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn ifeo_verifier_dll_is_flagged() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\System32\verifier.dll");
        let verifier_dlls = vec![r"C:\Windows\System32\verifier.dll".to_string()];
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Microsoft,
            5,
            &[],
            &verifier_dlls,
        );
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::IFEOVerifierDll));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn ifeo_verifier_dll_in_app_dir_is_flagged() {
        // AppVerifier DLLs can live next to the exe; they must still flag.
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Apps\MyApp\verifier.dll");
        let verifier_dlls = vec![r"C:\Apps\MyApp\verifier.dll".to_string()];
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Signed,
            3,
            &[],
            &verifier_dlls,
        );
        match result {
            ModuleProvenance::InjectedOrExternal { reasons, .. } => {
                assert!(reasons.contains(&InfluenceReason::IFEOVerifierDll));
            }
            other => panic!("expected InjectedOrExternal, got {other:?}"),
        }
    }

    #[test]
    fn split_verifier_dlls_splits_on_whitespace() {
        assert_eq!(
            split_verifier_dlls(r"C:\Tools\a.dll C:\Tools\b.dll"),
            [r"C:\Tools\a.dll", r"C:\Tools\b.dll"]
        );
        assert_eq!(split_verifier_dlls("verifier.dll"), ["verifier.dll"]);
        assert!(split_verifier_dlls("").is_empty());
        assert!(split_verifier_dlls("   ").is_empty());
    }

    #[test]
    fn known_system_dll_names_match_case_insensitively() {
        assert!(is_known_system_dll_name(&p(r"C:\Games\d3d11.dll")));
        assert!(is_known_system_dll_name(&p(r"C:\Games\D3D11.DLL")));
        assert!(is_known_system_dll_name(&p(r"C:\Games\dxgi.dll")));
        assert!(is_known_system_dll_name(&p(r"C:\Games\version.dll")));
        assert!(!is_known_system_dll_name(&p(r"C:\Games\helper.dll")));
        assert!(!is_known_system_dll_name(&p(r"C:\Games\mygame.exe")));
    }

    // ---- Anti-cheat detection unit tests (pure logic) ----

    fn make_thread(tid: u32, start_address: Option<u64>) -> ProcessThread {
        ProcessThread {
            tid,
            name: None,
            start_address,
            priority: 8,
            base_priority: 8,
            nice: None,
            context_switches: None,
            kernel_time_100ns: 0,
            user_time_100ns: 0,
            created_epoch_s: None,
            state: crate::actions::ThreadState::Waiting,
            wait_reason: None,
            wait_channel: None,
            cycles: None,
        }
    }

    fn make_module(base: u64, size: u64) -> ProcessModule {
        ProcessModule {
            name: "mod.dll".into(),
            path: r"C:\mod.dll".into(),
            base_address: base,
            size_bytes: size,
        }
    }

    #[test]
    fn thread_start_inside_module_is_not_flagged() {
        let modules = vec![make_module(0x1000, 0x500), make_module(0x8000, 0x1000)];
        let threads = vec![
            make_thread(1, Some(0x1100)), // inside first module
            make_thread(2, Some(0x8FFF)), // inside second module
        ];
        assert!(find_invalid_thread_starts(&threads, &modules).is_empty());
    }

    #[test]
    fn thread_start_outside_all_modules_is_flagged() {
        let modules = vec![make_module(0x1000, 0x500)];
        let threads = vec![
            make_thread(1, Some(0x1100)), // inside
            make_thread(2, Some(0x5000)), // outside — manual-map signal
            make_thread(3, None),         // unknown — skipped, not flagged
        ];
        let issues = find_invalid_thread_starts(&threads, &modules);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].tid, 2);
        assert_eq!(issues[0].start_address, 0x5000);
    }

    #[test]
    fn thread_start_at_module_boundary_is_inside() {
        let modules = vec![make_module(0x1000, 0x500)];
        // Start address exactly at base + size - 1 is still inside.
        let threads = vec![make_thread(1, Some(0x1000 + 0x500 - 1))];
        assert!(find_invalid_thread_starts(&threads, &modules).is_empty());
        // Start address exactly at base + size is outside.
        let threads = vec![make_thread(1, Some(0x1000 + 0x500))];
        assert_eq!(find_invalid_thread_starts(&threads, &modules).len(), 1);
    }

    #[test]
    fn rects_overlap_detects_intersection() {
        let a = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        };
        let b = RECT {
            left: 50,
            top: 50,
            right: 150,
            bottom: 150,
        };
        let c = RECT {
            left: 200,
            top: 200,
            right: 300,
            bottom: 300,
        };
        let d = RECT {
            left: 100,
            top: 0,
            right: 200,
            bottom: 100,
        }; // touches edge
        assert!(rects_overlap(&a, &b));
        assert!(rects_overlap(&b, &a));
        assert!(!rects_overlap(&a, &c));
        assert!(!rects_overlap(&a, &d), "touching edges do not overlap");
    }

    #[test]
    fn rect_is_empty_detects_zero_area() {
        assert!(rect_is_empty(&RECT {
            left: 10,
            top: 10,
            right: 10,
            bottom: 20
        }));
        assert!(rect_is_empty(&RECT {
            left: 10,
            top: 10,
            right: 20,
            bottom: 10
        }));
        assert!(!rect_is_empty(&RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100
        }));
    }

    #[test]
    fn executable_protection_covers_all_execute_variants() {
        assert!(is_executable_protection(PAGE_EXECUTE));
        assert!(is_executable_protection(PAGE_EXECUTE_READ));
        assert!(is_executable_protection(PAGE_EXECUTE_READWRITE));
        assert!(is_executable_protection(PAGE_EXECUTE_WRITECOPY));
        assert!(!is_executable_protection(
            windows::Win32::System::Memory::PAGE_READWRITE
        ));
        assert!(!is_executable_protection(
            windows::Win32::System::Memory::PAGE_READONLY
        ));
        assert!(!is_executable_protection(
            windows::Win32::System::Memory::PAGE_NOACCESS
        ));
    }

    #[test]
    fn pe_header_detection_accepts_valid_mz_pe() {
        let mut bytes = vec![0u8; 0x200];
        // MZ signature.
        bytes[0] = 0x4D;
        bytes[1] = 0x5A;
        // e_lfanew at 0x3C → 0x80.
        bytes[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        // PE\0\0 at 0x80.
        bytes[0x80] = 0x50;
        bytes[0x81] = 0x45;
        assert!(bytes_have_pe_header(&bytes));
    }

    #[test]
    fn pe_header_detection_rejects_non_mz() {
        let mut bytes = vec![0u8; 0x200];
        bytes[0] = 0x00;
        bytes[1] = 0x00;
        assert!(!bytes_have_pe_header(&bytes));
        // MZ but no PE signature at e_lfanew.
        bytes[0] = 0x4D;
        bytes[1] = 0x5A;
        assert!(!bytes_have_pe_header(&bytes));
        // e_lfanew pointing outside the buffer.
        bytes[0x3C..0x40].copy_from_slice(&0xFFFFu32.to_le_bytes());
        assert!(!bytes_have_pe_header(&bytes));
        // Too short to hold e_lfanew.
        assert!(!bytes_have_pe_header(&bytes[..0x20]));
    }

    #[test]
    fn debugger_info_any_detected_reflects_all_signals() {
        assert!(!DebuggerInfo::default().any_detected());
        assert!(
            DebuggerInfo {
                check_remote_present: Some(true),
                ..Default::default()
            }
            .any_detected()
        );
        // debug_flags 0 = being debugged; 1 = NOT being debugged.
        assert!(
            DebuggerInfo {
                debug_flags: Some(0),
                ..Default::default()
            }
            .any_detected()
        );
        assert!(
            !DebuggerInfo {
                debug_flags: Some(1),
                ..Default::default()
            }
            .any_detected()
        );
        assert!(
            DebuggerInfo {
                peb_nt_global_flag: Some(0x70),
                ..Default::default()
            }
            .any_detected()
        );
        assert!(
            !DebuggerInfo {
                peb_nt_global_flag: Some(0),
                ..Default::default()
            }
            .any_detected()
        );
        assert!(
            DebuggerInfo {
                hardware_breakpoint_threads: vec![42],
                ..Default::default()
            }
            .any_detected()
        );
        // All-None (access denied) is not "detected".
        assert!(
            !DebuggerInfo {
                error: Some("access denied".into()),
                ..Default::default()
            }
            .any_detected()
        );
    }
}
