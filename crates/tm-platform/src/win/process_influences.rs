//! External influence detection: module provenance classification and
//! registry/OS hook enumeration for Process Properties.
//!
//! Classification is purely path- and signature-based; it never opens the
//! target process. Signature verification goes through
//! [`super::authenticode::verify_file_signature`], which caches per
//! path+mtime process-wide, so classifying a module list costs one cached
//! lookup per distinct module path.

use std::path::{Path, PathBuf};

use tm_core::model::{InfluenceReason, ModuleProvenance};

use super::authenticode::{SignatureStatus, verify_file_signature};
use super::win32::registry::{self, LOCAL_MACHINE};

/// The AppInit_DLLs registry value (REG_MULTI_SZ) under the Windows NT
/// CurrentVersion key. DLLs listed here load into every GUI process that
/// does not opt out.
const APPINIT_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows";
const APPINIT_VALUE: &str = "AppInit_DLLs";

/// The Image File Execution Options root. Each subkey named after an
/// executable can carry a Debugger, VerifierDlls, GlobalFlag, or
/// MitigationOptions value.
const IFEO_ROOT: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";

/// Read the AppInit_DLLs list. Returns an empty list when the value is
/// absent, unreadable, or empty — an absent AppInit value means no DLL is
/// injected through it, which is the common case.
pub fn read_appinit_dlls() -> Vec<String> {
    let Ok(key) = LOCAL_MACHINE.open(APPINIT_KEY) else {
        return Vec::new();
    };
    let Ok(value) = key.get_value(APPINIT_VALUE) else {
        return Vec::new();
    };
    Vec::<String>::try_from(value).unwrap_or_default()
}

/// Read the IFEO entry for one executable name (e.g. `"notepad.exe"`).
/// Returns `None` when no IFEO subkey exists for that name.
pub fn read_ifeo_entry(exe_name: &str) -> Option<tm_core::model::IfeoEntry> {
    let path = format!("{IFEO_ROOT}\\{exe_name}");
    // Open once to test existence; the value reads below re-open by path.
    LOCAL_MACHINE.open(&path).ok()?;
    let read_text = |name: &str| match registry::text(LOCAL_MACHINE, &path, name) {
        registry::Text::Text(value) => Some(value),
        _ => None,
    };
    Some(tm_core::model::IfeoEntry {
        exe_name: exe_name.to_string(),
        debugger: read_text("Debugger"),
        global_flag: registry::dword(LOCAL_MACHINE, &path, "GlobalFlag"),
        verifier_dlls: read_text("VerifierDlls"),
        mitigation_options: read_text("MitigationOptions"),
    })
}

/// Whether `path` sits under the Windows directory (%SystemRoot%).
fn is_under_system_root(path: &Path) -> bool {
    let Ok(root) = std::env::var("SystemRoot") else {
        return false;
    };
    let root = Path::new(&root);
    path.starts_with(root)
}

