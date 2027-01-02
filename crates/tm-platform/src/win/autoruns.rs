//! Advanced autoruns scanner: autostart extensibility points beyond the basic
//! Run keys, modelled after Sysinternals Autoruns. Covers Winlogon, IFEO,
//! AppInit DLLs, KnownDLLs, LSA providers, Network providers, Print monitors,
//! Explorer shell extensions, Scheduled Tasks, Services, Drivers, Codecs and
//! Winsock LSPs; the existing Run-key/Startup-folder scan ([`super::startup`])
//! supplies the `Logon` category.
//!
//! Every file access for metadata (version query AND signature verification)
//! goes through [`Probe::meta`], behind the same local-path guard as the driver
//! list, so a UNC path in any of these keys can never trigger an SMB probe.
//! Both components cache process-wide on their own ([`super::version`] by
//! path, [`super::authenticode`] by path + file stamp), so repeated scans of
//! an unchanged system perform no file I/O.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use tm_core::i18n::{self, K};
use tm_core::model::{AutorunCategory, AutorunEntry};

use super::authenticode::{self, SignatureStatus};
use super::win32::api::GetWindowsDirectoryW;
use super::win32::registry::{self, Key, LOCAL_MACHINE, Type};
use super::{drivers, startup, version};

/// More values or subkeys than this in one key are not autorun entries.
const MAX_ITEMS: usize = 200;

const WINLOGON_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
const IFEO_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
const APPINIT_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows";
const KNOWN_DLLS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs";
const LSA_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Lsa";
const NETWORK_PROVIDER_ORDER_KEY: &str = r"SYSTEM\CurrentControlSet\Control\NetworkProvider\Order";
const PRINT_MONITORS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Print\Monitors";
const PRINT_PROVIDERS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Print\Providers";
const SHELL_EXECUTE_HOOKS_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellExecuteHooks";
const SHELL_SERVICE_OBJECTS_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellServiceObjects";
const BHO_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Browser Helper Objects";
const CLSID_KEY: &str = r"SOFTWARE\Classes\CLSID";
const DRIVERS32_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Drivers32";
const DRIVERS32_WOW64_KEY: &str =
    r"SOFTWARE\Wow6432Node\Microsoft\Windows NT\CurrentVersion\Drivers32";
const WINSOCK_PROTOCOL_CATALOG_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\Protocol_Catalog9\Catalog_Entries";
const WINSOCK_PROTOCOL_CATALOG64_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\Protocol_Catalog9\Catalog_Entries64";
const WINSOCK_NAMESPACE_CATALOG_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\NameSpace_Catalog5\Catalog_Entries";
const WINSOCK_NAMESPACE_CATALOG64_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\NameSpace_Catalog5\Catalog_Entries64";
const SHELL_ICON_OVERLAY_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellIconOverlayIdentifiers";
const SERVICES_KEY: &str = r"SYSTEM\CurrentControlSet\Services";

/// Shell extension handler subkeys under `SOFTWARE\Classes\<target>\shellex`.
/// Each subkey of a `...Handler` key is a CLSID whose server DLL loads into
/// the Explorer process when the user interacts with a matching object.
const SHELLEX_HANDLER_KINDS: &[(&str, &str)] = &[
    (r"*\shellex\ContextMenuHandlers", "ContextMenuHandler"),
    (r"*\shellex\DragDropHandlers", "DragDropHandler"),
    (r"*\shellex\CopyHookHandlers", "CopyHookHandler"),
    (r"*\shellex\PropertySheetHandlers", "PropertySheetHandler"),
    (r"*\shellex\ColumnHandlers", "ColumnHandler"),
    (
        r"Directory\shellex\ContextMenuHandlers",
        "DirectoryContextMenuHandler",
    ),
    (
        r"Directory\shellex\DragDropHandlers",
        "DirectoryDragDropHandler",
    ),
    (
        r"Directory\shellex\CopyHookHandlers",
        "DirectoryCopyHookHandler",
    ),
    (
        r"Directory\shellex\PropertySheetHandlers",
        "DirectoryPropertySheetHandler",
    ),
    (
        r"Folder\shellex\ContextMenuHandlers",
        "FolderContextMenuHandler",
    ),
    (r"Folder\shellex\ColumnHandlers", "FolderColumnHandler"),
    (
        r"AllFileSystemObjects\shellex\ContextMenuHandlers",
        "AllFilesContextMenuHandler",
    ),
    (
        r"AllFileSystemObjects\shellex\DragDropHandlers",
        "AllFilesDragDropHandler",
    ),
    (
        r"AllFileSystemObjects\shellex\PropertySheetHandlers",
        "AllFilesPropertySheetHandler",
    ),
];

fn windows_dir() -> String {
    let mut buf = [0u16; 260];
    let len = GetWindowsDirectoryW(Some(&mut buf)) as usize;
    if len > 0 && len <= buf.len() {
        String::from_utf16_lossy(&buf[..len])
    } else {
        r"C:\Windows".to_string()
    }
}

/// `SignatureStatus` as the stable string the model carries.
fn signature_str(status: SignatureStatus) -> String {
    match status {
        SignatureStatus::Microsoft => "Microsoft",
        SignatureStatus::Signed => "Signed",
        SignatureStatus::Unsigned => "Unsigned",
        SignatureStatus::Unknown => "Unknown",
    }
    .to_string()
}

/// How a scan treats the image files behind the entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// Read no image file: entries carry [`AutorunEntry::SIGNATURE_PENDING`].
    Skip,
    /// Read version metadata and verify signatures (cached process-wide).
    Images,
}

impl Probe {
    /// Version metadata and signature status for one image file.
    ///
    /// Single choke point for reading autorun image files: every file access
    /// for this feature happens here, behind the same local-path guard as the
    /// driver list, so a UNC path can never trigger an SMB probe. The path
    /// itself stays visible in the UI; only metadata is withheld.
    fn meta(self, path: &str) -> (Option<String>, Option<String>, String) {
        if path.is_empty() || !authenticode::is_local_path(path) {
            return (None, None, signature_str(SignatureStatus::Unknown));
        }
        if self == Self::Skip {
            return (None, None, AutorunEntry::SIGNATURE_PENDING.to_string());
        }
        let [description, publisher] = version::query(path);
        let signature = signature_str(authenticode::verify_file_signature(path));
        let description = (!description.is_empty()).then_some(description);
        let publisher = (!publisher.is_empty()).then_some(publisher);
        (description, publisher, signature)
    }
}

/// Expand `%VAR%` forms so version/signature lookup finds real files.
/// Unknown variables are left verbatim (the raw value stays visible).
fn expand_env_vars(s: &str) -> String {
    startup::expand_env_vars_pub(s)
}

/// Best-effort file path behind an autorun value: quoted paths, environment
/// variables, `rundll32.exe dll,entry` targets, and bare file names resolved
/// against System32.
fn resolve_image_path(raw: &str, win_dir: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split off the leading token, keeping track of how many bytes of
    // `trimmed` it consumed (quotes included) so the rundll32 case can find
    // the remainder.
    let (first_token, consumed) = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.find('"') {
            Some(end) => (rest[..end].to_string(), end + 2), // opening + closing quote
            None => (rest.to_string(), trimmed.len()),
        }
    } else {
        let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        (trimmed[..end].to_string(), end)
    };
    if first_token.is_empty() {
        return None;
    }
    // `rundll32.exe path.dll,EntryPoint` — the DLL is the target, not the exe.
    let lower = first_token.to_ascii_lowercase();
    let candidate = if lower.ends_with("rundll32.exe") || lower.ends_with("rundll32") {
        // The remainder after the rundll32 token; its first token (quoted or
        // not) is the DLL path with an optional `,EntryPoint` suffix.
        let after_exe = trimmed[consumed..].trim();
        let (dll_token, _) = if let Some(rest) = after_exe.strip_prefix('"') {
            match rest.find('"') {
                Some(end) => (rest[..end].to_string(), end + 2),
                None => (rest.to_string(), after_exe.len()),
            }
        } else {
            let end = after_exe
                .find(char::is_whitespace)
                .unwrap_or(after_exe.len());
            (after_exe[..end].to_string(), end)
        };
        let dll = dll_token.split(',').next().unwrap_or(&dll_token).trim();
        if dll.is_empty() {
            first_token.clone()
        } else {
            dll.to_string()
        }
    } else {
        first_token.clone()
    };
    let expanded = expand_env_vars(&candidate);
    let expanded = expand_system_root(&expanded, win_dir);
    if authenticode::is_local_path(&expanded) && std::path::Path::new(&expanded).exists() {
        return Some(expanded);
    }
    // A bare DLL/EXE name lives in System32.
    if !expanded.contains('\\') && !expanded.contains('/') && !expanded.contains(':') {
        let system32 = format!(r"{win_dir}\System32\{expanded}");
        if authenticode::is_local_path(&system32) && std::path::Path::new(&system32).exists() {
            return Some(system32);
        }
    }
    None
}

/// Replace a leading `%SystemRoot%` / `\SystemRoot\` with the real Windows
/// directory; other variables go through [`expand_env_vars`].
fn expand_system_root(s: &str, win_dir: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("%systemroot%\\") {
        return format!(r"{win_dir}\{}", &s[13..]);
    }
    if lower.starts_with("\\systemroot\\") {
        return format!(r"{win_dir}\{}", &s[12..]);
    }
    s.to_string()
}

