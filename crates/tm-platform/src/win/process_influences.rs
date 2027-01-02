//! External influence detection: module provenance classification, registry
//! and OS hooks, debugger, overlay windows, thread starts and executable
//! memory outside of modules. Used by Process Properties.
//!
//! Classification is purely path- and signature-based; it never opens the
//! target process. Signature verification goes through
//! [`super::authenticode::verify_file_signature`], which caches per
//! path+mtime process-wide, so classifying a module list costs one cached
//! lookup per distinct module path.
//!
//! The checks that open the target use scoped `SeDebugPrivilege`. Every check
//! returns an error, or says what it left out, when Windows refuses it: "no
//! finding" must only ever mean that it looked.

use std::path::{Component, Path, PathBuf};

use tm_core::TmError;
use tm_core::model::{
    AppCompatLayerInfo, AppInitConfig, DebuggerInfo, HardwareBreakpoints, IfeoEntry,
    InfluenceReason, MemoryScan, ModuleProvenance, OverlayWindowInfo, SilentProcessExitInfo,
    ThreadStartIssue, UnbackedRegionInfo, UnlistedImageInfo,
};

use super::authenticode::SignatureStatus;
use super::influence_probes::{is_windows_program, process_path};
use super::process_ops::{acquire_debug_privilege, open_process_verified};
use super::win32::file::{dos_devices, long_path};
use super::win32::memory;
use super::win32::registry::{self, CURRENT_USER, Key, LOCAL_MACHINE, Type, Value};
use super::win32::{RawWin32, api, handle, info, window};
use crate::actions::{ProcessModule, ProcessThread};
use windows::Wdk::System::Threading::{
    ProcessBasicInformation, ProcessDebugFlags, ProcessDebugObjectHandle, ProcessDebugPort,
    ProcessWow64Information,
};
use windows::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND, HANDLE, RECT, STATUS_PORT_NOT_SET,
};
use windows::Win32::Graphics::Dwm::DWMWA_CLOAKED;
use windows::Win32::System::Diagnostics::Debug::CheckRemoteDebuggerPresent;
#[cfg(target_arch = "x86_64")]
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64, GetThreadContext,
};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_PROTECTION_FLAGS,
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

pub(super) fn registry_error(error: &windows::core::Error) -> TmError {
    TmError::platform("registry", error.message())
}

/// The key or value does not exist, which is an answer and not a failure.
pub(super) fn registry_missing(error: &windows::core::Error) -> bool {
    registry::is_missing(error) || error.code() == ERROR_PATH_NOT_FOUND.to_hresult()
}

/// A value, `None` when it does not exist, an error when it cannot be read.
fn read_value(root: &Key, path: &str, name: &str) -> Result<Option<Value>, TmError> {
    match root.open(path).and_then(|key| key.get_value(name)) {
        Ok(value) => Ok(Some(value)),
        Err(error) if registry_missing(&error) => Ok(None),
        Err(error) => Err(registry_error(&error)),
    }
}

fn read_text(root: &Key, path: &str, name: &str) -> Result<Option<String>, TmError> {
    Ok(read_value(root, path, name)?
        .filter(|value| matches!(value.ty(), Type::String | Type::ExpandString))
        .map(|value| registry::decode(&value))
        .filter(|text| !text.is_empty()))
}

/// A number stored as REG_DWORD, or as text the way `gflags` and hand-written
/// .reg files store GlobalFlag (`0x200`).
fn read_number(root: &Key, path: &str, name: &str) -> Result<Option<u32>, TmError> {
    Ok(
        read_value(root, path, name)?.and_then(|value| match value.ty() {
            Type::U32 => Some(u32::from_le_bytes((*value).try_into().ok()?)),
            Type::String => {
                let text = registry::decode(&value);
                let text = text.trim();
                match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => text.parse().ok(),
                }
            }
            _ => None,
        }),
    )
}

fn secure_boot_enabled() -> bool {
    registry::dword(
        LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\SecureBoot\State",
        "UEFISecureBootEnabled",
    ) == Some(1)
}

/// The AppInit_DLLs that load into GUI processes, from both registry views.
/// Empty when the mechanism is switched off, unreadable or disabled by Secure
/// Boot. [`read_appinit_config`] tells these apart.
pub fn read_appinit_dlls() -> Vec<String> {
    let mut dlls: Vec<String> = Vec::new();
    for wow64 in [false, true] {
        let config = read_appinit_config(wow64).unwrap_or_default();
        if config.disabled_by_secure_boot {
            continue;
        }
        for dll in config.dlls {
            if !dlls.iter().any(|known| known.eq_ignore_ascii_case(&dll)) {
                dlls.push(dll);
            }
        }
    }
    dlls
}