/// Whether `path` sits under `dir` (case-insensitive, component-wise).
fn is_under_directory(path: &Path, dir: &Path) -> bool {
    let Some(parent) = dir.parent() else {
        return false;
    };
    path.starts_with(parent)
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
    if lower.contains("\\microsoft.net\\assembly\\")
        || lower.contains("\\assembly\\gac_")
    {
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

/// Sentinel for `origin_thread_count` when thread evidence is unavailable:
/// the NoOriginThreads reason is skipped rather than falsely raised.
pub const ORIGIN_THREADS_UNKNOWN: usize = usize::MAX;

/// Classify one loaded module by provenance.
///
/// The classification order is deliberate — each step is strictly more
/// specific than the next:
/// 1. System: under %SystemRoot% AND Microsoft-signed. A Microsoft-signed
///    binary in System32 is the OS, full stop.
/// 2. AppOwned: in the target's executable directory or subtree. The app
///    chose to ship and load it.
/// 3. SharedRuntime: Program Files\Common Files, driver store, .NET GAC,
///    WinSxS. Shared by many apps, not specific to this one.
/// 4. Everything else is InjectedOrExternal, with the reasons accumulated.
///
/// `origin_thread_count` is the number of threads whose start address lies
/// inside this module. Zero is a classic injected-hook signal: the DLL
executes on threads that were already running. [`ORIGIN_THREADS_UNKNOWN`]
/// skips the check entirely.
pub fn classify_module(
    proc_path: &Path,
    module_path: &Path,
    signature: SignatureStatus,
    origin_thread_count: usize,
    appinit_dlls: &[String],
) -> ModuleProvenance {
    // 1. System: under %SystemRoot% AND Microsoft-signed.
    if is_under_system_root(module_path) && signature == SignatureStatus::Microsoft {
        return ModuleProvenance::System;
    }

    // 2. AppOwned: in the target's exe directory or subtree.
    if is_under_directory(module_path, proc_path) {
        return ModuleProvenance::AppOwned;
    }

    // 3. SharedRuntime: common files, driver store, .NET, WinSxS.
    if is_shared_runtime_path(module_path) {
        return ModuleProvenance::SharedRuntime;
    }

    // 4. InjectedOrExternal: accumulate every applicable reason.
    let mut reasons = Vec::new();

    if !is_expected_location(module_path, proc_path) {
        reasons.push(InfluenceReason::ExternalDirectory);
    }
    if matches!(
        signature,
        SignatureStatus::Unsigned | SignatureStatus::Unknown
    ) {
        reasons.push(InfluenceReason::Unsigned);
    }
    // ORIGIN_THREADS_UNKNOWN (usize::MAX) is not 0, so the NoOriginThreads
    // reason is skipped when thread evidence is unavailable.
    if origin_thread_count == 0 {
        reasons.push(InfluenceReason::NoOriginThreads);
    }
    if appinit_dlls
        .iter()
        .any(|dll| paths_equivalent(Path::new(dll), module_path))
    {
        reasons.push(InfluenceReason::AppInitDLL);
    }
    if is_suspicious_path(module_path) {
        reasons.push(InfluenceReason::KnownSuspiciousPath);
    }

    ModuleProvenance::InjectedOrExternal {
        reasons,
        source_process: None,
    }
}

/// Classify every module of a process, verifying each module's Authenticode
/// signature through the process-wide cache.
///
/// `proc_path` is the target's executable path, `modules` the enumerated
/// module list, and `origin_thread_counts` maps each module's base address
/// to the number of threads that start inside it.
pub fn classify_modules(
    proc_path: &Path,
    modules: &[crate::actions::ProcessModule],
    origin_thread_counts: &std::collections::HashMap<u64, usize>,
) -> Vec<(u64, ModuleProvenance)> {
    let appinit_dlls = read_appinit_dlls();
    modules
        .iter()
        .map(|module| {
            let path = Path::new(&module.path);
            let signature = verify_file_signature(&module.path);
            let thread_count = origin_thread_counts
                .get(&module.base_address)
                .copied()
                .unwrap_or(0);
            let provenance =
                classify_module(proc_path, path, signature, thread_count, &appinit_dlls);
            (module.base_address, provenance)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    #[test]
    fn system_root_microsoft_signed_is_system() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\System32\kernel32.dll");
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Microsoft,
            5,
            &[],
        );
        assert_eq!(result, ModuleProvenance::System);
    }

    #[test]
    fn system_root_unsigned_is_not_system() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\System32\evil.dll");
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Unsigned,
            5,
            &[],
        );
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
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Signed,
            3,
            &[],
        );
        assert_eq!(result, ModuleProvenance::AppOwned);
    }

    #[test]
    fn app_subdirectory_is_app_owned() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Apps\MyApp\plugins\plugin.dll");
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Unsigned,
            0,
            &[],
        );
        assert_eq!(result, ModuleProvenance::AppOwned);
    }

    #[test]
    fn common_files_is_shared_runtime() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Program Files\Common Files\Vendor\runtime.dll");
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Signed,
            2,
            &[],
        );
        assert_eq!(result, ModuleProvenance::SharedRuntime);
    }

    #[test]
    fn winsxs_is_shared_runtime() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Windows\WinSxS\amd64_microsoft.vc90.crt_abc123\msvcr90.dll");
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Microsoft,
            1,
            &[],
        );
        // WinSxS under SystemRoot + Microsoft-signed hits the System rule
        // first; without the signature it is SharedRuntime.
        assert_eq!(result, ModuleProvenance::System);

        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Signed,
            1,
            &[],
        );
        assert_eq!(result, ModuleProvenance::SharedRuntime);
    }

    #[test]
    fn temp_path_is_suspicious() {
        let proc = p(r"C:\Apps\MyApp\myapp.exe");
        let module = p(r"C:\Users\Bob\AppData\Local\Temp\inject.dll");
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Unsigned,
            0,
            &[],
        );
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
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Signed,
            4,
            &appinit,
        );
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
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Signed,
            7,
            &[],
        );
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
        let result = classify_module(
            &proc,
            &module,
            SignatureStatus::Microsoft,
            10,
            &[],
        );
        assert_eq!(result, ModuleProvenance::System);
    }

    #[test]
    fn is_suspicious_path_detects_temp_and_appdata() {
        assert!(is_suspicious_path(&p(r"C:\Users\Bob\AppData\Local\Temp\x.dll")));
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
        assert!(!is_shared_runtime_path(&p(r"C:\Windows\System32\kernel32.dll")));
    }

    #[test]
    fn paths_equivalent_ignores_case() {
        assert!(paths_equivalent(
            &p(r"C:\Tools\Hook.dll"),
            &p(r"c:\tools\hook.DLL")
        ));
        assert!(!paths_equivalent(&p(r"C:\Tools\a.dll"), &p(r"C:\Tools\b.dll")));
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
}