/// Split a comma- or space-separated value list (Userinit, AppInit_DLLs,
/// ProviderOrder) into its items.
fn split_list(value: &str) -> Vec<String> {
    value
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Read a registry value as text, whatever string type it carries.
fn read_text(key: &Key, name: &str) -> Option<String> {
    let value = key.get_value(name).ok()?;
    match value.ty() {
        Type::String | Type::ExpandString => Some(registry::decode(&value)),
        _ => None,
    }
}

/// Read a registry multi-string value.
fn read_multi_string(key: &Key, name: &str) -> Vec<String> {
    key.get_multi_string(name).unwrap_or_default()
}

/// Read a registry DWORD value.
fn read_dword(key: &Key, name: &str) -> Option<u32> {
    key.get_u32(name).ok()
}

/// Enumerate subkey names of `path` under `hive`, capped at [`MAX_ITEMS`].
fn enum_subkeys(hive: &Key, path: &str) -> Vec<String> {
    enum_subkeys_capped(hive, path, MAX_ITEMS)
}

/// Enumerate subkey names of `path` under `hive`, capped at `cap`.
/// Services and IFEO use higher caps: Windows 11 has 500-800 services.
fn enum_subkeys_capped(hive: &Key, path: &str, cap: usize) -> Vec<String> {
    let Ok(key) = hive.open(path) else {
        return Vec::new();
    };
    let Ok(keys) = key.keys() else {
        return Vec::new();
    };
    keys.take(cap).collect()
}

/// Enumerate the values of `path` under `hive` as `(name, text)` pairs,
/// capped at [`MAX_ITEMS`].
fn enum_values(hive: &Key, path: &str) -> Vec<(String, String)> {
    enum_values_capped(hive, path, MAX_ITEMS)
}

/// Enumerate the values of `path` under `hive` as `(name, text)` pairs,
/// capped at `cap`.
fn enum_values_capped(hive: &Key, path: &str, cap: usize) -> Vec<(String, String)> {
    let Ok(key) = hive.open(path) else {
        return Vec::new();
    };
    let Ok(values) = key.values() else {
        return Vec::new();
    };
    values
        .take(cap)
        .filter_map(|(name, value)| {
            let text = match value.ty() {
                Type::String | Type::ExpandString => registry::decode(&value),
                _ => return None,
            };
            Some((name, text))
        })
        .collect()
}

/// Normalize a CLSID to the `{...}` form the registry requires.
///
/// Some registry values store the CLSID with braces, some without. Windows
/// registry keys under `SOFTWARE\\Classes\\CLSID` always use the braced form,
/// so lookups must normalize before building the key path.
fn normalize_clsid(clsid: &str) -> String {
    let trimmed = clsid.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        trimmed.to_string()
    } else {
        let inner = trimmed.trim_matches(|c| c == '{' || c == '}');
        format!("{{{inner}}}")
    }
}

/// Resolve the file behind a CLSID key's `InProcServer32`/`LocalServer32`
/// default value, for shell-extension entries that only name a CLSID.
fn resolve_clsid_path(clsid: &str, win_dir: &str) -> Option<String> {
    let clsid = normalize_clsid(clsid);
    for server in ["InProcServer32", "LocalServer32"] {
        let subkey = format!(r"{CLSID_KEY}\{clsid}\{server}");
        let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
            continue;
        };
        // The default value holds the server path.
        if let Some(path) = read_text(&key, "") {
            let resolved = resolve_image_path(&path, win_dir);
            if resolved.is_some() {
                return resolved;
            }
            let expanded = expand_system_root(&expand_env_vars(&path), win_dir);
            if authenticode::is_local_path(&expanded) && std::path::Path::new(&expanded).exists() {
                return Some(expanded);
            }
        }
    }
    None
}

/// Look up the display name of a CLSID key (its default value).
fn clsid_display_name(clsid: &str) -> Option<String> {
    let clsid = normalize_clsid(clsid);
    let subkey = format!(r"{CLSID_KEY}\{clsid}");
    let key = LOCAL_MACHINE.open(&subkey).ok()?;
    read_text(&key, "").filter(|s| !s.is_empty())
}

// ------------------------------------------------------------------ scanners

/// Winlogon values: Userinit, Shell, Notify, GinaDLL, UIHost, System.
/// Userinit and Shell can hold comma-separated lists.
fn scan_winlogon(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let Ok(key) = LOCAL_MACHINE.open(WINLOGON_KEY) else {
        return;
    };
    // Values whose content is a comma/space-separated list of images.
    const LIST_VALUES: &[&str] = &["Userinit", "Shell", "System"];
    // Values whose content is a single image path.
    const SINGLE_VALUES: &[&str] = &["GinaDLL", "UIHost", "Notify"];

    for value_name in LIST_VALUES {
        let Some(text) = read_text(&key, value_name) else {
            continue;
        };
        for item in split_list(&text) {
            let path = resolve_image_path(&item, win_dir);
            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
            out.push(AutorunEntry {
                id: format!("winlogon:{WINLOGON_KEY}:{value_name}:{item}"),
                category: AutorunCategory::Winlogon,
                name: format!("{value_name}: {item}"),
                path,
                command: Some(item.clone()),
                publisher,
                signature,
                enabled: true,
                location: format!(r"HKLM\{WINLOGON_KEY}"),
                description,
            });
        }
    }
    for value_name in SINGLE_VALUES {
        let Some(text) = read_text(&key, value_name) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let path = resolve_image_path(&text, win_dir);
        let (description, publisher, signature) = path
            .as_deref()
            .map(|p| probe.meta(p))
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
        out.push(AutorunEntry {
            id: format!("winlogon:{WINLOGON_KEY}:{value_name}"),
            category: AutorunCategory::Winlogon,
            name: value_name.to_string(),
            path,
            command: Some(text),
            publisher,
            signature,
            enabled: true,
            location: format!(r"HKLM\{WINLOGON_KEY}"),
            description,
        });
    }
}

/// IFEO: every subkey is an image name; the values that matter are `Debugger`
/// (the classic hijack point), `GlobalFlag`, `VerifierDlls`, `MitigationOptions`
/// and `UseFilter`. An entry with `Debugger` set is flagged in its description.
fn scan_ifeo(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    for exe_name in enum_subkeys_capped(LOCAL_MACHINE, IFEO_KEY, 1024) {
        let subkey = format!(r"{IFEO_KEY}\{exe_name}");
        let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
            continue;
        };
        let location = format!(r"HKLM\{subkey}");

        // Debugger: the image is launched through this command instead.
        if let Some(debugger) = read_text(&key, "Debugger")
            && !debugger.trim().is_empty()
        {
            let path = resolve_image_path(&debugger, win_dir);
            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
            out.push(AutorunEntry {
                id: format!("ifeo:{subkey}:Debugger"),
                category: AutorunCategory::IFEO,
                name: format!("{exe_name} (Debugger)"),
                path,
                command: Some(debugger),
                publisher,
                signature,
                enabled: true,
                location: location.clone(),
                description: Some(
                    description
                        .unwrap_or_else(|| i18n::tr(K::AutorunsDescIfeoDebugger).to_string()),
                ),
            });
        }

        // VerifierDlls: application-verifier DLLs loaded into the image.
        if let Some(verifier) = read_text(&key, "VerifierDlls")
            && !verifier.trim().is_empty()
        {
            for dll in split_list(&verifier) {
                let path = resolve_image_path(&dll, win_dir);
                let (description, publisher, signature) = path
                    .as_deref()
                    .map(|p| probe.meta(p))
                    .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
                out.push(AutorunEntry {
                    id: format!("ifeo:{subkey}:VerifierDlls:{dll}"),
                    category: AutorunCategory::IFEO,
                    name: format!("{exe_name} (VerifierDlls: {dll})"),
                    path,
                    command: Some(dll.clone()),
                    publisher,
                    signature,
                    enabled: true,
                    location: location.clone(),
                    description,
                });
            }
        }

        // GlobalFlag / MitigationOptions / UseFilter: numeric flags, shown as
        // one entry per image when any of them is set. MitigationOptions is a
        // REG_QWORD bitmask, not text.
        let global_flag = read_dword(&key, "GlobalFlag");
        let mitigation = registry::qword(LOCAL_MACHINE, &subkey, "MitigationOptions");
        let use_filter = read_dword(&key, "UseFilter");
        if global_flag.is_some() || mitigation.is_some() || use_filter.is_some() {
            let mut flags = Vec::new();
            if let Some(flag) = global_flag {
                flags.push(format!("GlobalFlag=0x{flag:x}"));
            }
            if let Some(m) = mitigation {
                flags.push(format!("MitigationOptions=0x{m:x}"));
            }
            if let Some(f) = use_filter {
                flags.push(format!("UseFilter={f}"));
            }
            out.push(AutorunEntry {
                id: format!("ifeo:{subkey}:flags"),
                category: AutorunCategory::IFEO,
                name: format!("{exe_name} (IFEO flags)"),
                path: None,
                command: Some(flags.join("; ")),
                publisher: None,
                signature: signature_str(SignatureStatus::Unknown),
                enabled: true,
                location,
                description: None,
            });
        }
    }
}

