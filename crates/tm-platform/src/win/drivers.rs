//! Kernel driver / system module enumeration (`NtQuerySystemInformation(SystemModuleInformation)`)
//! with path normalization, version metadata, and offline Authenticode verification
//! (via [`super::authenticode`]).

use crate::actions::{DriverSignatureStatus, KernelDriver, KernelDriverList};
use crate::win::services::map_status;
use crate::win::version;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use tm_core::error::{Result, TmError};
use tm_core::i18n::{self, K};
use tm_core::model::ServiceStatus;
use windows::Wdk::System::SystemInformation::SYSTEM_INFORMATION_CLASS;
use windows::Win32::System::Services as scm;

use super::authenticode::{self, SignatureStatus};
use super::win32::api::GetWindowsDirectoryW;
use super::win32::buffer::{AlignedBuf, pod};
use super::win32::info::nt_system_buffer;
use super::win32::scm::Manager;

const SYSTEM_MODULE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(11);
const MAX_BUFFER_BYTES: usize = 16 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy)]
struct RtlProcessModuleInformation {
    section: usize,
    mapped_base: usize,
    image_base: usize,
    image_size: u32,
    flags: u32,
    load_order_index: u16,
    init_order_index: u16,
    load_count: u16,
    offset_to_file_name: u16,
    full_path_name: [u8; 256],
}

/// Offset of the entries in `RTL_PROCESS_MODULES`: behind the count, aligned
/// for the pointers in an entry.
const PROCESS_MODULES_OFFSET: usize =
    size_of::<u32>().next_multiple_of(align_of::<RtlProcessModuleInformation>());

pod! { RtlProcessModuleInformation }

fn windows_dir() -> String {
    let mut buf = [0u16; 260];
    let len = GetWindowsDirectoryW(Some(&mut buf)) as usize;
    if len > 0 && len <= buf.len() {
        String::from_utf16_lossy(&buf[..len])
    } else {
        r"C:\Windows".to_string()
    }
}