/// The AppInit_DLLs configuration for processes of one bitness. The list is
/// empty unless the gate value `LoadAppInit_DLLs` is 1.
///
/// The value is a single REG_SZ holding the DLL paths separated by commas
/// and/or whitespace, not a REG_MULTI_SZ.
pub fn read_appinit_config(wow64: bool) -> Result<AppInitConfig, TmError> {
    let key = if wow64 {
        APPINIT_KEY_WOW64
    } else {
        APPINIT_KEY
    };
    if read_number(LOCAL_MACHINE, key, APPINIT_GATE_VALUE)? != Some(1) {
        return Ok(AppInitConfig::default());
    }
    let dlls = read_text(LOCAL_MACHINE, key, APPINIT_VALUE)?
        .map(|value| split_appinit_dlls(&value))
        .unwrap_or_default();
    Ok(AppInitConfig {
        dlls,
        disabled_by_secure_boot: secure_boot_enabled(),
    })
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

/// Read the IFEO entry that Windows applies to one executable.
///
/// With `UseFilter` set, a subkey whose `FilterFullPath` names the executable
/// takes the place of the values in the key itself. `None` when the name is not
/// a plain file name or nothing tracked is set.
pub fn read_ifeo_entry(
    exe_name: &str,
    exe_path: Option<&str>,
) -> Result<Option<IfeoEntry>, TmError> {
    // The name is interpolated into a registry path: a path separator
    // would escape the IFEO root and read a different key.
    if exe_name.is_empty() || exe_name.contains(['\\', '/']) {
        return Ok(None);
    }
    read_ifeo_at(LOCAL_MACHINE, IFEO_ROOT, exe_name, exe_path)
}

fn read_ifeo_at(
    root: &Key,
    ifeo: &str,
    exe_name: &str,
    exe_path: Option<&str>,
) -> Result<Option<IfeoEntry>, TmError> {
    let base = format!("{ifeo}\\{exe_name}");
    let key = match root.open(&base) {
        Ok(key) => key,
        Err(error) if registry_missing(&error) => return Ok(None),
        Err(error) => return Err(registry_error(&error)),
    };
    let mut path = base.clone();
    let mut filter_path = None;
    if read_number(root, &base, "UseFilter")?.is_some_and(|filter| filter != 0)
        && let Some(exe_path) = exe_path
    {
        for name in key.keys().map_err(|error| registry_error(&error))? {
            let filtered = format!("{base}\\{name}");
            if let Some(filter) = read_text(root, &filtered, "FilterFullPath")?
                && paths_equivalent(
                    &normalize_path(Path::new(&filter)),
                    &normalize_path(Path::new(exe_path)),
                )
            {
                path = filtered;
                filter_path = Some(filter);
                break;
            }
        }
    }
    let entry = IfeoEntry {
        exe_name: exe_name.to_string(),
        filter_path,
        debugger: read_text(root, &path, "Debugger")?,
        global_flag: read_number(root, &path, "GlobalFlag")?.filter(|flags| *flags != 0),
        verifier_dlls: read_text(root, &path, "VerifierDlls")?,
        mitigation_options: read_value(root, &path, "MitigationOptions")?
            .and_then(|value| format_mitigation_options(&value)),
    };
    Ok((entry.debugger.is_some()
        || entry.global_flag.is_some()
        || entry.verifier_dlls.is_some()
        || entry.mitigation_options.is_some())
    .then_some(entry))
}

/// MitigationOptions is a bit mask: a REG_QWORD, or REG_BINARY of 8 to 24
/// bytes since Windows outgrew 64 bits. Shown as hexadecimal words, the lowest
/// first; `None` when no bit is set.
fn format_mitigation_options(bytes: &[u8]) -> Option<String> {
    bytes.iter().any(|byte| *byte != 0).then(|| {
        bytes
            .chunks(8)
            .map(|chunk| {
                let mut word = [0u8; 8];
                word[..chunk.len()].copy_from_slice(chunk);
                format!("{:#x}", u64::from_le_bytes(word))
            })
            .collect::<Vec<_>>()
            .join(" ")
    })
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
pub(super) fn is_under_system_root(path: &Path) -> bool {
    let Ok(root) = std::env::var("SystemRoot") else {
        return false;
    };
    path_starts_with_ignore_case(path, Path::new(&root))
}

/// Folder names builds put their binaries in, below the application's folder.
const BINARY_DIRS: &[&str] = &[
    "bin", "bin32", "bin64", "binaries", "win32", "win64", "x86", "x64", "x86_64", "amd64",
    "arm64", "release", "retail", "shipping",
];

/// Folders that hold many applications and never are one.
const SHARED_DIRS: &[&str] = &[
    "program files",
    "program files (x86)",
    "programdata",
    "windows",
    "users",
    "appdata",
    "local",
    "locallow",
    "roaming",
    "programs",
    "temp",
    "downloads",
    "desktop",
    "documents",
    "common",
    "games",
    "steamapps",
    "epic games",
];

/// The folder an application is installed in. An executable often lies in
/// `bin\x64` with its DLLs in sibling folders, so binary folders are climbed out
/// of, but never up to a drive or a folder that other applications share.
fn application_root(exe_path: &Path) -> Option<PathBuf> {
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
    };
    let mut root = exe_path.parent()?.to_path_buf();
    if root.as_os_str().is_empty() {
        return None;
    }
    while let Some(dir) = name(&root)
        && BINARY_DIRS.contains(&dir.as_str())
        && let Some(parent) = root.parent()
        && let Some(parent_name) = name(parent)
        && !SHARED_DIRS.contains(&parent_name.as_str())
        // `C:\Users\<name>` belongs to everything the user keeps there.
        && !parent
            .parent()
            .and_then(name)
            .is_some_and(|above| above == "users")
    {
        root = parent.to_path_buf();
    }
    Some(root)
}

/// Whether `path` belongs to the application of `exe_path`.
fn is_under_directory(path: &Path, exe_path: &Path) -> bool {
    let Some(root) = application_root(exe_path) else {
        return false;
    };
    if path_starts_with_ignore_case(path, &root) {
        return true;
    }
    // Unreal Engine: `<game>\<project>\Binaries\Win64\x.exe` loads third-party
    // DLLs from `<game>\Engine\Binaries`.
    let unreal = exe_path
        .components()
        .rev()
        .nth(2)
        .is_some_and(|dir| dir.as_os_str().eq_ignore_ascii_case("Binaries"));
    unreal
        && root.parent().is_some_and(|game| {
            path_starts_with_ignore_case(path, &game.join("Engine").join("Binaries"))
        })
}

/// The package folder (`<name>_<version>_...`) of a path below WindowsApps.
/// Only the installer service may write there.
fn package_folder(path: &Path) -> Option<String> {
    let mut components = path.components().filter_map(|component| match component {
        Component::Normal(name) => Some(name.to_string_lossy().to_ascii_lowercase()),
        _ => None,
    });
    (components.next()? == "program files" && components.next()? == "windowsapps")
        .then(|| components.next())
        .flatten()
}

/// Whether `path` is a .NET Framework native image. These are generated on
/// this PC, so they never carry a signature, in a folder below the Windows
/// directory that takes administrator rights to write to.
fn is_native_image(path: &Path) -> bool {
    is_under_system_root(path)
        && path
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("\\assembly\\nativeimages_")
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
    // A program in the Windows directory does not own its neighbours there.
    let under_app_dir = !under_system_root
        && (is_under_directory(module_path, proc_path)
            || package_folder(module_path)
                .is_some_and(|package| package_folder(proc_path) == Some(package)));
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
            reasons.extend(signature_reason(signature));
            return ModuleProvenance::InjectedOrExternal { reasons };
        }
        return ModuleProvenance::AppOwned;
    }

    // 3. SharedRuntime: common files, driver store, .NET, WinSxS. Only
    //    signed modules earn the shared classification; an unsigned DLL
    //    dropped into Common Files or WinSxS is external. Native images and
    //    Microsoft's framework packages are protected by their folder instead.
    if !ifeo_match
        && !appinit_match
        && (is_native_image(module_path)
            || package_folder(module_path).is_some_and(|package| package.starts_with("microsoft.")))
    {
        return ModuleProvenance::SharedRuntime;
    }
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
    reasons.extend(signature_reason(signature));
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
    // Defender, for one, runs from ProgramData.
    if is_suspicious_path(module_path) && signature != SignatureStatus::Microsoft {
        reasons.push(InfluenceReason::KnownSuspiciousPath);
    }

    ModuleProvenance::InjectedOrExternal { reasons }
}