/// AppInit DLLs: `AppInit_DLLs` (space/comma-separated) plus the
/// `LoadAppInit_DLLs` and `RequireSignedAppInit_DLLs` DWORDs that gate them.
fn scan_appinit(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let Ok(key) = LOCAL_MACHINE.open(APPINIT_KEY) else {
        return;
    };
    let location = format!(r"HKLM\{APPINIT_KEY}");

    let load_enabled = read_dword(&key, "LoadAppInit_DLLs").unwrap_or(0) != 0;
    let require_signed = read_dword(&key, "RequireSignedAppInit_DLLs").unwrap_or(0) != 0;

    let Some(dlls) = read_text(&key, "AppInit_DLLs") else {
        return;
    };
    for dll in split_list(&dlls) {
        let path = resolve_image_path(&dll, win_dir);
        let (description, publisher, signature) = path
            .as_deref()
            .map(|p| probe.meta(p))
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
        // Gate state overrides the file description: a disabled AppInit list
        // means none of these DLLs load regardless of what the file is.
        let desc = if !load_enabled {
            Some(i18n::tr(K::AutorunsDescAppinitDisabled).to_string())
        } else if require_signed {
            Some(i18n::tr(K::AutorunsDescAppinitRequireSigned).to_string())
        } else {
            description
        };
        out.push(AutorunEntry {
            id: format!("appinit:{APPINIT_KEY}:{dll}"),
            category: AutorunCategory::AppInitDLLs,
            name: dll.clone(),
            path,
            command: Some(dll),
            publisher,
            signature,
            enabled: load_enabled,
            location: location.clone(),
            description: desc,
        });
    }
}

/// KnownDLLs: every value maps a DLL name to its path. Entries whose resolved
/// path falls outside System32 are flagged — a KnownDLL outside the system
/// directory is a classic persistence/hijack location. The `DllDirectory` and
/// `DllDirectory32` values name search directories, not DLL mappings, and are
/// skipped.
fn scan_known_dlls(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let system32 = format!(r"{win_dir}\System32\").to_ascii_lowercase();
    for (name, path_text) in enum_values(LOCAL_MACHINE, KNOWN_DLLS_KEY) {
        // DllDirectory/DllDirectory32 are search-path values, not DLL mappings.
        if name.eq_ignore_ascii_case("DllDirectory") || name.eq_ignore_ascii_case("DllDirectory32")
        {
            continue;
        }
        let expanded = expand_system_root(&expand_env_vars(&path_text), win_dir);
        let path =
            if authenticode::is_local_path(&expanded) && std::path::Path::new(&expanded).exists() {
                Some(expanded.clone())
            } else {
                resolve_image_path(&path_text, win_dir)
            };
        let (description, publisher, signature) = path
            .as_deref()
            .map(|p| probe.meta(p))
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
        // Check the resolved path, not the raw expanded value: Windows stores
        // bare names (kernel32.dll) that resolve into System32.
        let outside_system32 = path
            .as_deref()
            .is_some_and(|p| !p.to_ascii_lowercase().starts_with(&system32))
            || (path.is_none() && !expanded.to_ascii_lowercase().starts_with(&system32));
        let description = if outside_system32 {
            Some(i18n::trf(
                K::AutorunsDescKnownDllOutside,
                &[expanded.as_str()],
            ))
        } else {
            description
        };
        out.push(AutorunEntry {
            id: format!("known_dlls:{KNOWN_DLLS_KEY}:{name}"),
            category: AutorunCategory::KnownDLLs,
            name,
            path,
            command: Some(path_text),
            publisher,
            signature,
            enabled: true,
            location: format!(r"HKLM\{KNOWN_DLLS_KEY}"),
            description,
        });
    }
}

/// LSA packages: Authentication Packages, Security Packages and Notification
/// Packages are multi-string values listing DLLs loaded into the LSA process.
fn scan_lsa(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let Ok(key) = LOCAL_MACHINE.open(LSA_KEY) else {
        return;
    };
    let location = format!(r"HKLM\{LSA_KEY}");
    for value_name in [
        "Authentication Packages",
        "Security Packages",
        "Notification Packages",
    ] {
        for package in read_multi_string(&key, value_name) {
            if package.trim().is_empty() {
                continue;
            }
            let path = resolve_image_path(&package, win_dir);
            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
            out.push(AutorunEntry {
                id: format!("lsa:{LSA_KEY}:{value_name}:{package}"),
                category: AutorunCategory::Lsa,
                name: format!("{value_name}: {package}"),
                path,
                command: Some(package),
                publisher,
                signature,
                enabled: true,
                location: location.clone(),
                description,
            });
        }
    }
}

/// Network providers: the `ProviderOrder` value lists provider names in load
/// order; each provider's DLL lives under
/// `HKLM\SYSTEM\CurrentControlSet\Services\<provider>\NetworkProvider`
/// (values `ProviderPath` and `Name`).
fn scan_network_providers(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let Ok(key) = LOCAL_MACHINE.open(NETWORK_PROVIDER_ORDER_KEY) else {
        return;
    };
    let Some(order) = read_text(&key, "ProviderOrder") else {
        return;
    };
    for provider in split_list(&order) {
        // The provider's own key holds its display name and DLL path.
        let provider_key = format!(r"SYSTEM\CurrentControlSet\Services\{provider}\NetworkProvider");
        let mut display = provider.clone();
        let mut path = None;
        if let Ok(pk) = LOCAL_MACHINE.open(&provider_key) {
            if let Some(name) = read_text(&pk, "Name") {
                display = name;
            }
            if let Some(dll) = read_text(&pk, "ProviderPath") {
                path = resolve_image_path(&dll, win_dir);
            }
        }
        let (description, publisher, signature) = path
            .as_deref()
            .map(|p| probe.meta(p))
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
        out.push(AutorunEntry {
            id: format!("network_provider:{NETWORK_PROVIDER_ORDER_KEY}:{provider}"),
            category: AutorunCategory::NetworkProviders,
            name: display,
            path,
            command: Some(provider),
            publisher,
            signature,
            enabled: true,
            location: format!(r"HKLM\{NETWORK_PROVIDER_ORDER_KEY}"),
            description,
        });
    }
}

/// Print monitors and print providers: each subkey's `Driver` value names the
/// DLL loaded into the print spooler.
fn scan_print(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    for (base_key, kind) in [
        (PRINT_MONITORS_KEY, "Monitor"),
        (PRINT_PROVIDERS_KEY, "Provider"),
    ] {
        for subkey_name in enum_subkeys(LOCAL_MACHINE, base_key) {
            let subkey = format!(r"{base_key}\{subkey_name}");
            let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
                continue;
            };
            let Some(driver) = read_text(&key, "Driver") else {
                continue;
            };
            if driver.trim().is_empty() {
                continue;
            }
            let path = resolve_image_path(&driver, win_dir);
            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
            out.push(AutorunEntry {
                id: format!("print:{subkey}:Driver"),
                category: AutorunCategory::PrintMonitors,
                name: format!("{kind}: {subkey_name}"),
                path,
                command: Some(driver),
                publisher,
                signature,
                enabled: true,
                location: format!(r"HKLM\{subkey}"),
                description,
            });
        }
    }
}

/// Explorer shell extensions: ShellExecuteHooks values, ShellServiceObjects
/// subkeys, and Browser Helper Objects. Each names a CLSID whose server DLL
/// is resolved through `HKCR\CLSID\{clsid}\InProcServer32`.
fn scan_explorer(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    // ShellExecuteHooks: values are CLSID -> description.
    for (clsid, description) in enum_values(LOCAL_MACHINE, SHELL_EXECUTE_HOOKS_KEY) {
        let path = resolve_clsid_path(&clsid, win_dir);
        let (desc, publisher, signature) = path.as_deref().map(|p| probe.meta(p)).unwrap_or((
            None,
            None,
            signature_str(SignatureStatus::Unknown),
        ));
        let name = clsid_display_name(&clsid).unwrap_or_else(|| description.clone());
        out.push(AutorunEntry {
            id: format!("explorer:{SHELL_EXECUTE_HOOKS_KEY}:{clsid}"),
            category: AutorunCategory::Explorer,
            name: format!("ShellExecuteHook: {name}"),
            path,
            command: Some(clsid),
            publisher,
            signature,
            enabled: true,
            location: format!(r"HKLM\{SHELL_EXECUTE_HOOKS_KEY}"),
            description: desc.or(Some(description)),
        });
    }

    // ShellServiceObjects and BHO: subkeys named by CLSID.
    for (base_key, kind) in [
        (SHELL_SERVICE_OBJECTS_KEY, "ShellServiceObject"),
        (BHO_KEY, "Browser Helper Object"),
    ] {
        for clsid in enum_subkeys(LOCAL_MACHINE, base_key) {
            let path = resolve_clsid_path(&clsid, win_dir);
            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
            let name = clsid_display_name(&clsid).unwrap_or_else(|| clsid.clone());
            out.push(AutorunEntry {
                id: format!("explorer:{base_key}:{clsid}"),
                category: AutorunCategory::Explorer,
                name: format!("{kind}: {name}"),
                path,
                command: Some(clsid),
                publisher,
                signature,
                enabled: true,
                location: format!(r"HKLM\{base_key}"),
                description,
            });
        }
    }
}

/// Read a registry value as raw bytes (REG_BINARY and similar).
fn read_binary(key: &Key, name: &str) -> Option<Vec<u8>> {
    key.get_bytes(name).ok()
}

// ------------------------------------------------------- Phase 2 scanners

