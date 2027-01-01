//! Advanced autoruns scanner: autostart extensibility points beyond the basic
//! Run keys, modelled after Sysinternals Autoruns. Phase 1 covers Winlogon,
//! IFEO, AppInit DLLs, KnownDLLs, LSA providers, Network providers, Print
//! monitors, and Explorer shell extensions; the existing Run-key/Startup-folder
//! scan ([`super::startup`]) supplies the `Logon` category.
//!
//! Every file access for metadata (version query AND signature verification)
//! goes through [`probe_meta`], behind the same local-path guard as the driver
//! list, so a UNC path in any of these keys can never trigger an SMB probe.
//! Both components cache process-wide on their own ([`super::version`] by
//! path, [`super::authenticode`] by path + file stamp), so repeated scans of
//! an unchanged system perform no file I/O.

use std::collections::HashSet;

use tm_core::model::{AutorunCategory, AutorunEntry};

use super::authenticode::{self, SignatureStatus};
use super::win32::api::GetWindowsDirectoryW;
use super::win32::registry::{self, Key, LOCAL_MACHINE, Type};
use super::{startup, version};

/// More values or subkeys than this in one key are not autorun entries.
const MAX_ITEMS: usize = 200;

const WINLOGON_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
const IFEO_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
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
const BHO_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Browser Helper Objects";
const CLSID_KEY: &str = r"SOFTWARE\Classes\CLSID";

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

/// Version metadata and signature status for one image file.
///
/// Single choke point for reading autorun image files: every file access for
/// this feature happens here, behind the same local-path guard as the driver
/// list, so a UNC path can never trigger an SMB probe. The path itself stays
/// visible in the UI; only metadata is withheld.
fn probe_meta(path: &str) -> (Option<String>, Option<String>, String) {
    if path.is_empty() || !authenticode::is_local_path(path) {
        return (None, None, signature_str(SignatureStatus::Unknown));
    }
    let [description, publisher] = version::query(path);
    let signature = signature_str(authenticode::verify_file_signature(path));
    let description = (!description.is_empty()).then_some(description);
    let publisher = (!publisher.is_empty()).then_some(publisher);
    (description, publisher, signature)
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
        let end = trimmed
            .find(char::is_whitespace)
            .unwrap_or(trimmed.len());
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
    if std::path::Path::new(&expanded).exists() {
        return Some(expanded);
    }
    // A bare DLL/EXE name lives in System32.
    if !expanded.contains('\\') && !expanded.contains('/') && !expanded.contains(':') {
        let system32 = format!(r"{win_dir}\System32\{expanded}");
        if std::path::Path::new(&system32).exists() {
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
    let Ok(key) = hive.open(path) else {
        return Vec::new();
    };
    let Ok(keys) = key.keys() else {
        return Vec::new();
    };
    keys.take(MAX_ITEMS).collect()
}

/// Enumerate the values of `path` under `hive` as `(name, text)` pairs,
/// capped at [`MAX_ITEMS`].
fn enum_values(hive: &Key, path: &str) -> Vec<(String, String)> {
    let Ok(key) = hive.open(path) else {
        return Vec::new();
    };
    let Ok(values) = key.values() else {
        return Vec::new();
    };
    values
        .take(MAX_ITEMS)
        .filter_map(|(name, value)| {
            let text = match value.ty() {
                Type::String | Type::ExpandString => registry::decode(&value),
                _ => return None,
            };
            Some((name, text))
        })
        .collect()
}

/// Resolve the file behind a CLSID key's `InProcServer32`/`LocalServer32`
/// default value, for shell-extension entries that only name a CLSID.
fn resolve_clsid_path(clsid: &str, win_dir: &str) -> Option<String> {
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
            if std::path::Path::new(&expanded).exists() {
                return Some(expanded);
            }
        }
    }
    None
}