fn signature_reason(signature: SignatureStatus) -> Option<InfluenceReason> {
    match signature {
        SignatureStatus::Unsigned => Some(InfluenceReason::Unsigned),
        SignatureStatus::Unknown => Some(InfluenceReason::SignatureUnverified),
        SignatureStatus::Microsoft | SignatureStatus::Signed => None,
    }
}

// ----------------------------------------------------------------- debugger

/// PEB field offsets. `NtQueryInformationProcess` hands a 64-bit caller the
/// 64-bit PEB even for a 32-bit process, so there is one layout to read.
const PEB_BEING_DEBUGGED: u64 = 0x002;
const PEB_NT_GLOBAL_FLAG: u64 = 0x0BC;

/// Whether `process` is a 32-bit process on 64-bit Windows.
pub fn is_wow64(pid: u32) -> Option<bool> {
    let process = handle::open_process(th::PROCESS_QUERY_LIMITED_INFORMATION, pid).ok()?;
    info::nt_process::<usize>(process.raw(), ProcessWow64Information).map(|peb| peb != 0)
}

/// Query every sign of a debugger. An error when Windows answers none of the
/// attachment queries; single refused ones stay `None`.
pub fn detect_debugger(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<DebuggerInfo, TmError> {
    let mut result = DebuggerInfo::default();
    let _debug_priv = acquire_debug_privilege();
    // Without the right to read memory the kernel queries still work.
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_INFORMATION | th::PROCESS_VM_READ,
        expected_start_epoch_s,
    )
    .or_else(|_| open_process_verified(pid, th::PROCESS_QUERY_INFORMATION, expected_start_epoch_s))
    .or_else(|_| {
        open_process_verified(
            pid,
            th::PROCESS_QUERY_LIMITED_INFORMATION,
            expected_start_epoch_s,
        )
    })?;
    let handle = process.raw();

    let mut present = BOOL::default();
    // SAFETY: `present` is a live output; the kernel validates the handle.
    result.check_remote_present = unsafe { CheckRemoteDebuggerPresent(handle, &mut present) }
        .ok()
        .map(|()| present.as_bool());
    result.debug_port = info::nt_process::<usize>(handle, ProcessDebugPort).map(|port| port != 0);
    result.debug_object = has_debug_object(handle);
    // 0 means the process is being debugged.
    result.debug_flags = info::nt_process::<u32>(handle, ProcessDebugFlags);
    if !result.attachment_known() {
        return Err(TmError::platform(
            "debugger query",
            "Windows refused every query",
        ));
    }
    if let Some(basic) =
        info::nt_process::<PROCESS_BASIC_INFORMATION>(handle, ProcessBasicInformation)
        && !basic.PebBaseAddress.is_null()
    {
        let peb = basic.PebBaseAddress as usize as u64;
        result.peb_being_debugged =
            memory::read_process_value::<u8>(handle, peb + PEB_BEING_DEBUGGED)
                .map(|value| value != 0);
        result.peb_nt_global_flag = memory::read_process_value(handle, peb + PEB_NT_GLOBAL_FLAG);
    }
    Ok(result)
}