/// Scheduled Tasks: parse the task XML files under `%SystemRoot%\System32\Tasks`.
///
/// Task Scheduler 2.0 stores each task as an XML file in a folder hierarchy
/// mirroring the Task Scheduler library tree. Task files have no `.xml`
/// extension — the file name IS the task name. Files are UTF-16LE with a BOM.
/// The XML root is `Task` with `RegistrationInfo` (author, description),
/// `Triggers`, `Principals`, `Settings` (enabled state) and `Actions`
/// (Exec/ComHandler). Parsing the files directly avoids the COM API's per-call
/// overhead and works without initializing COM on the scanner thread.
fn scan_scheduled_tasks(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let tasks_root = format!(r"{win_dir}\System32\Tasks");
    let root = std::path::Path::new(&tasks_root);
    if !root.is_dir() {
        return;
    }
    /// Skip files larger than 1 MiB — a real task definition is a few KB.
    const MAX_TASK_FILE_BYTES: u64 = 1024 * 1024;
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 4096 {
                // Bound the walk: a machine with tens of thousands of tasks
                // should not stall the scanner.
                return;
            }
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            // Task files have no extension; skip anything unreasonably large.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > MAX_TASK_FILE_BYTES {
                continue;
            }
            if let Some(entry) = parse_task_xml(&path, &tasks_root, win_dir, probe) {
                out.push(entry);
            }
        }
    }
}

/// Decode a Task Scheduler XML file's raw bytes to a string.
///
/// Task files are typically UTF-16LE with a BOM (`FF FE`), but UTF-16BE
/// (`FE FF`) and UTF-8 (`EF BB BF` or no BOM) also occur. The BOM is stripped
/// along with any leading `\u{feff}` character.
fn decode_task_xml(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        // UTF-16LE with BOM.
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        // UTF-16BE with BOM.
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        // UTF-8 with BOM.
        String::from_utf8_lossy(&bytes[3..]).to_string()
    } else {
        // No BOM: assume UTF-8.
        String::from_utf8_lossy(bytes).to_string()
    };
    // Strip a leading BOM character that survived decoding.
    Some(text.trim_start_matches('\u{feff}').to_string())
}

/// Parse one Task Scheduler XML file into an [`AutorunEntry`].
///
/// Returns `None` when the file is not a task definition or has no exec
/// action. The task name is the file path relative to the Tasks root, with
/// `\` separators, matching the Task Scheduler library tree.
fn parse_task_xml(
    path: &std::path::Path,
    tasks_root: &str,
    win_dir: &str,
    probe: Probe,
) -> Option<AutorunEntry> {
    let bytes = std::fs::read(path).ok()?;
    let xml = decode_task_xml(&bytes)?;
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "Task" {
        return None;
    }

    // Task name: relative path from the Tasks root, without the .xml extension.
    let relative = path.strip_prefix(tasks_root).ok()?;
    let mut name = relative.to_string_lossy().replace('/', "\\");
    if name.ends_with(".xml") || name.ends_with(".XML") {
        name.truncate(name.len() - 4);
    }

    // RegistrationInfo: author and description.
    let mut author = None;
    let mut description = None;
    if let Some(info) = root
        .children()
        .find(|n| n.tag_name().name() == "RegistrationInfo")
    {
        for child in info.children() {
            match child.tag_name().name() {
                "Author" => author = child.text().map(str::to_string),
                "Description" => description = child.text().map(str::to_string),
                _ => {}
            }
        }
    }

    // Settings: Enabled (default true when absent).
    let mut enabled = true;
    if let Some(settings) = root.children().find(|n| n.tag_name().name() == "Settings") {
        for child in settings.children() {
            if child.tag_name().name() == "Enabled" {
                enabled = child.text() != Some("false");
            }
        }
    }

    // Actions: collect Exec commands. A task can have several actions; each
    // becomes its own entry so every target image is visible.
    let mut commands: Vec<(String, String)> = Vec::new(); // (command, arguments)
    if let Some(actions) = root.children().find(|n| n.tag_name().name() == "Actions") {
        for action in actions.children() {
            match action.tag_name().name() {
                "Exec" => {
                    let mut command = String::new();
                    let mut arguments = String::new();
                    for field in action.children() {
                        match field.tag_name().name() {
                            "Command" => {
                                if let Some(text) = field.text() {
                                    command = text.to_string();
                                }
                            }
                            "Arguments" => {
                                if let Some(text) = field.text() {
                                    arguments = text.to_string();
                                }
                            }
                            _ => {}
                        }
                    }
                    if !command.is_empty() {
                        commands.push((command, arguments));
                    }
                }
                "ComHandler" => {
                    // COM handler actions reference a CLSID; surface them as
                    // a class registration rather than a file path.
                    let mut class_id = String::new();
                    for field in action.children() {
                        if field.tag_name().name() == "ClassId"
                            && let Some(text) = field.text()
                        {
                            class_id = text.to_string();
                        }
                    }
                    if !class_id.is_empty() {
                        commands.push((format!("COM:{class_id}"), String::new()));
                    }
                }
                _ => {}
            }
        }
    }

    if commands.is_empty() {
        return None;
    }

    // Use the first action for the entry's path/signature; additional actions
    // are listed in the description.
    let (first_command, first_args) = &commands[0];
    let full_command = if first_args.is_empty() {
        first_command.clone()
    } else {
        format!("{first_command} {first_args}")
    };

    let (path_resolved, desc, publisher, signature) =
        if let Some(stripped) = first_command.strip_prefix("COM:") {
            // COM handler: resolve the CLSID's server DLL.
            let clsid = normalize_clsid(stripped);
            let resolved = resolve_clsid_path(&clsid, win_dir);
            let (d, p, s) = resolved.as_deref().map(|p| probe.meta(p)).unwrap_or((
                None,
                None,
                signature_str(SignatureStatus::Unknown),
            ));
            (resolved, d, p, s)
        } else {
            let resolved = resolve_image_path(first_command, win_dir);
            let (d, p, s) = resolved.as_deref().map(|p| probe.meta(p)).unwrap_or((
                None,
                None,
                signature_str(SignatureStatus::Unknown),
            ));
            (resolved, d, p, s)
        };

    // Build the description: author + extra actions + original description.
    let mut desc_parts: Vec<String> = Vec::new();
    if let Some(a) = &author {
        desc_parts.push(i18n::trf(K::AutorunsDescAuthor, &[a.as_str()]));
    }
    if commands.len() > 1 {
        let extras: Vec<String> = commands[1..]
            .iter()
            .map(|(cmd, args)| {
                if args.is_empty() {
                    cmd.clone()
                } else {
                    format!("{cmd} {args}")
                }
            })
            .collect();
        let extras_joined = extras.join("; ");
        desc_parts.push(i18n::trf(
            K::AutorunsDescAdditionalActions,
            &[extras_joined.as_str()],
        ));
    }
    if let Some(d) = description {
        desc_parts.push(d);
    }
    if let Some(d) = desc {
        desc_parts.push(d);
    }
    let final_description = if desc_parts.is_empty() {
        None
    } else {
        Some(desc_parts.join("\n"))
    };

    let location = format!(
        r"{}\System32\Tasks\{}",
        win_dir,
        relative
            .parent()
            .map(|p| p.to_string_lossy().replace('/', "\\"))
            .filter(|s| !s.is_empty())
            .map(|s| format!("{s}\\"))
            .unwrap_or_default()
    );

    Some(AutorunEntry {
        id: format!("scheduled_task:{name}"),
        category: AutorunCategory::ScheduledTasks,
        name,
        path: path_resolved,
        command: Some(full_command),
        publisher,
        signature,
        enabled,
        location,
        description: final_description,
    })
}

/// Services: every SCM-registered Win32 service is an autostart point. The
/// binary path, start type and description come from the service's registry
/// key under `HKLM\SYSTEM\CurrentControlSet\Services\<name>`, which avoids
/// the SCM round-trip per service that [`super::services::list_services`]
/// pays for its live status columns.
fn scan_services(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    for service_name in enum_subkeys_capped(LOCAL_MACHINE, SERVICES_KEY, 2048) {
        let subkey = format!(r"{SERVICES_KEY}\{service_name}");
        let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
            continue;
        };

        // Only Win32 services (not drivers, which have their own category).
        // Type value: 0x1 = kernel driver, 0x2 = FS driver, 0x10 = Win32 own
        // process, 0x20 = Win32 share process, 0x100/0x200 are _INTERACTIVE
        // flags ORed in. Drivers are skipped here.
        let service_type = read_dword(&key, "Type").unwrap_or(0x10);
        if service_type & 0x3 != 0 {
            // Bit 0 (kernel driver) or bit 1 (filesystem driver) set.
            continue;
        }

        let start = read_dword(&key, "Start").unwrap_or(3);
        let enabled = start != 4; // 4 = SERVICE_DISABLED
        let start_label = match start {
            0 => i18n::tr(K::StartupBoot),
            1 => i18n::tr(K::StartupSystem),
            2 => i18n::tr(K::StartupAutomatic),
            3 => i18n::tr(K::StartupManual),
            4 => i18n::tr(K::StartupDisabled),
            _ => i18n::tr(K::SigUnknown),
        };

        let display_name = read_text(&key, "DisplayName").unwrap_or_else(|| service_name.clone());
        let image_path = read_text(&key, "ImagePath").unwrap_or_default();
        let description_text = read_text(&key, "Description");

        let path = if image_path.is_empty() {
            None
        } else {
            resolve_service_image_path(&image_path, win_dir)
        };
        let (description, publisher, signature) = path
            .as_deref()
            .map(|p| probe.meta(p))
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));

        let mut desc_parts: Vec<String> = vec![i18n::trf(K::AutorunsDescStart, &[start_label])];
        if let Some(d) = description_text {
            desc_parts.push(d);
        }
        if let Some(d) = description {
            desc_parts.push(d);
        }

        out.push(AutorunEntry {
            id: format!("service:{service_name}"),
            category: AutorunCategory::Services,
            name: display_name,
            path,
            command: if image_path.is_empty() {
                None
            } else {
                Some(image_path)
            },
            publisher,
            signature,
            enabled,
            location: format!(r"HKLM\{subkey}"),
            description: Some(desc_parts.join("\n")),
        });
    }
}