/// Look up the display name of a CLSID key (its default value).
fn clsid_display_name(clsid: &str) -> Option<String> {
    let subkey = format!(r"{CLSID_KEY}\{clsid}");
    let key = LOCAL_MACHINE.open(&subkey).ok()?;
    read_text(&key, "").filter(|s| !s.is_empty())
}

// ------------------------------------------------------------------ scanners

/// Winlogon values: Userinit, Shell, Notify, GinaDLL, UIHost, System.
/// Userinit and Shell can hold comma-separated lists.
fn scan_winlogon(win_dir: &str, out: &mut Vec<AutorunEntry>) {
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
                .map(probe_meta)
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
            .map(probe_meta)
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
fn scan_ifeo(win_dir: &str, out: &mut Vec<AutorunEntry>) {
    for exe_name in enum_subkeys(LOCAL_MACHINE, IFEO_KEY) {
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
                .map(probe_meta)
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
                description: Some(description.unwrap_or_else(|| {
                    "IFEO Debugger hijack: this command runs instead of the image".to_string()
                })),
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
                    .map(probe_meta)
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

        // GlobalFlag / MitigationOptions / UseFilter: DWORD flags, shown as
        // one entry per image when any of them is set.
        let global_flag = read_dword(&key, "GlobalFlag");
        let mitigation = read_text(&key, "MitigationOptions");
        let use_filter = read_dword(&key, "UseFilter");
        if global_flag.is_some() || mitigation.is_some() || use_filter.is_some() {
            let mut flags = Vec::new();
            if let Some(flag) = global_flag {
                flags.push(format!("GlobalFlag=0x{flag:x}"));
            }
            if let Some(m) = mitigation {
                flags.push(format!("MitigationOptions={m}"));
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
fn scan_appinit(win_dir: &str, out: &mut Vec<AutorunEntry>) {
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
            .map(probe_meta)
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
        // Gate state overrides the file description: a disabled AppInit list
        // means none of these DLLs load regardless of what the file is.
        let desc = if !load_enabled {
            Some("LoadAppInit_DLLs=0: AppInit DLLs are currently disabled".to_string())
        } else if require_signed {
            Some("RequireSignedAppInit_DLLs=1: only signed DLLs load".to_string())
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

/// KnownDLLs: every value maps a DLL name to its path. Entries outside
/// System32 are flagged — a KnownDLL outside the system directory is a
/// classic persistence/hijack location.
fn scan_known_dlls(win_dir: &str, out: &mut Vec<AutorunEntry>) {
    let system32 = format!(r"{win_dir}\System32").to_ascii_lowercase();
    for (name, path_text) in enum_values(LOCAL_MACHINE, KNOWN_DLLS_KEY) {
        let expanded = expand_system_root(&expand_env_vars(&path_text), win_dir);
        let path = if std::path::Path::new(&expanded).exists() {
            Some(expanded.clone())
        } else {
            resolve_image_path(&path_text, win_dir)
        };
        let (description, publisher, signature) = path
            .as_deref()
            .map(probe_meta)
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
        let outside_system32 = !expanded.to_ascii_lowercase().starts_with(&system32);
        let description = if outside_system32 {
            Some(format!(
                "KnownDLL outside System32: {expanded}",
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
fn scan_lsa(win_dir: &str, out: &mut Vec<AutorunEntry>) {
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
                .map(probe_meta)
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
/// order; each provider's DLL lives under `...\NetworkProvider\<name>`.
fn scan_network_providers(win_dir: &str, out: &mut Vec<AutorunEntry>) {
    let Ok(key) = LOCAL_MACHINE.open(NETWORK_PROVIDER_ORDER_KEY) else {
        return;
    };
    let Some(order) = read_text(&key, "ProviderOrder") else {
        return;
    };
    for provider in split_list(&order) {
        // The provider's own key holds its display name and DLL path.
        let provider_key = format!(r"SYSTEM\CurrentControlSet\Control\NetworkProvider\{provider}");
        let mut display = provider.clone();
        let mut path = None;
        if let Ok(pk) = LOCAL_MACHINE.open(&provider_key) {
            if let Some(name) = read_text(&pk, "DisplayName") {
                display = name;
            }
            if let Some(dll) = read_text(&pk, "ProviderPath") {
                path = resolve_image_path(&dll, win_dir);
            }
        }
        let (description, publisher, signature) = path
            .as_deref()
            .map(probe_meta)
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
fn scan_print(win_dir: &str, out: &mut Vec<AutorunEntry>) {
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
                .map(probe_meta)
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
fn scan_explorer(win_dir: &str, out: &mut Vec<AutorunEntry>) {
    // ShellExecuteHooks: values are CLSID -> description.
    for (clsid, description) in enum_values(LOCAL_MACHINE, SHELL_EXECUTE_HOOKS_KEY) {
        let path = resolve_clsid_path(&clsid, win_dir);
        let (desc, publisher, signature) = path
            .as_deref()
            .map(probe_meta)
            .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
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
                .map(probe_meta)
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

// ------------------------------------------------------------------ entry point

/// Scan every Phase 1 autostart extensibility point and return all entries,
/// sorted by category then name. The `Logon` category comes from the existing
/// Run-key/Startup-folder scan.
pub fn list_autoruns() -> Vec<AutorunEntry> {
    let win_dir = windows_dir();
    let mut out = Vec::new();

    // Logon: reuse the existing Run-key + Startup-folder scan.
    for item in startup::list_startup() {
        let path = startup::command_target(&item.command);
        let (description, publisher, signature) = path
            .as_deref()
            .map(probe_meta)
            .unwrap_or((None, item.publisher.clone(), signature_str(SignatureStatus::Unknown)));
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

    scan_winlogon(&win_dir, &mut out);
    scan_ifeo(&win_dir, &mut out);
    scan_appinit(&win_dir, &mut out);
    scan_known_dlls(&win_dir, &mut out);
    scan_lsa(&win_dir, &mut out);
    scan_network_providers(&win_dir, &mut out);
    scan_print(&win_dir, &mut out);
    scan_explorer(&win_dir, &mut out);

    // Deduplicate by id (a value reachable through two scan paths must not
    // appear twice) and sort by category order, then name.
    let mut seen = HashSet::new();
    out.retain(|entry| seen.insert(entry.id.clone()));
    out.sort_by(|a, b| {
        let cat_a = AutorunCategory::PHASE1
            .iter()
            .position(|c| *c == a.category)
            .unwrap_or(usize::MAX);
        let cat_b = AutorunCategory::PHASE1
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
            vec!["a.dll".to_string(), "b.dll".to_string(), "c.dll".to_string()]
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
        let keys: HashSet<&str> = AutorunCategory::PHASE1
            .iter()
            .map(|c| c.as_str())
            .collect();
        assert_eq!(keys.len(), AutorunCategory::PHASE1.len());
    }

    /// Live read-only smoke test: the full scan completes and returns entries.
    /// Run explicitly on a Windows machine: `cargo test -p tm-platform autoruns -- --ignored`.
    #[test]
    #[ignore = "live Windows registry scan"]
    fn live_scan_returns_entries_within_budget() {
        let start = std::time::Instant::now();
        let entries = list_autoruns();
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "scan took {elapsed:?}"
        );
        assert!(!entries.is_empty(), "no autorun entries found");
        // Every entry has a stable id, a category and a location.
        let mut ids = HashSet::new();
        for entry in &entries {
            assert!(!entry.id.is_empty(), "entry without id: {entry:?}");
            assert!(!entry.location.is_empty(), "entry without location: {entry:?}");
            assert!(
                ids.insert(&entry.id),
                "duplicate entry id: {}",
                entry.id
            );
        }
        // The Logon category is always populated on a real Windows machine.
        assert!(
            entries
                .iter()
                .any(|e| e.category == AutorunCategory::Logon),
            "no Logon entries"
        );
    }
}