fn normalize_driver_path(raw: &str, win_dir: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with(r"\\?\unc\") || lower.starts_with(r"\??\unc\") {
        // Verbatim/NT-native UNC: rewrite both to the Win32 UNC form so the
        // local-path guard rejects them identically (8-byte prefix either way).
        format!(r"\\{}", &trimmed[8..])
    } else if lower.starts_with(r"\\?\volume{") {
        // Volume-GUID verbatim path: keep the verbatim form so the guard
        // rejects it rather than misreading it as a relative path.
        trimmed.to_string()
    } else if lower.starts_with(r"\??\volume{") {
        // NT-native volume-GUID: rewrite to the verbatim form so the guard
        // rejects it identically (cached terminal Unknown, not re-probed).
        format!(r"\\?\{}", &trimmed[4..])
    } else if lower.starts_with(r"\\?\") {
        // Verbatim drive path: canonicalize to the plain drive form so the
        // local-path guard classifies it correctly.
        trimmed[4..].to_string()
    } else if let Some(rest) = trimmed.strip_prefix(r"\??\") {
        rest.to_string()
    } else if lower.starts_with(r"\systemroot\") {
        format!(r"{win_dir}\{}", &trimmed[12..])
    } else if lower.starts_with(r"systemroot\") {
        format!(r"{win_dir}\{}", &trimmed[11..])
    } else if lower.starts_with(r"%systemroot%\") {
        format!(r"{win_dir}\{}", &trimmed[13..])
    } else if lower.starts_with(r"system32\")
        || lower.starts_with(r"syswow64\")
        || lower.starts_with(r"\system32\")
    {
        let stripped = trimmed.trim_start_matches('\\');
        format!(r"{win_dir}\{stripped}")
    } else if !trimmed.contains(':') && !trimmed.starts_with(r"\\") {
        format!(r"{win_dir}\System32\drivers\{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn is_core_module(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "ntoskrnl.exe"
            | "ntkrnlpa.exe"
            | "hal.dll"
            | "kd.dll"
            | "kdcom.dll"
            | "kdstub.dll"
            | "win32k.sys"
            | "win32kbase.sys"
            | "win32kfull.sys"
            | "clfs.sys"
            | "cng.sys"
            | "ci.dll"
    ) || lower.starts_with("mcupdate_")
}

/// Map the shared signature status to the driver-list status.
fn to_driver_status(status: SignatureStatus) -> DriverSignatureStatus {
    match status {
        SignatureStatus::Microsoft => DriverSignatureStatus::Microsoft,
        SignatureStatus::Signed => DriverSignatureStatus::Signed,
        SignatureStatus::Unsigned => DriverSignatureStatus::Unsigned,
        SignatureStatus::Unknown => DriverSignatureStatus::Unknown,
    }
}

/// Version metadata and signature status for one driver image file.
///
/// Single choke point for reading driver files: every file access for this
/// feature (version query AND signature verification) happens here, behind
/// the same local-path guard, so a UNC ImagePath can never trigger an SMB
/// probe. The path itself stays visible in the UI; only metadata is withheld.
///
/// Both components cache process-wide on their own (version info by path in
/// [`version`], signature status by path + file stamp in
/// [`authenticode`]), so this helper performs no caching of its own.
fn probe_meta(path: &str) -> (String, String, DriverSignatureStatus) {
    if path.is_empty() || !authenticode::is_local_path(path) {
        return (String::new(), String::new(), DriverSignatureStatus::Unknown);
    }
    let [description, publisher] = version::query(path);
    let signature = to_driver_status(authenticode::verify_file_signature(path));
    (description, publisher, signature)
}

fn startup_type_label(start_type: scm::SERVICE_START_TYPE) -> &'static str {
    match start_type {
        scm::SERVICE_BOOT_START => i18n::tr(K::StartupBoot),
        scm::SERVICE_SYSTEM_START => i18n::tr(K::StartupSystem),
        scm::SERVICE_AUTO_START => i18n::tr(K::StartupAutomatic),
        scm::SERVICE_DEMAND_START => i18n::tr(K::StartupManual),
        scm::SERVICE_DISABLED => i18n::tr(K::StartupDisabled),
        _ => "—",
    }
}

fn clean_service_binary_path(raw: &str, win_dir: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return String::new();
    }
    normalize_driver_path(trimmed, win_dir)
}

/// One module the kernel has mapped, as `SystemModuleInformation` reports it.
///
/// `base_address` is the loaded image base — the value Windows zeroes for
/// callers without administrator rights on Windows 11 24H2 and later. It is
/// kept distinguishable from "not loaded": a module only appears here when the
/// kernel has it mapped, so a zero base always means "not disclosed", never
/// "no address".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadedKernelModule {
    pub name: String,
    pub path: String,
    pub base_address: u64,
}

fn query_system_modules(win_dir: &str) -> Vec<LoadedKernelModule> {
    let Some(table) = nt_system_buffer(SYSTEM_MODULE_INFORMATION, 64 * 1024, MAX_BUFFER_BYTES)
    else {
        return Vec::new();
    };
    parse_system_modules(&table, win_dir)
}

/// Decode a `SystemModuleInformation` answer. The count is a claim about the
/// buffer, so only entries that are really there are read.
fn parse_system_modules(table: &AlignedBuf, win_dir: &str) -> Vec<LoadedKernelModule> {
    let claimed = table.record::<u32>(0).copied().unwrap_or(0) as usize;
    let count =
        claimed.min(table.capacity_for::<RtlProcessModuleInformation>(PROCESS_MODULES_OFFSET));
    let entries: &[RtlProcessModuleInformation] = table
        .records(PROCESS_MODULES_OFFSET, count)
        .unwrap_or_default();

    let mut modules = Vec::with_capacity(count);
    for m in entries {
        let nul = m
            .full_path_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(m.full_path_name.len());
        let raw_path = String::from_utf8_lossy(&m.full_path_name[..nul]).to_string();
        let name_offset = (m.offset_to_file_name as usize).min(nul);
        let name = String::from_utf8_lossy(&m.full_path_name[name_offset..nul]).to_string();
        let path = normalize_driver_path(&raw_path, win_dir);
        if !name.is_empty() {
            modules.push(LoadedKernelModule {
                name,
                path,
                base_address: m.image_base as u64,
            });
        }
    }
    modules
}

/// Every module the kernel currently has mapped, with the base address it was
/// loaded at.
///
/// This is the list that makes a driver's base address knowable at all: a
/// registered driver that is not loaded has no entry.
///
/// Windows 11 24H2 and later zero every `ImageBase` unless
/// `SeDebugPrivilege` is ENABLED in the calling token. Merely being elevated
/// is not enough — an administrator token holds the privilege disabled — and
/// the service deliberately keeps it disabled while idle, so the enumeration
/// takes the scoped guard itself. For an ordinary token the guard is a no-op
/// and the list comes back with zero addresses, which is why the caller
/// derives "addresses known" from the data instead of from its own elevation.
pub fn loaded_kernel_modules() -> Vec<LoadedKernelModule> {
    let _debug_privilege = super::process_ops::acquire_debug_privilege();
    let win_dir = windows_dir();
    let mut modules = query_system_modules(&win_dir);
    if !modules.is_empty() && modules.iter().all(|module| module.base_address == 0) {
        // A running kernel is never mapped at 0, so this is Windows withholding
        // the addresses rather than a machine without modules: either this
        // token cannot hold SeDebugPrivilege, or enabling it was refused.
        tracing::debug!(
            modules = modules.len(),
            "kernel module bases withheld by Windows (SeDebugPrivilege not enabled)"
        );
    }
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    modules.retain(|module| seen.insert(module.name.to_ascii_lowercase()));
    modules.sort_by_key(|module| module.name.to_ascii_lowercase());
    modules
}

fn query_service_config(manager: &Manager, service: &str) -> (String, String) {
    let config = manager
        .open(service, scm::SERVICE_QUERY_CONFIG)
        .ok()
        .and_then(|service| service.config());
    match config {
        Some(config) => (
            startup_type_label(config.get().dwStartType).to_string(),
            config.text(config.get().lpBinaryPathName),
        ),
        None => ("—".to_string(), String::new()),
    }
}

/// The module names an SCM driver row can match, in order: the file name of its
/// `ImagePath`, then `<service name>.sys`.
///
/// `SystemModuleInformation` names files, not services, and a driver's
/// `ImagePath` may be missing or disagree with the module's file name, so the
/// service name is the fallback rather than the only key.
fn driver_module_keys(path: &str, service_name: &str) -> [String; 2] {
    [
        path.rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase(),
        format!("{}.sys", service_name.to_ascii_lowercase()),
    ]
}

pub fn list_kernel_drivers() -> Result<KernelDriverList> {
    list_kernel_drivers_with_bases(None)
}

/// The driver list without opening a single driver file: description and
/// publisher are empty and the signature is unknown.
pub fn list_kernel_drivers_unprobed() -> Result<KernelDriverList> {
    enumerate(None, |_| {
        (String::new(), String::new(), DriverSignatureStatus::Unknown)
    })
}

/// Enumerate every registered driver plus every loaded kernel module.
///
/// `loaded` is a module list a privileged caller already read — the
/// authenticated broker, for the default unelevated GUI. `None` reads it in
/// this process through [`loaded_kernel_modules`], which only yields real base
/// addresses when the token can enable `SeDebugPrivilege`; the list itself (and
/// every non-address column) is the same either way, because
/// `SystemModuleInformation` reports paths to everyone.
pub fn list_kernel_drivers_with_bases(
    loaded: Option<&[LoadedKernelModule]>,
) -> Result<KernelDriverList> {
    enumerate(loaded, probe_meta)
}

/// See [`list_kernel_drivers_with_bases`]; `probe` reads one image file's
/// description, publisher and signature.
fn enumerate(
    loaded: Option<&[LoadedKernelModule]>,
    probe: impl Fn(&str) -> (String, String, DriverSignatureStatus),
) -> Result<KernelDriverList> {
    // The module map is the authority on whether addresses are real: a running
    // kernel is never mapped at 0, so an all-zero map is Windows withholding
    // them. Deriving it from the data keeps elevation, the service and unusual
    // tokens from having to be modelled here, and a zero base then means
    // "not mapped" only when this flag holds.
    let win_dir = windows_dir();
    let modules: Vec<LoadedKernelModule> = match loaded {
        Some(modules) => modules.to_vec(),
        None => loaded_kernel_modules(),
    };
    let base_addresses_known = modules.iter().any(|module| module.base_address != 0);
    let loaded_mods: HashMap<String, (String, u64, String)> = modules
        .into_iter()
        .map(|module| {
            (
                module.name.to_ascii_lowercase(),
                (module.name, module.base_address, module.path),
            )
        })
        .collect();

    // Modules that belong to a registered driver. Several drivers can share one
    // file (`wudfrd.sys`, `vmswitch.sys`), so a match does not use a module up.
    let mut registered: HashSet<String> = HashSet::new();

    let manager = Manager::connect(scm::SC_MANAGER_ENUMERATE_SERVICE)
        .map_err(|e| TmError::platform("OpenSCManagerW", e.to_string()))?;
    let entries = manager
        .services(scm::SERVICE_DRIVER, scm::SERVICE_STATE_ALL)
        .map_err(|e| TmError::platform("EnumServicesStatusExW", e.to_string()))?;

    let mut out = Vec::with_capacity(entries.len() + loaded_mods.len());
    {
        for entry in entries.iter() {
            let service_name = entry.name;
            let display_name = entry.display_name;
            let status = map_status(entry.status.dwCurrentState.0);
            let can_stop = (entry.status.dwControlsAccepted & scm::SERVICE_ACCEPT_STOP) != 0;
            let (startup_type, raw_bin_path) = query_service_config(&manager, &service_name);
            let mut path = clean_service_binary_path(&raw_bin_path, &win_dir);

            let mut base_address = 0u64;
            let hit = driver_module_keys(&path, &service_name)
                .into_iter()
                .find_map(|key| loaded_mods.get(&key).map(|module| (key, module)));
            if let Some((key, (_, loaded_base, loaded_path))) = hit {
                base_address = *loaded_base;
                if path.is_empty() {
                    path = loaded_path.clone();
                }
                registered.insert(key);
            }
            if path.is_empty() && !service_name.is_empty() {
                // Windows's documented default for kernel/filesystem drivers
                // registered without an explicit `ImagePath` (e.g. `exfat`,
                // `ReFS`, `ReFSv1`).
                let default_sys = format!(r"{win_dir}\System32\drivers\{service_name}.sys");
                if authenticode::is_local_path(&default_sys)
                    && std::path::Path::new(&default_sys).is_file()
                {
                    path = default_sys;
                }
            }

            let (description, publisher, signature) = probe(&path);

            let name = if !display_name.is_empty() {
                display_name
            } else {
                service_name.clone()
            };
            let is_core = is_core_module(path.rsplit('\\').next().unwrap_or(&service_name));

            out.push(KernelDriver {
                name,
                service_name,
                status,
                startup_type,
                can_stop,
                base_address,
                path,
                description,
                publisher,
                signature,
                is_core,
            });
        }
    }

    // Append loaded kernel modules not registered as SCM drivers (e.g. ntoskrnl.exe, hal.dll).
    for (key, (name, base_address, path)) in loaded_mods {
        if registered.contains(&key) {
            continue;
        }
        let (description, publisher, signature) = probe(&path);
        let is_core = is_core_module(&name);
        out.push(KernelDriver {
            name: name.clone(),
            service_name: String::new(),
            status: ServiceStatus::Running,
            startup_type: if is_core {
                i18n::tr(K::StartupCore).to_string()
            } else {
                "—".to_string()
            },
            can_stop: false,
            base_address,
            path,
            description,
            publisher,
            signature,
            is_core,
        });
    }

    out.sort_by_key(|a| a.name.to_ascii_lowercase());
    Ok(KernelDriverList {
        drivers: out,
        base_addresses_known,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_kernel_driver_paths() {
        let win = r"C:\Windows";
        assert_eq!(
            normalize_driver_path(r"\SystemRoot\system32\drivers\ACPI.sys", win),
            r"C:\Windows\system32\drivers\ACPI.sys"
        );
        assert_eq!(
            normalize_driver_path(r"\??\C:\Program Files\Vendor\drv.sys", win),
            r"C:\Program Files\Vendor\drv.sys"
        );
        assert_eq!(
            normalize_driver_path("foo.sys", win),
            r"C:\Windows\System32\drivers\foo.sys"
        );
        assert_eq!(
            normalize_driver_path(r"system32\drivers\ucx01000.sys", win),
            r"C:\Windows\system32\drivers\ucx01000.sys"
        );
        assert_eq!(
            normalize_driver_path(r"System32\DRIVERS\ACPI.sys", win),
            r"C:\Windows\System32\DRIVERS\ACPI.sys"
        );
    }

    #[test]
    fn module_keys_match_the_image_path_then_the_service_name() {
        // The normal case: the SCM ImagePath names the same file the module
        // list reports, so the file-name key matches directly.
        assert_eq!(
            driver_module_keys(r"C:\Windows\System32\drivers\ACPI.sys", "ACPI"),
            ["acpi.sys".to_string(), "acpi.sys".to_string()]
        );
        // A missing ImagePath leaves only the service-name fallback, which is
        // the key that finds `<service>.sys` in the module list.
        assert_eq!(
            driver_module_keys("", "Disk"),
            [String::new(), "disk.sys".to_string()]
        );
        // An ImagePath that disagrees with the module's file name still finds
        // it under the service name, and the file-name key never does.
        assert_eq!(
            driver_module_keys(r"C:\Vendor\Other Name.sys", "Vendor Driver"),
            [
                "other name.sys".to_string(),
                "vendor driver.sys".to_string()
            ]
        );
        // Forward-slash paths must not defeat the file-name split.
        assert_eq!(
            driver_module_keys("C:/Windows/System32/drivers/rdbss.sys", "rdbss")[0],
            "rdbss.sys"
        );
    }

    /// The kernel list is the source both the elevated GUI and the broker read:
    /// it must name every entry and never repeat a module.
    #[test]
    fn loaded_kernel_modules_are_named_and_unique() {
        let modules = loaded_kernel_modules();
        assert!(
            !modules.is_empty(),
            "SystemModuleInformation returned no modules"
        );
        let mut seen = std::collections::HashSet::new();
        for module in &modules {
            assert!(!module.name.is_empty(), "unnamed module: {module:?}");
            assert!(!module.path.is_empty(), "pathless module: {module:?}");
            assert!(
                seen.insert(module.name.to_ascii_lowercase()),
                "duplicate module: {module:?}"
            );
        }
        assert!(
            modules
                .iter()
                .any(|module| module.name.eq_ignore_ascii_case("ntoskrnl.exe")),
            "the kernel itself is missing from {modules:?}"
        );
    }

    /// The join is the whole point of the brokered path: a module map read by a
    /// privileged caller turns into base addresses on the SCM rows that own
    /// those modules, while this process never sees an address of its own.
    #[test]
    fn a_supplied_module_map_fills_the_base_addresses() {
        // What the broker sends: the kernel's list, with real addresses.
        let privileged: Vec<LoadedKernelModule> = loaded_kernel_modules()
            .into_iter()
            .enumerate()
            .map(|(index, module)| LoadedKernelModule {
                base_address: 0xFFFF_F800_0000_0000 + (index as u64 * 0x1000),
                ..module
            })
            .collect();
        let list = list_kernel_drivers_with_bases(Some(&privileged)).expect("driver list");
        assert!(
            list.base_addresses_known,
            "a supplied module map is a disclosed answer"
        );
        assert!(
            list.drivers.iter().any(|driver| driver.base_address != 0),
            "no SCM row picked up a supplied base address"
        );
        // Regression: drivers sharing one file (Tcpip and Tcpip6, for one) all
        // have its address; only the first used to, and a running driver was
        // then called "not loaded".
        for driver in &list.drivers {
            let [file_name, _] = driver_module_keys(&driver.path, &driver.service_name);
            if let Some(module) = privileged
                .iter()
                .find(|module| module.name.eq_ignore_ascii_case(&file_name))
            {
                assert_eq!(driver.base_address, module.base_address, "{driver:?}");
            }
        }
        // ... and each module without a service is listed once.
        let mut unregistered = HashSet::new();
        for driver in list.drivers.iter().filter(|d| d.service_name.is_empty()) {
            assert!(
                unregistered.insert(&driver.name),
                "{driver:?} is listed twice"
            );
        }
        // Only rows whose module is in the supplied map may carry an address,
        // and the module list keys them by file name.
        for driver in list
            .drivers
            .iter()
            .filter(|driver| driver.base_address != 0)
        {
            let file_name = driver
                .path
                .rsplit('\\')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let service_module = format!("{}.sys", driver.service_name);
            assert!(
                privileged
                    .iter()
                    .any(|module| module.name.eq_ignore_ascii_case(&file_name)
                        || module.name.eq_ignore_ascii_case(&service_module)),
                "row {} carries a base address no supplied module matches",
                driver.name
            );
        }
        // Rows that exist only as loaded modules come straight from that map, so
        // they always carry an address — the kernel itself is one of them.
        assert!(
            list.drivers
                .iter()
                .filter(|driver| driver.service_name.is_empty())
                .all(|driver| driver.base_address != 0),
            "an appended module row lost its base address"
        );
        assert!(
            list.drivers
                .iter()
                .any(|driver| driver.name.eq_ignore_ascii_case("ntoskrnl.exe")),
            "the kernel itself is missing from the driver list"
        );
    }

    /// The regression this page was reported for twice: Windows 11 24H2 zeroes
    /// every `ImageBase` unless `SeDebugPrivilege` is enabled, so a map can come
    /// back complete and still carry no addresses. That must read as "unknown",
    /// never as "no driver is loaded" — and no row may keep a stale address.
    #[test]
    fn an_undisclosed_module_map_leaves_the_addresses_unknown() {
        let withheld: Vec<LoadedKernelModule> = loaded_kernel_modules()
            .into_iter()
            .map(|module| LoadedKernelModule {
                base_address: 0,
                ..module
            })
            .collect();
        assert!(!withheld.is_empty(), "no modules to withhold");
        let list = list_kernel_drivers_with_bases(Some(&withheld)).expect("driver list");
        assert!(
            !list.base_addresses_known,
            "an all-zero module map must not count as disclosed"
        );
        assert!(
            list.drivers.iter().all(|driver| driver.base_address == 0),
            "an undisclosed map must not leave an address behind"
        );
        // The rows themselves are untouched: the column is unknown, not the list.
        assert!(
            list.drivers
                .iter()
                .any(|driver| driver.name.eq_ignore_ascii_case("ntoskrnl.exe")),
            "the kernel itself is still enumerated"
        );
    }

    #[test]
    fn identifies_core_kernel_modules() {
        assert!(is_core_module("ntoskrnl.exe"));
        assert!(is_core_module("HAL.DLL"));
        assert!(is_core_module("win32kfull.sys"));
        assert!(is_core_module("mcupdate_AuthenticAMD.dll"));
        assert!(!is_core_module("nvlddmkm.sys"));
    }

    #[test]
    fn canonicalizes_verbatim_paths() {
        let win = r"C:\Windows";
        assert_eq!(
            normalize_driver_path(r"\\?\C:\Vendor\drv.sys", win),
            r"C:\Vendor\drv.sys"
        );
        // Both UNC spellings are rewritten to the Win32 UNC form so the
        // local-path guard rejects them identically.
        assert_eq!(
            normalize_driver_path(r"\\?\UNC\server\share\drv.sys", win),
            r"\\server\share\drv.sys"
        );
        assert!(!authenticode::is_local_path(&normalize_driver_path(
            r"\\?\UNC\server\share\drv.sys",
            win
        )));
        // NT-native UNC is rewritten to the same Win32 UNC form (guard rejects both).
        assert_eq!(
            normalize_driver_path(r"\??\UNC\server\share\drv.sys", win),
            r"\\server\share\drv.sys"
        );
        assert!(!authenticode::is_local_path(&normalize_driver_path(
            r"\??\UNC\server\share\drv.sys",
            win
        )));
        // Volume-GUID verbatim paths stay verbatim so the guard rejects them.
        assert_eq!(
            normalize_driver_path(
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys",
                win
            ),
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys"
        );
        // NT-native volume-GUID is rewritten to the verbatim form (guard rejects both).
        assert_eq!(
            normalize_driver_path(
                r"\??\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys",
                win
            ),
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys"
        );
        assert!(!authenticode::is_local_path(&normalize_driver_path(
            r"\??\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys",
            win
        )));
    }

    #[test]
    fn kernel_module_entries_never_reach_past_the_buffer() {
        // The entries follow the count, aligned for the pointers in them.
        assert_eq!(
            PROCESS_MODULES_OFFSET,
            align_of::<RtlProcessModuleInformation>()
        );
        let entry = size_of::<RtlProcessModuleInformation>();
        let name = r"\SystemRoot\system32\drivers\a.sys";
        let mut table = AlignedBuf::zeroed(PROCESS_MODULES_OFFSET + entry + entry / 2);
        let name_at = PROCESS_MODULES_OFFSET
            + std::mem::offset_of!(RtlProcessModuleInformation, full_path_name);
        table.as_mut_slice()[name_at..name_at + name.len()].copy_from_slice(name.as_bytes());
        // The table claims more entries than the one and a half that are there.
        table.as_mut_slice()[..4].copy_from_slice(&1000u32.to_ne_bytes());
        assert_eq!(parse_system_modules(&table, r"C:\Windows").len(), 1);
        assert!(parse_system_modules(&AlignedBuf::zeroed(2), r"C:\Windows").is_empty());
    }
}