/// Resolve a service `ImagePath` to a file path. Service image paths can be
/// bare names (resolved against System32), quoted paths with arguments, or
/// `\SystemRoot\`-prefixed NT paths.
fn resolve_service_image_path(raw: &str, win_dir: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Try the standard resolver first (handles quotes, args, env vars).
    if let Some(resolved) = resolve_image_path(trimmed, win_dir) {
        return Some(resolved);
    }
    // Service ImagePath values sometimes use \??\ or \SystemRoot\ prefixes
    // that the standard resolver does not handle. The \SystemRoot\ prefix is
    // replaced with the real Windows directory here, not stripped bare.
    let lower = trimmed.to_ascii_lowercase();
    let candidate: String = if lower.starts_with(r"\??\") {
        trimmed[4..].to_string()
    } else if lower.starts_with(r"\systemroot\") {
        format!(r"{win_dir}\{}", &trimmed[12..])
    } else {
        trimmed.to_string()
    };
    let expanded = expand_system_root(&expand_env_vars(&candidate), win_dir);
    if authenticode::is_local_path(&expanded) && std::path::Path::new(&expanded).exists() {
        return Some(expanded);
    }
    // Bare driver/service names live in System32 or System32\drivers.
    if !expanded.contains('\\') && !expanded.contains('/') && !expanded.contains(':') {
        for dir in ["System32", r"System32\drivers"] {
            let full = format!(r"{win_dir}\{dir}\{expanded}");
            if authenticode::is_local_path(&full) && std::path::Path::new(&full).exists() {
                return Some(full);
            }
        }
    }
    None
}

/// Drivers: reuse the existing kernel driver enumeration, which already
/// resolves paths, start types, version metadata and Authenticode signatures.
/// Each registered driver and each loaded kernel module becomes an entry.
/// The enabled state comes from the raw `Start` DWORD in the driver's service
/// key, since `startup_type` is a localized display string.
fn scan_drivers(probe: Probe, out: &mut Vec<AutorunEntry>) {
    let list = match probe {
        Probe::Skip => drivers::list_kernel_drivers_unprobed(),
        Probe::Images => drivers::list_kernel_drivers(),
    };
    let Ok(list) = list else {
        return;
    };
    for driver in list.drivers {
        let (description, publisher, signature) = if driver.path.is_empty() {
            (
                if driver.description.is_empty() {
                    None
                } else {
                    Some(driver.description.clone())
                },
                if driver.publisher.is_empty() {
                    None
                } else {
                    Some(driver.publisher.clone())
                },
                signature_str(match driver.signature {
                    crate::actions::DriverSignatureStatus::Microsoft => SignatureStatus::Microsoft,
                    crate::actions::DriverSignatureStatus::Signed => SignatureStatus::Signed,
                    crate::actions::DriverSignatureStatus::Unsigned => SignatureStatus::Unsigned,
                    crate::actions::DriverSignatureStatus::Unknown => SignatureStatus::Unknown,
                }),
            )
        } else {
            let (d, p, s) = probe.meta(&driver.path);
            (
                d.or(if driver.description.is_empty() {
                    None
                } else {
                    Some(driver.description.clone())
                }),
                p.or(if driver.publisher.is_empty() {
                    None
                } else {
                    Some(driver.publisher.clone())
                }),
                s,
            )
        };

        // Enabled state: read the raw Start DWORD from the service key.
        // Start=4 means SERVICE_DISABLED. Loaded modules without a service
        // key are running, therefore enabled.
        let enabled = if driver.service_name.is_empty() {
            true
        } else {
            let subkey = format!(r"{SERVICES_KEY}\{}", driver.service_name);
            LOCAL_MACHINE
                .open(&subkey)
                .ok()
                .and_then(|key| read_dword(&key, "Start"))
                .is_none_or(|start| start != 4)
        };

        let mut desc_parts: Vec<String> = Vec::new();
        if !driver.startup_type.is_empty() && driver.startup_type != "—" {
            desc_parts.push(i18n::trf(
                K::AutorunsDescStart,
                &[driver.startup_type.as_str()],
            ));
        }
        if driver.is_core {
            desc_parts.push(i18n::tr(K::AutorunsDescCoreKernel).to_string());
        }
        if let Some(d) = description {
            desc_parts.push(d);
        }

        let location = if driver.service_name.is_empty() {
            i18n::tr(K::AutorunsDescLoadedModule).to_string()
        } else {
            format!(r"HKLM\{SERVICES_KEY}\{}", driver.service_name)
        };

        out.push(AutorunEntry {
            id: format!(
                "driver:{}",
                if driver.service_name.is_empty() {
                    &driver.name
                } else {
                    &driver.service_name
                }
            ),
            category: AutorunCategory::Drivers,
            name: driver.name,
            path: if driver.path.is_empty() {
                None
            } else {
                Some(driver.path)
            },
            command: None,
            publisher,
            signature,
            enabled,
            location,
            description: if desc_parts.is_empty() {
                None
            } else {
                Some(desc_parts.join("\n"))
            },
        });
    }
}

// ------------------------------------------------------- Phase 3 scanners

/// Codecs: the Drivers32 registry values map codec/driver names to DLLs that
/// load into media applications. Both the native and the Wow6432Node view are
/// scanned; 32-bit codec DLLs on 64-bit Windows live under the Wow6432Node.
fn scan_codecs(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    for (base_key, view) in [(DRIVERS32_KEY, "64-bit"), (DRIVERS32_WOW64_KEY, "32-bit")] {
        for (name, dll_text) in enum_values(LOCAL_MACHINE, base_key) {
            if dll_text.trim().is_empty() {
                continue;
            }
            let path = resolve_image_path(&dll_text, win_dir);
            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
            out.push(AutorunEntry {
                id: format!("codecs:{base_key}:{name}"),
                category: AutorunCategory::Codecs,
                name: format!("{name} ({view})"),
                path,
                command: Some(dll_text),
                publisher,
                signature,
                enabled: true,
                location: format!(r"HKLM\{base_key}"),
                description,
            });
        }
    }
}

/// Winsock LSPs: the protocol and namespace catalogs under
/// `HKLM\SYSTEM\CurrentControlSet\Services\WinSock2\Parameters`. Both the
/// 32-bit (`Catalog_Entries`) and 64-bit (`Catalog_Entries64`) catalogs are
/// scanned.
///
/// The two catalog kinds store entries differently. The protocol catalog
/// (`Protocol_Catalog9`) holds a binary `PackedCatalogItem` value per numbered
/// subkey: a 260-byte ANSI `LibraryPath` (the provider DLL path as
/// `char[MAX_PATH]`) followed by a `WSAPROTOCOL_INFOW` structure. The namespace
/// catalog (`NameSpace_Catalog5`) instead stores plain named values on each
/// numbered subkey: `LibraryPath` (REG_EXPAND_SZ/REG_SZ), `DisplayString`
/// (REG_SZ) and `Enabled` (REG_DWORD).
fn scan_winsock(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    for (base_key, kind, is_protocol) in [
        (WINSOCK_PROTOCOL_CATALOG_KEY, "Protocol", true),
        (WINSOCK_PROTOCOL_CATALOG64_KEY, "Protocol64", true),
        (WINSOCK_NAMESPACE_CATALOG_KEY, "Namespace", false),
        (WINSOCK_NAMESPACE_CATALOG64_KEY, "Namespace64", false),
    ] {
        for subkey_name in enum_subkeys(LOCAL_MACHINE, base_key) {
            let subkey = format!(r"{base_key}\{subkey_name}");
            let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
                continue;
            };
            // Protocol catalogs carry a binary PackedCatalogItem blob;
            // namespace catalogs carry the named values on the subkey itself.
            let (dll_path, display_name, enabled) = if is_protocol {
                let Some(blob) = read_binary(&key, "PackedCatalogItem") else {
                    continue;
                };
                let Some(parsed) = parse_packed_catalog_item(&blob, is_protocol) else {
                    continue;
                };
                (parsed.dll_path, parsed.name, true)
            } else {
                let dll_path = read_text(&key, "LibraryPath");
                let display_name = read_text(&key, "DisplayString");
                let enabled = read_dword(&key, "Enabled").is_none_or(|v| v != 0);
                if dll_path.is_none() && display_name.is_none() {
                    continue;
                }
                (dll_path, display_name, enabled)
            };

            // The provider DLL path: try the stored string first, then the
            // expanded form if it points at a real local file.
            let path = dll_path
                .as_deref()
                .and_then(|p| resolve_image_path(p, win_dir))
                .or_else(|| {
                    dll_path.as_deref().and_then(|p| {
                        let expanded = expand_system_root(&expand_env_vars(p), win_dir);
                        (authenticode::is_local_path(&expanded)
                            && std::path::Path::new(&expanded).exists())
                        .then_some(expanded)
                    })
                });

            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));

            let display_name =
                display_name.unwrap_or_else(|| format!("{kind} entry {subkey_name}"));

            out.push(AutorunEntry {
                id: format!("winsock:{subkey}"),
                category: AutorunCategory::Winsock,
                name: format!("{kind}: {display_name}"),
                path,
                command: dll_path,
                publisher,
                signature,
                enabled,
                location: format!(r"HKLM\{subkey}"),
                description,
            });
        }
    }
}