/// Whether the process has a debug object, `None` when the query was refused.
fn has_debug_object(process: HANDLE) -> Option<bool> {
    let mut object = HANDLE::default();
    // SAFETY: the pointer and size describe `object`.
    let status = unsafe {
        windows::Wdk::System::Threading::NtQueryInformationProcess(
            process,
            ProcessDebugObjectHandle,
            (&raw mut object).cast(),
            size_of::<HANDLE>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status == STATUS_PORT_NOT_SET {
        return Some(false);
    }
    if status.is_err() {
        return None;
    }
    if object.is_invalid() {
        return Some(false);
    }
    // SAFETY: a successful query opened this handle for us; it is closed here
    // and nowhere else.
    drop(unsafe { handle::own(object) });
    Some(true)
}

/// Threads with an enabled hardware breakpoint.
pub fn hardware_breakpoints(threads: &[ProcessThread]) -> HardwareBreakpoints {
    let _debug_priv = acquire_debug_privilege();
    let mut result = HardwareBreakpoints::default();
    for thread in threads {
        match thread_has_hardware_breakpoint(thread.tid) {
            Some(true) => result.threads.push(thread.tid),
            Some(false) => {}
            None => result.unreadable += 1,
        }
    }
    result
}

/// Whether a breakpoint is enabled (DR7) on one thread; `None` when its debug
/// registers cannot be read.
#[cfg(target_arch = "x86_64")]
fn thread_has_hardware_breakpoint(tid: u32) -> Option<bool> {
    /// The local and global enable bits of DR0 to DR3.
    const ENABLED: u64 = 0xFF;
    let thread = handle::open_thread(th::THREAD_GET_CONTEXT, tid).ok()?;
    let mut context = CONTEXT {
        ContextFlags: CONTEXT_DEBUG_REGISTERS_AMD64,
        ..Default::default()
    };
    // SAFETY: `context` is a live, aligned output and its flags name the part
    // to fill. The thread keeps running.
    unsafe { GetThreadContext(thread.raw(), &mut context) }.ok()?;
    Some(context.Dr7 & ENABLED != 0)
}

/// ARM64 keeps breakpoints in registers this check does not read.
#[cfg(not(target_arch = "x86_64"))]
fn thread_has_hardware_breakpoint(_tid: u32) -> Option<bool> {
    None
}

// ---------------------------------------------------------- overlay windows

/// Windows of other programs that lie on top of the target's: topmost, and
/// layered or click-through. Catches overlays that inject no DLL. Windows'
/// own programs are left out.
pub fn scan_overlay_windows(target_pid: u32) -> Result<Vec<OverlayWindowInfo>, TmError> {
    use std::ops::ControlFlow;

    let refused = || TmError::platform("EnumWindows", "the window list could not be read");
    let mut target_rects: Vec<RECT> = Vec::new();
    let complete = window::enum_windows(|hwnd| {
        let mut pid = 0u32;
        api::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == target_pid
            && !api::IsIconic(hwnd).as_bool()
            && let Some(rect) = shown_rect(hwnd)
        {
            target_rects.push(rect);
        }
        ControlFlow::Continue(())
    });
    if !complete {
        return Err(refused());
    }
    if target_rects.is_empty() {
        return Ok(Vec::new());
    }

    let self_pid = std::process::id();
    let mut overlays: Vec<OverlayWindowInfo> = Vec::new();
    let complete = window::enum_windows(|hwnd| {
        let mut pid = 0u32;
        api::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == target_pid || pid == 0 || pid == self_pid {
            return ControlFlow::Continue(());
        }
        let style = api::GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_EX_TOPMOST.0 == 0 || style & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) == 0 {
            return ControlFlow::Continue(());
        }
        let Some(rect) = shown_rect(hwnd) else {
            return ControlFlow::Continue(());
        };
        let coverage_pct = target_rects
            .iter()
            .map(|target| coverage(target, &rect))
            .max()
            .unwrap_or(0);
        if !target_rects
            .iter()
            .any(|target| rects_overlap(target, &rect))
        {
            return ControlFlow::Continue(());
        }
        let path = process_path(pid);
        if path.as_deref().is_some_and(is_windows_program) {
            return ControlFlow::Continue(());
        }
        let owner_name = path
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut title = [0u16; 512];
        let length = usize::try_from(api::InternalGetWindowText(hwnd, &mut title))
            .unwrap_or(0)
            .min(title.len());
        overlays.push(OverlayWindowInfo {
            title: String::from_utf16_lossy(&title[..length]),
            owner_pid: pid,
            owner_name,
            click_through: style & WS_EX_TRANSPARENT.0 != 0,
            coverage_pct,
        });
        ControlFlow::Continue(())
    });
    if !complete {
        return Err(refused());
    }
    // The z-order changes with every click; the page should not.
    overlays.sort_by(|a, b| (a.owner_pid, &a.title).cmp(&(b.owner_pid, &b.title)));
    Ok(overlays)
}

/// The rectangle of a window the user can see. A cloaked window is "visible"
/// to Win32 while the compositor leaves it out.
fn shown_rect(hwnd: windows::Win32::Foundation::HWND) -> Option<RECT> {
    if !api::IsWindowVisible(hwnd).as_bool()
        || info::window_attribute::<u32>(hwnd, DWMWA_CLOAKED).is_ok_and(|cloaked| cloaked != 0)
    {
        return None;
    }
    let mut rect = RECT::default();
    api::GetWindowRect(hwnd, &mut rect).ok()?;
    (!rect_is_empty(&rect)).then_some(rect)
}

/// How much of `target` lies under `over`, in percent.
fn coverage(target: &RECT, over: &RECT) -> u8 {
    let span = |from: i32, to: i32| (i64::from(to) - i64::from(from)).max(0);
    let covered = span(target.left.max(over.left), target.right.min(over.right))
        * span(target.top.max(over.top), target.bottom.min(over.bottom));
    let whole = span(target.left, target.right) * span(target.top, target.bottom);
    if whole == 0 {
        return 0;
    }
    u8::try_from(covered * 100 / whole).unwrap_or(100)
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

/// Walk the address space of the target for code that no loaded module
/// accounts for:
///
/// * private or mapped executable memory: shellcode, a manually mapped DLL, or
///   simply the output of a just-in-time compiler;
/// * the same inside the range of a module: its image was replaced;
/// * executable images that the module list does not have: a DLL that was
///   unlinked from it, or mapped behind the loader's back.
pub fn scan_unbacked_memory(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    modules: &[ProcessModule],
) -> Result<MemoryScan, TmError> {
    /// So that a hostile address space cannot keep the scan busy.
    /// As JSON they also have to fit into one answer of the core service.
    const MAX_FINDINGS: usize = 2048;
    let _debug_priv = acquire_debug_privilege();
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_INFORMATION | th::PROCESS_VM_READ,
        expected_start_epoch_s,
    )?;
    let handle = process.raw();
    let module_at = |base: u64, end: u64| {
        modules.iter().find(|module| {
            base < module.base_address.saturating_add(module.size_bytes)
                && end > module.base_address
        })
    };

    let mut scan = MemoryScan::default();
    let mut images: Vec<u64> = Vec::new();
    let mut address: usize = 0;
    loop {
        if scan.regions.len() + images.len() >= MAX_FINDINGS {
            scan.truncated = true;
            break;
        }
        let region = match memory::region(handle, address) {
            Ok(region) => region,
            // The documented end of the address space.
            Err(error) if address != 0 && error.code() == ERROR_INVALID_PARAMETER.to_hresult() => {
                break;
            }
            Err(error) => return Err(TmError::platform("VirtualQueryEx", error.message())),
        };
        let base = region.BaseAddress as usize;
        let Some(next) = base
            .checked_add(region.RegionSize)
            .filter(|next| *next > address)
        else {
            break;
        };
        address = next;
        if region.State != MEM_COMMIT || !is_executable_protection(region.Protect) {
            continue;
        }
        let module = module_at(base as u64, next as u64);
        if region.Type == MEM_IMAGE {
            // Windows maps a few pages behind the size in the header, so the
            // base decides and not the range.
            let image = region.AllocationBase as usize as u64;
            let listed = module_at(image, image.saturating_add(1)).is_some();
            if !listed && !images.contains(&image) {
                images.push(image);
            }
        } else if region.Type == MEM_PRIVATE || region.Type == MEM_MAPPED {
            scan.regions.push(UnbackedRegionInfo {
                base_address: base as u64,
                size_bytes: region.RegionSize as u64,
                writable: region.Protect.0 & (PAGE_EXECUTE_READWRITE.0 | PAGE_EXECUTE_WRITECOPY.0)
                    != 0,
                is_mapped: region.Type == MEM_MAPPED,
                has_pe_header: region_has_pe_header(handle, base as u64, region.RegionSize),
                inside_module: module.map(|module| module.name.clone()),
            });
        }
    }
    let devices = if images.is_empty() {
        Vec::new()
    } else {
        dos_devices()
    };
    scan.unlisted_images = images
        .into_iter()
        .map(|base_address| UnlistedImageInfo {
            base_address,
            path: memory::mapped_file_of(handle, base_address as usize)
                .map(|path| drive_path(&path, &devices)),
        })
        .collect();
    Ok(scan)
}

/// `\Device\HarddiskVolume3\x` as `C:\x`, unchanged when no drive matches.
fn drive_path(path: &str, devices: &[(String, String)]) -> String {
    devices
        .iter()
        .find_map(|(device, drive)| {
            let rest = path.strip_prefix(device.as_str())?;
            rest.starts_with('\\').then(|| format!("{drive}{rest}"))
        })
        .unwrap_or_else(|| path.to_string())
}

/// Whether the region at `base` starts with the headers of a PE file.
fn region_has_pe_header(process: HANDLE, base: u64, region_size: usize) -> bool {
    let mut buffer = vec![0u8; region_size.min(memory::PAGE_SIZE)];
    let read = memory::read_process(process, base, &mut buffer);
    bytes_have_pe_header(&buffer[..read])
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
    pe_offset
        .checked_add(4)
        .and_then(|end| bytes.get(pe_offset..end))
        == Some(b"PE\0\0".as_slice())
}

// ----------------------------------------------------------- registry checks

/// The AppCertDlls key: DLLs listed here load into every process that calls
/// CreateProcess/WinExec. A classic stealth-injection persistence vector.
const APPCERT_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\AppCertDlls";

/// Read all AppCertDlls entries. Value names are decimal indices ("0", "1",
/// ...); the value data is the DLL path. Entries are returned sorted by
/// their numeric index so the report order is stable.
pub fn read_appcert_dlls() -> Result<Vec<String>, TmError> {
    let mut dlls: Vec<String> = Vec::new();
    let key = match LOCAL_MACHINE.open(APPCERT_KEY) {
        Ok(key) => key,
        Err(error) if registry_missing(&error) => return Ok(dlls),
        Err(error) => return Err(registry_error(&error)),
    };
    let values = key.values().map_err(|error| registry_error(&error))?;
    let mut entries: Vec<(u32, String)> = Vec::new();
    for (name, value) in values {
        if !matches!(value.ty(), Type::String | Type::ExpandString) {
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
    Ok(dlls)
}

/// The SilentProcessExit root, in both registry views.
const SILENT_EXIT_ROOT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\SilentProcessExit";
const SILENT_EXIT_ROOT_WOW64: &str =
    r"SOFTWARE\WOW6432Node\Microsoft\Windows NT\CurrentVersion\SilentProcessExit";

/// Read the SilentProcessExit entry for one executable name.
pub fn read_silent_process_exit(exe_name: &str) -> Result<Option<SilentProcessExitInfo>, TmError> {
    // Same injection-safety rule as the IFEO reader: a path separator would
    // escape the SilentProcessExit root.
    if exe_name.is_empty() || exe_name.contains(['\\', '/']) {
        return Ok(None);
    }
    for root in [SILENT_EXIT_ROOT, SILENT_EXIT_ROOT_WOW64] {
        let path = format!("{root}\\{exe_name}");
        let info = SilentProcessExitInfo {
            exe_name: exe_name.to_string(),
            reporting_mode: read_number(LOCAL_MACHINE, &path, "ReportingMode")?,
            monitor_process: read_text(LOCAL_MACHINE, &path, "MonitorProcess")?,
            local_dump_folder: read_text(LOCAL_MACHINE, &path, "LocalDumpFolder")?,
            dump_type: read_number(LOCAL_MACHINE, &path, "DumpType")?,
        };
        if info.reporting_mode.is_some()
            || info.monitor_process.is_some()
            || info.local_dump_folder.is_some()
            || info.dump_type.is_some()
        {
            return Ok(Some(info));
        }
    }
    Ok(None)
}

/// The AppCompatFlags Layers key path, identical in both hives.
const APPCOMPAT_LAYERS_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";

/// Read the AppCompatFlags Layers entries for one executable path. The value
/// name is the full exe path; the value data is the space-separated shim
/// flags (e.g. `RUNASADMIN WIN8RTM HIGHDPIAWARE`). Both HKLM and HKCU views
/// are read.
pub fn read_appcompat_layers(exe_path: &str) -> Result<Vec<AppCompatLayerInfo>, TmError> {
    let mut layers = Vec::new();
    for (root, per_user) in [(LOCAL_MACHINE, false), (CURRENT_USER, true)] {
        if let Some(flags) = read_text(root, APPCOMPAT_LAYERS_KEY, exe_path)? {
            layers.push(AppCompatLayerInfo {
                exe_path: exe_path.to_string(),
                flags,
                per_user,
            });
        }
    }
    Ok(layers)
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
        assert!(ModuleProvenance::InjectedOrExternal { reasons: vec![] }.is_external());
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
        for name in [r"sub\key", "sub/key", r"..\..\Evil", ""] {
            assert!(matches!(read_ifeo_entry(name, None), Ok(None)));
        }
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
    fn debugger_signals_separate_attachment_from_traces() {
        let nothing = DebuggerInfo::default();
        assert!(!nothing.attached() && !nothing.traces());
        assert!(!nothing.attachment_known(), "refused is not clean");
        // debug_flags 0 = being debugged; 1 = not.
        for (flags, attached) in [(0, true), (1, false)] {
            let info = DebuggerInfo {
                debug_flags: Some(flags),
                ..Default::default()
            };
            assert!(info.attachment_known());
            assert_eq!(info.attached(), attached);
        }
        for (flags, traces) in [(0x70, true), (0x100, false)] {
            let info = DebuggerInfo {
                peb_nt_global_flag: Some(flags),
                ..Default::default()
            };
            assert!(!info.attached());
            assert_eq!(info.traces(), traces);
        }
    }

    /// Regression: the debug object of a debugged process was opened on every
    /// refresh and never closed, and the PEB of a 32-bit process was read at
    /// the 32-bit offset although it is the 64-bit one.
    #[test]
    fn a_debugged_child_is_detected_without_leaking_handles() {
        use std::os::windows::process::CommandExt;
        use windows::Win32::Foundation::DBG_CONTINUE;
        use windows::Win32::System::Diagnostics::Debug::{
            ContinueDebugEvent, DEBUG_EVENT, WaitForDebugEvent,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        const DEBUG_ONLY_THIS_PROCESS: u32 = 0x2;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var("SystemRoot").expect("SystemRoot");
        for shell in [r"System32\cmd.exe", r"SysWOW64\cmd.exe"] {
            let shell = Path::new(&root).join(shell);
            if !shell.exists() {
                continue;
            }
            let spawn = |flags: u32| {
                std::process::Command::new(&shell)
                    .args(["/d", "/c", "pause"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW | flags)
                    .spawn()
                    .expect("spawn child")
            };
            let (mut debugged, mut plain) = (spawn(DEBUG_ONLY_THIS_PROCESS), spawn(0));
            // The loader sets the heap flags, so let it run.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let info = loop {
                let info = detect_debugger(debugged.id(), None);
                if info.as_ref().is_ok_and(|info| {
                    info.peb_nt_global_flag
                        .is_some_and(|flags| flags & 0x70 != 0)
                }) || std::time::Instant::now() >= deadline
                {
                    break info;
                }
                let mut event = DEBUG_EVENT::default();
                // SAFETY: `event` is a live output, and the event it names is
                // continued on the thread that waited for it.
                unsafe {
                    if WaitForDebugEvent(&mut event, 1000).is_ok() {
                        let _ =
                            ContinueDebugEvent(event.dwProcessId, event.dwThreadId, DBG_CONTINUE);
                    }
                }
            };
            let clean = detect_debugger(plain.id(), None);
            let handles = || {
                let mut count = 0u32;
                // SAFETY: the pseudo handle is always valid and `count` is live.
                unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.expect("count");
                count
            };
            let before = handles();
            for _ in 0..200 {
                let _ = detect_debugger(debugged.id(), None);
            }
            let after = handles();
            for child in [&mut debugged, &mut plain] {
                let _ = child.kill();
            }
            let _ = plain.wait();
            let info = info.expect("own child");
            assert!(info.attached() && info.traces(), "{info:?}");
            assert_eq!(info.debug_object, Some(true));
            assert!(
                info.peb_nt_global_flag
                    .is_some_and(|flags| flags & 0x70 != 0),
                "{}: {info:?}",
                shell.display()
            );
            let clean = clean.expect("own child");
            assert!(!clean.attached() && !clean.traces(), "{clean:?}");
            // Other tests open handles at the same time, but not hundreds.
            assert!(after < before + 150, "{before} -> {after} handles");
        }
    }

    fn external(proc: &str, module: &str, signature: SignatureStatus) -> bool {
        classify_module(&p(proc), &p(module), signature, 1, &[], &[]).is_external()
    }

    /// Regression: an executable in `bin\x64` made the DLLs in the folders
    /// next to it look injected.
    #[test]
    fn dlls_in_sibling_folders_of_the_application_are_its_own() {
        let unsigned = SignatureStatus::Unsigned;
        let game = r"D:\Steam\steamapps\common\Game\bin\x64\game.exe";
        assert!(!external(
            game,
            r"D:\Steam\steamapps\common\Game\plugins\a.dll",
            unsigned
        ));
        assert!(external(
            game,
            r"D:\Steam\steamapps\common\Other\a.dll",
            unsigned
        ));
        let unreal = r"D:\Games\Shooter\Shooter\Binaries\Win64\Shooter.exe";
        assert!(!external(
            unreal,
            r"D:\Games\Shooter\Shooter\Plugins\a.dll",
            unsigned
        ));
        assert!(!external(
            unreal,
            r"D:\Games\Shooter\Engine\Binaries\ThirdParty\a.dll",
            unsigned
        ));
        assert!(external(unreal, r"D:\Games\Shooter\Mods\a.dll", unsigned));
    }

    #[test]
    fn the_application_folder_never_grows_into_a_shared_one() {
        for (exe, root) in [
            (r"C:\bin\a.exe", r"C:\bin"),
            (r"C:\Program Files\bin\a.exe", r"C:\Program Files\bin"),
            (r"C:\Users\Bob\bin\a.exe", r"C:\Users\Bob\bin"),
            (r"C:\Apps\Tool\bin\Release\a.exe", r"C:\Apps\Tool"),
            (r"C:\Apps\Tool\a.exe", r"C:\Apps\Tool"),
        ] {
            assert_eq!(application_root(&p(exe)), Some(p(root)), "{exe}");
        }
        assert_eq!(application_root(&p("")), None);
    }

    #[test]
    fn protected_folders_vouch_for_files_without_a_signature() {
        let app = r"C:\Apps\App\app.exe";
        let unsigned = SignatureStatus::Unsigned;
        assert!(!external(
            app,
            r"C:\Windows\assembly\NativeImages_v4.0.30319_64\System\ab\System.ni.dll",
            unsigned
        ));
        assert!(external(
            app,
            r"D:\x\assembly\NativeImages_v4.0.30319_64\System.ni.dll",
            unsigned
        ));
        let packages = r"C:\Program Files\WindowsApps";
        let runtime = format!(r"{packages}\Microsoft.VCLibs.140.00_14_x64__8wek\vcruntime140.dll");
        assert!(!external(app, &runtime, unsigned));
        let exe = format!(r"{packages}\Vendor.App_1_x64__abc\app\app.exe");
        let own = format!(r"{packages}\Vendor.App_1_x64__abc\lib\a.dll");
        let foreign = format!(r"{packages}\Other.App_1_x64__abc\a.dll");
        assert!(!external(&exe, &own, unsigned));
        assert!(external(&exe, &foreign, unsigned));
    }

    /// An unsigned DLL beside a Windows program (rundll32, notepad) is not
    /// that program's own.
    #[test]
    fn windows_programs_do_not_own_foreign_dlls_in_system32() {
        let exe = r"C:\Windows\System32\rundll32.exe";
        let dll = r"C:\Windows\System32\planted.dll";
        assert!(external(exe, dll, SignatureStatus::Unsigned));
        assert!(!external(exe, dll, SignatureStatus::Microsoft));
    }

    #[test]
    fn an_unchecked_signature_is_not_called_unsigned() {
        let result = classify_module(
            &p(r"C:\Apps\App\app.exe"),
            &p(r"D:\x\a.dll"),
            SignatureStatus::Unknown,
            1,
            &[],
            &[],
        );
        assert!(
            result
                .reasons()
                .contains(&InfluenceReason::SignatureUnverified)
        );
        assert!(!result.reasons().contains(&InfluenceReason::Unsigned));
    }

    #[test]
    fn mitigation_options_of_every_size_are_shown() {
        assert_eq!(format_mitigation_options(&[0; 8]), None);
        assert_eq!(
            format_mitigation_options(&0x100u64.to_le_bytes()).as_deref(),
            Some("0x100")
        );
        let mut wide = [0u8; 24];
        wide[1] = 1;
        wide[16] = 2;
        assert_eq!(
            format_mitigation_options(&wide).as_deref(),
            Some("0x100 0x0 0x2")
        );
    }

    #[test]
    fn ifeo_reads_filters_text_flags_and_binary_options() {
        if crate::in_agent_sandbox() {
            eprintln!("skipping: requires registry/token access denied by agent sandbox");
            return;
        }
        let root = format!(r"Software\TaskManTest-ifeo-{}", std::process::id());
        let result = (|| -> windows::core::Result<_> {
            let create = |path: &str| {
                CURRENT_USER
                    .options()
                    .read()
                    .write()
                    .create()
                    .volatile()
                    .open(path)
            };
            create(&root)?;
            let key = create(&format!(r"{root}\app.exe"))?;
            key.set_string("GlobalFlag", "0x200")?;
            key.set_bytes(
                "MitigationOptions",
                Type::Bytes,
                &[0, 1, 0, 0, 0, 0, 0, 0, 2],
            )?;
            key.set_u32("UseFilter", 1)?;
            let filter = create(&format!(r"{root}\app.exe\0"))?;
            filter.set_string("FilterFullPath", r"Z:\one\app.exe")?;
            filter.set_string("Debugger", r"Z:\dbg.exe")?;
            Ok(())
        })();
        let read = |path: &str| read_ifeo_at(CURRENT_USER, &root, "app.exe", Some(path));
        let (filtered, general) = (read(r"z:\ONE\app.exe"), read(r"Z:\two\app.exe"));
        let missing = read_ifeo_at(CURRENT_USER, &root, "other.exe", None);
        let _ = CURRENT_USER.remove_tree(&root);
        result.expect("registry access");
        let filtered = filtered.expect("readable").expect("an entry");
        assert_eq!(filtered.debugger.as_deref(), Some(r"Z:\dbg.exe"));
        assert_eq!(filtered.filter_path.as_deref(), Some(r"Z:\one\app.exe"));
        assert_eq!(filtered.global_flag, None);
        let general = general.expect("readable").expect("an entry");
        assert_eq!(general.debugger, None);
        assert_eq!(general.global_flag, Some(0x200));
        assert_eq!(general.mitigation_options.as_deref(), Some("0x100 0x2"));
        assert!(matches!(missing, Ok(None)));
    }

    #[test]
    fn coverage_is_a_share_of_the_target() {
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let target = rect(0, 0, 100, 100);
        assert_eq!(coverage(&target, &rect(-50, -50, 500, 500)), 100);
        assert_eq!(coverage(&target, &rect(50, 0, 100, 100)), 50);
        assert_eq!(coverage(&target, &rect(200, 0, 300, 100)), 0);
    }

    #[test]
    fn device_paths_become_drive_paths() {
        let devices = [(r"\Device\HarddiskVolume1".to_string(), "C:".to_string())];
        assert_eq!(drive_path(r"\Device\HarddiskVolume1\a", &devices), r"C:\a");
        let other = r"\Device\HarddiskVolume10\a";
        assert_eq!(drive_path(other, &devices), other);
    }

    /// Executable memory of this process is found, and an unopenable process
    /// is an error, not an empty list.
    #[test]
    fn the_memory_scan_finds_private_code_and_reports_refusal() {
        use windows::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree};
        let pid = std::process::id();
        let modules = super::super::process_ops::list_process_modules(pid, None).expect("modules");
        // SAFETY: a fresh private allocation, released below.
        let code = unsafe {
            VirtualAlloc(
                None,
                0x1000,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_EXECUTE_READWRITE,
            )
        };
        assert!(!code.is_null());
        let scan = scan_unbacked_memory(pid, None, &modules);
        // SAFETY: allocated above and used by nobody.
        unsafe { VirtualFree(code, 0, MEM_RELEASE) }.expect("release");
        let scan = scan.expect("own process");
        let found = scan
            .regions
            .iter()
            .find(|region| region.base_address == code as usize as u64)
            .expect("the allocation is reported");
        assert!(found.writable && !found.is_mapped && !found.has_pe_header);
        assert_eq!(found.inside_module, None);
        // Windows maps images a little larger than the module list says.
        for image in &scan.unlisted_images {
            assert!(
                !modules
                    .iter()
                    .any(|module| module.base_address == image.base_address),
                "{image:?} is in the module list"
            );
        }
        assert!(scan_unbacked_memory(0, None, &modules).is_err());
        assert!(detect_debugger(0, None).is_err());
    }
}