/// The parsed content of a Winsock `PackedCatalogItem` binary blob.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PackedCatalogItem {
    /// The protocol or namespace provider name (szProtocol / lpszIdentifier).
    name: Option<String>,
    /// The provider DLL path from the ANSI LibraryPath prefix.
    dll_path: Option<String>,
    /// The catalog entry ID (used to cross-reference provider service keys).
    catalog_entry_id: Option<u32>,
}

/// Parse a Winsock `PackedCatalogItem` binary blob.
///
/// Both catalog kinds share a 260-byte ANSI `LibraryPath` prefix (the provider
/// DLL path as `char[MAX_PATH]`). What follows differs:
///
/// * Protocol catalog (`is_protocol = true`): a `WSAPROTOCOL_INFOW` struct.
///   `dwCatalogEntryId` sits at struct offset 36 (blob offset 296) and
///   `szProtocol` at struct offset 116 (blob offset 376) as 256 UTF-16 code
///   units.
/// * Namespace catalog (`is_protocol = false`): a `WSANAMESPACE_INFOW` struct.
///   `dwCatalogEntryId` sits at struct offset 16 (blob offset 276) and
///   `lpszIdentifier` at struct offset 48 (blob offset 308) as 256 UTF-16
///   code units.
fn parse_packed_catalog_item(blob: &[u8], is_protocol: bool) -> Option<PackedCatalogItem> {
    // Every PackedCatalogItem starts with the 260-byte ANSI LibraryPath.
    const LIBRARY_PATH_LEN: usize = 260;
    if blob.len() < LIBRARY_PATH_LEN {
        return None;
    }

    let dll_path = read_ansi_string(blob, 0, LIBRARY_PATH_LEN);

    let (name, catalog_entry_id) = if is_protocol {
        // WSAPROTOCOL_INFOW at blob offset 260.
        // dwCatalogEntryId at struct offset 36 -> blob offset 296.
        // szProtocol at struct offset 116 -> blob offset 376, 256 UTF-16 units.
        const STRUCT_OFFSET: usize = LIBRARY_PATH_LEN;
        const CATALOG_ENTRY_ID_OFFSET: usize = STRUCT_OFFSET + 36;
        const SZ_PROTOCOL_OFFSET: usize = STRUCT_OFFSET + 116;
        const SZ_PROTOCOL_UNITS: usize = 256;

        let id = if CATALOG_ENTRY_ID_OFFSET + 4 <= blob.len() {
            Some(u32::from_le_bytes([
                blob[CATALOG_ENTRY_ID_OFFSET],
                blob[CATALOG_ENTRY_ID_OFFSET + 1],
                blob[CATALOG_ENTRY_ID_OFFSET + 2],
                blob[CATALOG_ENTRY_ID_OFFSET + 3],
            ]))
        } else {
            None
        };
        let name = read_utf16_string(blob, SZ_PROTOCOL_OFFSET, SZ_PROTOCOL_UNITS);
        (name, id)
    } else {
        // WSANAMESPACE_INFOW at blob offset 260.
        // dwCatalogEntryId at struct offset 16 -> blob offset 276.
        // lpszIdentifier at struct offset 48 -> blob offset 308, 256 UTF-16 units.
        const STRUCT_OFFSET: usize = LIBRARY_PATH_LEN;
        const CATALOG_ENTRY_ID_OFFSET: usize = STRUCT_OFFSET + 16;
        const IDENTIFIER_OFFSET: usize = STRUCT_OFFSET + 48;
        const IDENTIFIER_UNITS: usize = 256;

        let id = if CATALOG_ENTRY_ID_OFFSET + 4 <= blob.len() {
            Some(u32::from_le_bytes([
                blob[CATALOG_ENTRY_ID_OFFSET],
                blob[CATALOG_ENTRY_ID_OFFSET + 1],
                blob[CATALOG_ENTRY_ID_OFFSET + 2],
                blob[CATALOG_ENTRY_ID_OFFSET + 3],
            ]))
        } else {
            None
        };
        let name = read_utf16_string(blob, IDENTIFIER_OFFSET, IDENTIFIER_UNITS);
        (name, id)
    };

    if name.is_none() && dll_path.is_none() && catalog_entry_id.is_none() {
        return None;
    }
    Some(PackedCatalogItem {
        name,
        dll_path,
        catalog_entry_id,
    })
}

/// Read a NUL-terminated ANSI string from `blob` starting at `offset`,
/// bounded by `max_len` bytes.
fn read_ansi_string(blob: &[u8], offset: usize, max_len: usize) -> Option<String> {
    if offset >= blob.len() {
        return None;
    }
    let end = (offset + max_len).min(blob.len());
    let slice = &blob[offset..end];
    let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    if nul == 0 {
        return None;
    }
    let s = String::from_utf8_lossy(&slice[..nul]).to_string();
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Read a NUL-terminated UTF-16LE string from `blob` starting at `offset`,
/// reading at most `max_units` code units.
fn read_utf16_string(blob: &[u8], offset: usize, max_units: usize) -> Option<String> {
    let byte_len = max_units * 2;
    if offset + byte_len > blob.len() {
        return None;
    }
    let slice = &blob[offset..offset + byte_len];
    let units: Vec<u16> = slice
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    if end == 0 {
        return None;
    }
    let s = String::from_utf16_lossy(&units[..end]);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Additional Explorer shell extensions beyond the Phase 1 set: icon overlay
/// handlers, and the per-target `shellex` handler keys (context menu, drag-drop,
/// copy hook, property sheet, column handlers) under `SOFTWARE\Classes`.
fn scan_explorer_extra(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    // ShellIconOverlayIdentifiers: subkeys are CLSIDs (or names with a CLSID
    // in the default value). The overlay DLL loads into every Explorer window.
    for subkey_name in enum_subkeys(LOCAL_MACHINE, SHELL_ICON_OVERLAY_KEY) {
        let subkey = format!(r"{SHELL_ICON_OVERLAY_KEY}\{subkey_name}");
        let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
            continue;
        };
        // The subkey name is usually the CLSID; some installers use a friendly
        // name and put the CLSID in the default value.
        let clsid = if subkey_name.starts_with('{') {
            subkey_name.clone()
        } else {
            read_text(&key, "").unwrap_or_else(|| subkey_name.clone())
        };
        let clsid = normalize_clsid(&clsid);
        let path = resolve_clsid_path(&clsid, win_dir);
        let (description, publisher, signature) = path
            .as_deref()
            .map(|p| probe.meta(p))
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
        let name = clsid_display_name(&clsid).unwrap_or_else(|| subkey_name.clone());
        out.push(AutorunEntry {
            id: format!("explorer:{SHELL_ICON_OVERLAY_KEY}:{subkey_name}"),
            category: AutorunCategory::Explorer,
            name: format!("IconOverlay: {name}"),
            path,
            command: Some(clsid.clone()),
            publisher,
            signature,
            enabled: true,
            location: format!(r"HKLM\{subkey}"),
            description,
        });
    }

    // Per-target shellex handlers under SOFTWARE\Classes (HKCR).
    const CLASSES_ROOT: &str = r"SOFTWARE\Classes";
    for (relative_key, kind) in SHELLEX_HANDLER_KINDS {
        let base_key = format!(r"{CLASSES_ROOT}\{relative_key}");
        for subkey_name in enum_subkeys(LOCAL_MACHINE, &base_key) {
            // Shellex subkeys often use a friendly name and store the CLSID
            // in the subkey's (Default) value rather than the subkey name.
            let clsid = if subkey_name.starts_with('{') {
                subkey_name.clone()
            } else {
                let subkey = format!(r"{base_key}\{subkey_name}");
                let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
                    continue;
                };
                match read_text(&key, "") {
                    Some(default) if !default.trim().is_empty() => default,
                    _ => subkey_name.clone(),
                }
            };
            let clsid = normalize_clsid(&clsid);
            if clsid == "{}" {
                continue;
            }
            let path = resolve_clsid_path(&clsid, win_dir);
            let (description, publisher, signature) = path
                .as_deref()
                .map(|p| probe.meta(p))
                .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
            let name = clsid_display_name(&clsid).unwrap_or_else(|| clsid.clone());
            out.push(AutorunEntry {
                id: format!("explorer:{base_key}:{subkey_name}"),
                category: AutorunCategory::Explorer,
                name: format!("{kind}: {name}"),
                path,
                command: Some(clsid.clone()),
                publisher,
                signature,
                enabled: true,
                location: format!(r"HKLM\{base_key}"),
                description,
            });
        }
    }
}

// ------------------------------------------------------------------ entry point

/// Scan every autostart extensibility point and return all entries, sorted by
/// category then name. The `Logon` category comes from the existing
/// Run-key/Startup-folder scan.
///
/// Reading the entries takes a fraction of a second, verifying the several
/// hundred images behind them takes seconds on a cold cache. `preview` gets
/// the entries before any image is read; then the images are verified on a few
/// threads, and the complete list is built from the warm caches.
pub fn list_autoruns(preview: &mut dyn FnMut(Vec<AutorunEntry>)) -> Vec<AutorunEntry> {
    let entries = scan(Probe::Skip);
    let images = pending_images(&entries);
    preview(entries);
    warm_image_caches(&images);
    scan(Probe::Images)
}

/// The distinct image files the entries still wait for.
fn pending_images(entries: &[AutorunEntry]) -> Vec<String> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|entry| entry.signature == AutorunEntry::SIGNATURE_PENDING)
        .filter_map(|entry| entry.path.as_ref())
        .filter(|path| seen.insert(path.to_ascii_lowercase()))
        .cloned()
        .collect()
}

/// Read every image once, so that the scan after it finds all metadata cached.
fn warm_image_caches(images: &[String]) {
    // Half the processors, so that a page being opened does not make the rest
    // of the desktop stutter.
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 2)
        .clamp(1, 8);
    let next = AtomicUsize::new(0);
    let work = || {
        while let Some(path) = images.get(next.fetch_add(1, Ordering::Relaxed)) {
            let _ = Probe::Images.meta(path);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            // Without the thread the others do its share.
            let _ = std::thread::Builder::new()
                .name("tm-autoruns-sig".into())
                .spawn_scoped(scope, work);
        }
        work();
    });
}

fn scan(probe: Probe) -> Vec<AutorunEntry> {
    let win_dir = windows_dir();
    let mut out = Vec::new();

    // Logon: reuse the existing Run-key + Startup-folder scan.
    for item in startup::list_startup() {
        let path = startup::command_target(&item.command);
        let (description, publisher, signature) =
            path.as_deref().map(|p| probe.meta(p)).unwrap_or((
                None,
                item.publisher.clone(),
                signature_str(SignatureStatus::Unknown),
            ));
        out.push(AutorunEntry {
            id: format!("logon:{}", item.id),
            category: AutorunCategory::Logon,
            name: item.name,
            path,
            command: Some(item.command),
            publisher: publisher.or(item.publisher),
            signature,
            enabled: item.enabled,
            location: item.location,
            description,
        });
    }

    scan_winlogon(&win_dir, probe, &mut out);
    scan_ifeo(&win_dir, probe, &mut out);
    scan_appinit(&win_dir, probe, &mut out);
    scan_known_dlls(&win_dir, probe, &mut out);
    scan_lsa(&win_dir, probe, &mut out);
    scan_network_providers(&win_dir, probe, &mut out);
    scan_print(&win_dir, probe, &mut out);
    scan_explorer(&win_dir, probe, &mut out);
    scan_explorer_extra(&win_dir, probe, &mut out);
    scan_scheduled_tasks(&win_dir, probe, &mut out);
    scan_services(&win_dir, probe, &mut out);
    scan_drivers(probe, &mut out);
    scan_codecs(&win_dir, probe, &mut out);
    scan_winsock(&win_dir, probe, &mut out);

    // Deduplicate by id (a value reachable through two scan paths must not
    // appear twice) and sort by category order, then name.
    let mut seen = HashSet::new();
    out.retain(|entry| seen.insert(entry.id.clone()));
    out.sort_by(|a, b| {
        let cat_a = AutorunCategory::ALL
            .iter()
            .position(|c| *c == a.category)
            .unwrap_or(usize::MAX);
        let cat_b = AutorunCategory::ALL
            .iter()
            .position(|c| *c == b.category)
            .unwrap_or(usize::MAX);
        cat_a
            .cmp(&cat_b)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_list_handles_commas_and_spaces() {
        assert_eq!(
            split_list(r"C:\Windows\System32\userinit.exe,"),
            vec![r"C:\Windows\System32\userinit.exe".to_string()]
        );
        assert_eq!(
            split_list("a.dll,b.dll, c.dll"),
            vec![
                "a.dll".to_string(),
                "b.dll".to_string(),
                "c.dll".to_string()
            ]
        );
        assert_eq!(
            split_list("a.dll b.dll"),
            vec!["a.dll".to_string(), "b.dll".to_string()]
        );
        assert!(split_list("").is_empty());
        assert!(split_list("  ,  ").is_empty());
    }

    #[test]
    fn expand_system_root_rewrites_known_prefixes() {
        let win = r"C:\Windows";
        assert_eq!(
            expand_system_root(r"%SystemRoot%\System32\appinit.dll", win),
            r"C:\Windows\System32\appinit.dll"
        );
        assert_eq!(
            expand_system_root(r"\SystemRoot\System32\appinit.dll", win),
            r"C:\Windows\System32\appinit.dll"
        );
        // Other variables and plain paths pass through untouched.
        assert_eq!(
            expand_system_root(r"%ProgramFiles%\app\a.dll", win),
            r"%ProgramFiles%\app\a.dll"
        );
        assert_eq!(
            expand_system_root(r"C:\Vendor\a.dll", win),
            r"C:\Vendor\a.dll"
        );
    }

    #[test]
    fn resolve_image_path_handles_quoted_and_rundll32() {
        let win = windows_dir();
        // Quoted path with arguments: the quotes keep the spaces intact.
        let quoted = format!(r#""{win}\System32\notepad.exe" /p"#);
        assert_eq!(
            resolve_image_path(&quoted, &win),
            Some(format!(r"{win}\System32\notepad.exe"))
        );
        // Unquoted path: the first whitespace ends the token.
        let unquoted = format!(r"{win}\System32\notepad.exe /p");
        assert_eq!(
            resolve_image_path(&unquoted, &win),
            Some(format!(r"{win}\System32\notepad.exe"))
        );
        // rundll32 with a DLL target: the DLL, not the exe, is the image.
        let rundll = format!(r"rundll32.exe {win}\System32\shell32.dll,Control_RunDLL");
        assert_eq!(
            resolve_image_path(&rundll, &win),
            Some(format!(r"{win}\System32\shell32.dll"))
        );
        // A bare name resolves against System32.
        assert_eq!(
            resolve_image_path("userinit.exe", &win),
            Some(format!(r"{win}\System32\userinit.exe"))
        );
        // A nonexistent file yields None.
        assert_eq!(resolve_image_path("nonexistent-xyz.dll", &win), None);
        assert_eq!(resolve_image_path("", &win), None);
    }

    #[test]
    fn signature_status_strings_are_stable() {
        assert_eq!(signature_str(SignatureStatus::Microsoft), "Microsoft");
        assert_eq!(signature_str(SignatureStatus::Signed), "Signed");
        assert_eq!(signature_str(SignatureStatus::Unsigned), "Unsigned");
        assert_eq!(signature_str(SignatureStatus::Unknown), "Unknown");
    }

    #[test]
    fn category_keys_are_stable_and_unique() {
        let keys: HashSet<&str> = AutorunCategory::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(keys.len(), AutorunCategory::ALL.len());
    }

    #[test]
    fn parse_task_xml_extracts_exec_action() {
        let xml = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>TEST\Admin</Author>
    <Description>Test task description</Description>
  </RegistrationInfo>
  <Settings>
    <Enabled>true</Enabled>
  </Settings>
  <Actions>
    <Exec>
      <Command>C:\Vendor\app.exe</Command>
      <Arguments>--silent</Arguments>
    </Exec>
  </Actions>
</Task>"#;
        let dir = std::env::temp_dir().join(format!("tm-task-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let task_path = dir.join("TestTask.xml");
        std::fs::write(&task_path, xml).expect("write task xml");
        let tasks_root = dir.to_string_lossy().to_string();
        let win_dir = windows_dir();

        let entry = parse_task_xml(&task_path, &tasks_root, &win_dir, Probe::Images);
        assert!(entry.is_some(), "task XML should parse");
        let entry = entry.unwrap();
        assert_eq!(entry.category, AutorunCategory::ScheduledTasks);
        assert_eq!(entry.name, "TestTask");
        assert!(entry.enabled);
        assert_eq!(
            entry.command.as_deref(),
            Some(r"C:\Vendor\app.exe --silent")
        );
        let desc = entry.description.as_deref().unwrap_or("");
        assert!(
            desc.contains(&i18n::trf(K::AutorunsDescAuthor, &[r"TEST\Admin"])),
            "description: {desc}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_task_xml_disabled_task() {
        let xml = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Settings>
    <Enabled>false</Enabled>
  </Settings>
  <Actions>
    <Exec>
      <Command>C:\Vendor\app.exe</Command>
    </Exec>
  </Actions>
</Task>"#;
        let dir = std::env::temp_dir().join(format!("tm-task-test-dis-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let task_path = dir.join("Disabled.xml");
        std::fs::write(&task_path, xml).expect("write task xml");
        let tasks_root = dir.to_string_lossy().to_string();
        let win_dir = windows_dir();

        let entry =
            parse_task_xml(&task_path, &tasks_root, &win_dir, Probe::Images).expect("should parse");
        assert!(!entry.enabled, "Enabled=false must map to enabled=false");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_task_xml_rejects_non_task_xml() {
        let dir = std::env::temp_dir().join(format!("tm-task-test-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let task_path = dir.join("NotATask.xml");
        std::fs::write(&task_path, "<Configuration><Data/></Configuration>").expect("write");
        let tasks_root = dir.to_string_lossy().to_string();
        let win_dir = windows_dir();
        assert!(parse_task_xml(&task_path, &tasks_root, &win_dir, Probe::Images).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_task_xml_multiple_actions() {
        let xml = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Actions>
    <Exec>
      <Command>C:\first.exe</Command>
    </Exec>
    <Exec>
      <Command>C:\second.exe</Command>
      <Arguments>/q</Arguments>
    </Exec>
  </Actions>
</Task>"#;
        let dir = std::env::temp_dir().join(format!("tm-task-test-multi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let task_path = dir.join("Multi.xml");
        std::fs::write(&task_path, xml).expect("write task xml");
        let tasks_root = dir.to_string_lossy().to_string();
        let win_dir = windows_dir();

        let entry =
            parse_task_xml(&task_path, &tasks_root, &win_dir, Probe::Images).expect("should parse");
        // The first action is the primary command.
        assert_eq!(entry.command.as_deref(), Some(r"C:\first.exe"));
        // The second action is surfaced in the description.
        let desc = entry.description.as_deref().unwrap_or("");
        assert!(
            desc.contains("second.exe"),
            "additional actions in description: {desc}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_packed_catalog_item_extracts_protocol_name() {
        // Protocol catalog blob: 260-byte ANSI LibraryPath prefix, then
        // WSAPROTOCOL_INFOW. dwCatalogEntryId at blob offset 296 (260+36),
        // szProtocol at blob offset 376 (260+116).
        let mut blob = vec![0u8; 900];
        // ANSI LibraryPath at offset 0.
        let dll = b"C:\\Windows\\System32\\mswsock.dll\0";
        blob[..dll.len()].copy_from_slice(dll);
        // dwCatalogEntryId = 1001 at blob offset 296.
        blob[296..300].copy_from_slice(&1001u32.to_le_bytes());
        // szProtocol = "MSAFD Tcpip [TCP/IP]" at blob offset 376 (UTF-16LE).
        let name = "MSAFD Tcpip [TCP/IP]";
        let units: Vec<u16> = name.encode_utf16().collect();
        for (i, unit) in units.iter().enumerate() {
            let offset = 376 + i * 2;
            blob[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
        }

        let parsed = parse_packed_catalog_item(&blob, true).expect("should parse");
        assert_eq!(parsed.catalog_entry_id, Some(1001));
        assert_eq!(parsed.name.as_deref(), Some("MSAFD Tcpip [TCP/IP]"));
        assert_eq!(
            parsed.dll_path.as_deref(),
            Some(r"C:\Windows\System32\mswsock.dll")
        );
    }

    #[test]
    fn parse_packed_catalog_item_extracts_namespace_name() {
        // Namespace catalog blob: 260-byte ANSI LibraryPath prefix, then
        // WSANAMESPACE_INFOW. dwCatalogEntryId at blob offset 276 (260+16),
        // lpszIdentifier at blob offset 308 (260+48).
        let mut blob = vec![0u8; 900];
        // ANSI LibraryPath at offset 0.
        let dll = b"C:\\Windows\\System32\\winrnr.dll\0";
        blob[..dll.len()].copy_from_slice(dll);
        // dwCatalogEntryId = 2001 at blob offset 276.
        blob[276..280].copy_from_slice(&2001u32.to_le_bytes());
        // lpszIdentifier = "MSWSock" at blob offset 308 (UTF-16LE).
        let name = "MSWSock";
        let units: Vec<u16> = name.encode_utf16().collect();
        for (i, unit) in units.iter().enumerate() {
            let offset = 308 + i * 2;
            blob[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
        }

        let parsed = parse_packed_catalog_item(&blob, false).expect("should parse");
        assert_eq!(parsed.catalog_entry_id, Some(2001));
        assert_eq!(parsed.name.as_deref(), Some("MSWSock"));
        assert_eq!(
            parsed.dll_path.as_deref(),
            Some(r"C:\Windows\System32\winrnr.dll")
        );
    }

    #[test]
    fn parse_packed_catalog_item_rejects_tiny_blob() {
        assert!(parse_packed_catalog_item(&[0u8; 4], true).is_none());
        assert!(parse_packed_catalog_item(&[], true).is_none());
        assert!(parse_packed_catalog_item(&[0u8; 259], true).is_none());
    }

    #[test]
    fn unc_paths_never_reach_exists() {
        // Security regression test: a UNC path in any registry value must not
        // trigger an SMB probe via Path::exists(). The is_local_path guard
        // must reject UNC paths before any filesystem access.
        assert!(!authenticode::is_local_path(r"\\attacker\share\evil.dll"));
        assert!(!authenticode::is_local_path("//attacker/share/evil.dll"));
        assert!(authenticode::is_local_path(r"C:\Windows\System32\evil.dll"));
        assert!(authenticode::is_local_path(r"C:\Vendor\app.exe"));

        // resolve_image_path must return None for UNC paths without touching
        // the network.
        let win = windows_dir();
        assert_eq!(resolve_image_path(r"\\attacker\share\evil.dll", &win), None);
        assert_eq!(resolve_image_path("//attacker/share/evil.dll", &win), None);
    }

    #[test]
    fn decode_task_xml_handles_utf16le_bom() {
        // Task Scheduler files are UTF-16LE with BOM (FF FE).
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<Task version=\"1.2\"><Actions><Exec><Command>C:\\Vendor\\app.exe</Command></Exec></Actions></Task>";
        // Encode as UTF-16LE with BOM.
        let mut bytes = vec![0xFF, 0xFE];
        for unit in xml.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let decoded = decode_task_xml(&bytes).expect("should decode");
        assert!(decoded.contains("<Task"), "decoded: {decoded}");
        assert!(decoded.contains("app.exe"), "decoded: {decoded}");
        assert!(!decoded.starts_with('\u{feff}'), "BOM not stripped");
    }

    #[test]
    fn decode_task_xml_handles_utf8() {
        let xml = "<?xml version=\"1.0\"?><Task><Actions/></Task>";
        let decoded = decode_task_xml(xml.as_bytes()).expect("should decode");
        assert!(decoded.contains("<Task"), "decoded: {decoded}");
    }

    #[test]
    fn decode_task_xml_handles_utf8_bom() {
        let xml = "<?xml version=\"1.0\"?><Task><Actions/></Task>";
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(xml.as_bytes());
        let decoded = decode_task_xml(&bytes).expect("should decode");
        assert!(decoded.contains("<Task"), "decoded: {decoded}");
        assert!(!decoded.starts_with('\u{feff}'), "BOM not stripped");
    }

    #[test]
    fn decode_task_xml_rejects_empty() {
        assert!(decode_task_xml(&[]).is_none());
    }

    #[test]
    fn resolve_service_image_path_handles_system_root() {
        let win = windows_dir();
        // \SystemRoot\ prefix.
        let result =
            resolve_service_image_path(r"\SystemRoot\System32\svchost.exe -k netsvcs", &win);
        assert!(
            result.is_some(),
            "\\SystemRoot\\ path should resolve: {result:?}"
        );
        // Bare name resolves against System32.
        let result = resolve_service_image_path("svchost.exe", &win);
        assert!(result.is_some(), "bare name should resolve: {result:?}");
        // Empty string yields None.
        assert!(resolve_service_image_path("", &win).is_none());
    }

    /// Live read-only smoke test: the full scan completes and returns entries.
    /// Run explicitly on a Windows machine: `cargo test -p tm-platform autoruns -- --ignored`.
    #[test]
    #[ignore = "live Windows registry scan"]
    fn live_scan_returns_entries_within_budget() {
        let start = std::time::Instant::now();
        let entries = list_autoruns(&mut |_| {});
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "scan took {elapsed:?}"
        );
        assert!(!entries.is_empty(), "no autorun entries found");
        // Every entry has a stable id, a category and a location.
        let mut ids = HashSet::new();
        for entry in &entries {
            assert!(!entry.id.is_empty(), "entry without id: {entry:?}");
            assert!(
                !entry.location.is_empty(),
                "entry without location: {entry:?}"
            );
            assert!(ids.insert(&entry.id), "duplicate entry id: {}", entry.id);
        }
        // The Logon category is always populated on a real Windows machine.
        assert!(
            entries.iter().any(|e| e.category == AutorunCategory::Logon),
            "no Logon entries"
        );
        // Services and Drivers are always present on a real Windows machine.
        assert!(
            entries
                .iter()
                .any(|e| e.category == AutorunCategory::Services),
            "no Services entries"
        );
        assert!(
            entries
                .iter()
                .any(|e| e.category == AutorunCategory::Drivers),
            "no Drivers entries"
        );
    }

    /// Regression: the page stayed empty until the last of several hundred
    /// signatures was verified. The preview has every entry of the complete
    /// list, and none of it has waited for an image.
    #[test]
    fn the_preview_lists_the_entries_before_any_image_is_verified() {
        let mut previews = Vec::new();
        let complete = list_autoruns(&mut |entries| previews.push(entries));
        assert_eq!(previews.len(), 1);
        let preview = &previews[0];

        let verified = ["Microsoft", "Signed", "Unsigned"];
        assert!(!preview.is_empty());
        for entry in preview {
            assert!(
                !verified.contains(&entry.signature.as_str()),
                "{} was verified before the preview",
                entry.id
            );
        }
        assert!(
            complete
                .iter()
                .all(|entry| entry.signature != AutorunEntry::SIGNATURE_PENDING)
        );
        assert!(complete.iter().any(|entry| entry.signature == "Microsoft"));

        // Services and drivers come and go while the test runs; Winlogon and
        // KnownDLLs do not.
        let stable = |list: &[AutorunEntry]| -> Vec<String> {
            list.iter()
                .filter(|entry| {
                    matches!(
                        entry.category,
                        AutorunCategory::Winlogon | AutorunCategory::KnownDLLs
                    )
                })
                .map(|entry| entry.id.clone())
                .collect()
        };
        assert_eq!(stable(preview), stable(&complete));
    }

    #[test]
    fn an_image_behind_several_entries_is_read_once() {
        let entry = |path: Option<&str>, signature: &str| AutorunEntry {
            path: path.map(str::to_string),
            signature: signature.to_string(),
            ..Default::default()
        };
        let pending = AutorunEntry::SIGNATURE_PENDING;
        let images = pending_images(&[
            entry(Some(r"C:\Windows\svchost.exe"), pending),
            entry(Some(r"c:\windows\SVCHOST.EXE"), pending),
            entry(Some(r"C:\b.dll"), pending),
            entry(Some(r"\\server\share\c.dll"), "Unknown"),
            entry(None, "Unknown"),
        ]);
        assert_eq!(images, [r"C:\Windows\svchost.exe", r"C:\b.dll"]);
    }
}
