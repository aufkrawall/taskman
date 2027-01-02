//! Advanced autoruns scanner: every place from which Windows starts programs or
//! loads modules by itself, modelled after Sysinternals Autoruns.
//!
//! Places whose entries share one form are in the tables of
//! [`super::autoruns_places`]; this module reads them and the entries with a
//! form of their own. The Run keys, Startup folders and packaged apps come from
//! [`super::startup`]. Entries that are switched off are listed too, see
//! [`super::autoruns_switch`].
//!
//! Every file access for metadata (version query AND signature verification)
//! goes through [`Probe::meta`], behind the same local-path guard as the driver
//! list, so a UNC path in any of these keys can never trigger an SMB probe.
//! Both components cache process-wide on their own ([`super::version`] by
//! path, [`super::authenticode`] by path + file stamp), so repeated scans of
//! an unchanged system perform no file I/O.

use std::collections::{HashMap, HashSet};

use tm_core::i18n::{self, K};
use tm_core::model::{AutorunCategory, AutorunEntry, AutorunSwitch};

use super::authenticode::{self, SignatureStatus};
use super::autoruns_places::{
    Hive, Image, LISTS, PENDING_FILE_RENAME_VALUES, PLACES, Part, Place, SESSION_MANAGER,
};
use super::autoruns_switch::{self, DISABLED};
use super::scheduled_tasks::{TaskAction, TaskDefinition};
use super::win32::api::GetWindowsDirectoryW;
use super::win32::registry::{self, CURRENT_USER, Key, LOCAL_MACHINE, Type};
use super::win32::wmi;
use super::{drivers, startup, version};

/// More values or subkeys than this in one key are not autorun entries.
const MAX_ITEMS: usize = 1024;

pub(super) const IFEO_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
const KNOWN_DLLS_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs";
const CLSID_KEY: &str = r"SOFTWARE\Classes\CLSID";
const CLSID_32_KEY: &str = r"SOFTWARE\Classes\Wow6432Node\CLSID";
const WINSOCK_PROTOCOL_CATALOG_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\Protocol_Catalog9\Catalog_Entries";
const WINSOCK_PROTOCOL_CATALOG64_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\Protocol_Catalog9\Catalog_Entries64";
pub(super) const WINSOCK_NAMESPACE_CATALOG_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\NameSpace_Catalog5\Catalog_Entries";
pub(super) const WINSOCK_NAMESPACE_CATALOG64_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\WinSock2\Parameters\NameSpace_Catalog5\Catalog_Entries64";
pub(super) const SERVICES_KEY: &str = r"SYSTEM\CurrentControlSet\Services";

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
        if !std::path::Path::new(path).is_file() {
            return (None, None, signature_str(SignatureStatus::Unknown));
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
/// variables, `rundll32.exe dll,entry` targets, unquoted paths containing
/// spaces (Windows `CreateProcessW` prefix search), and bare file names
/// resolved against System32 / SysWOW64 / Windows.
fn resolve_image_path(raw: &str, win_dir: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let is_local_file = |candidate: &str| {
        authenticode::is_local_path(candidate) && std::path::Path::new(candidate).is_file()
    };
    // Split off the leading token, keeping track of how many bytes of
    // `trimmed` it consumed (quotes included) so the rundll32 case can find
    // the remainder.
    let (first_token, consumed, was_quoted) = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.find('"') {
            Some(end) => (rest[..end].to_string(), end + 2, true),
            None => (rest.to_string(), trimmed.len(), true),
        }
    } else {
        let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        (trimmed[..end].to_string(), end, false)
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
    let expanded = expand_system_root(&expand_env_vars(&candidate), win_dir);
    if is_local_file(&expanded) {
        return Some(expanded);
    }
    // Unquoted command lines with spaces (e.g. `C:\ProgramData\Microsoft\Windows
    // Defender\Platform\...\MpCmdRun.exe -IdleTask`): walk whitespace boundaries
    // like Windows `CreateProcessW` instead of stopping at a directory prefix.
    if !was_quoted && !lower.ends_with("rundll32.exe") && !lower.ends_with("rundll32") {
        let full_expanded = expand_system_root(&expand_env_vars(trimmed), win_dir);
        if is_local_file(&full_expanded) {
            return Some(full_expanded);
        }
        for (idx, ch) in full_expanded.char_indices() {
            if ch.is_whitespace() && idx > 0 {
                let prefix = &full_expanded[..idx];
                if is_local_file(prefix) {
                    return Some(prefix.to_string());
                }
            }
        }
    }
    // A bare DLL/EXE name lives in System32, SysWOW64 (32-bit codecs/shell),
    // or directly under Windows (explorer.exe, regedit.exe).
    if !expanded.contains('\\') && !expanded.contains('/') && !expanded.contains(':') {
        let candidates = if expanded.contains('.') {
            vec![
                format!(r"{win_dir}\System32\{expanded}"),
                format!(r"{win_dir}\SysWOW64\{expanded}"),
                format!(r"{win_dir}\{expanded}"),
            ]
        } else {
            vec![
                format!(r"{win_dir}\System32\{expanded}"),
                format!(r"{win_dir}\System32\{expanded}.exe"),
                format!(r"{win_dir}\SysWOW64\{expanded}.exe"),
                format!(r"{win_dir}\{expanded}.exe"),
            ]
        };
        for path in candidates {
            if is_local_file(&path) {
                return Some(path);
            }
        }
    }
    None
}

/// Replace a leading `%SystemRoot%`, `\SystemRoot\`, `System32\`, or
/// `SysWOW64\` with the real Windows directory; other variables go through
/// [`expand_env_vars`].
fn expand_system_root(s: &str, win_dir: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("%systemroot%\\") {
        return format!(r"{win_dir}\{}", &s[13..]);
    }
    if lower.starts_with("\\systemroot\\") {
        return format!(r"{win_dir}\{}", &s[12..]);
    }
    if lower.starts_with("system32\\") || lower.starts_with("syswow64\\") {
        return format!(r"{win_dir}\{s}");
    }
    s.to_string()
}

/// Read a registry value as text, whatever string type it carries.
fn read_text(key: &Key, name: &str) -> Option<String> {
    let value = key.get_value(name).ok()?;
    match value.ty() {
        Type::String | Type::ExpandString => Some(registry::decode(&value)),
        _ => None,
    }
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

/// The registrations of a class: for everybody, for 32-bit programs, for the
/// user.
fn class_keys(clsid: &str) -> impl Iterator<Item = (Hive, String)> {
    let clsid = normalize_clsid(clsid);
    [
        (Hive::Machine, CLSID_KEY),
        (Hive::Machine, CLSID_32_KEY),
        (Hive::User, CLSID_KEY),
    ]
    .into_iter()
    .map(move |(hive, key)| (hive, format!(r"{key}\{clsid}")))
}

/// The command behind the class registered at `path`.
fn class_server(hive: &Key, path: &str) -> Option<String> {
    ["InProcServer32", "LocalServer32"]
        .into_iter()
        .find_map(|server| {
            let key = hive.open(format!(r"{path}\{server}")).ok()?;
            read_text(&key, "").filter(|text| !text.trim().is_empty())
        })
}

/// The file behind a command or path: the whole string first (for unquoted
/// paths with spaces), then command-line token resolution.
fn image_of(text: &str, win_dir: &str) -> Option<String> {
    let whole = expand_system_root(&expand_env_vars(text.trim()), win_dir);
    if authenticode::is_local_path(&whole) && std::path::Path::new(&whole).is_file() {
        return Some(whole);
    }
    resolve_image_path(text, win_dir)
}

/// Resolve the file behind a Windows service name (`ServiceDll` first, then
/// `ImagePath`). Used for COM `AppID\LocalService` handlers.
fn resolve_service_name_path(service_name: &str, win_dir: &str) -> Option<String> {
    let subkey = format!(r"{SERVICES_KEY}\{service_name}");
    let key = LOCAL_MACHINE.open(&subkey).ok()?;
    if let Some(dll) = service_dll(&subkey, &key)
        && let Some(path) = image_of(&dll, win_dir)
    {
        return Some(path);
    }
    let image_path = read_text(&key, "ImagePath")?;
    resolve_service_image_path(&image_path, win_dir)
}

/// Resolve the file behind a class id: `InProcServer32`/`LocalServer32` first,
/// then `AppID -> LocalService` for service-hosted Windows COM tasks (e.g.
/// `StartComponentCleanup` / `TrustedInstaller`, `LanguageOverlayServer`).
fn resolve_clsid_path(clsid: &str, win_dir: &str) -> Option<String> {
    class_keys(clsid).find_map(|(hive, path)| {
        if let Some(server) = class_server(hive.key(), &path)
            && let Some(file) = image_of(&server, win_dir)
        {
            return Some(file);
        }
        let clsid_key = hive.key().open(&path).ok()?;
        let app_id = read_text(&clsid_key, "AppID")?;
        let app_id = normalize_clsid(&app_id);
        let app_key = LOCAL_MACHINE
            .open(format!(r"SOFTWARE\Classes\AppID\{app_id}"))
            .ok()?;
        let service_name = read_text(&app_key, "LocalService")?;
        resolve_service_name_path(&service_name, win_dir)
    })
}

/// Look up the display name of a class (its default value).
fn clsid_display_name(clsid: &str) -> Option<String> {
    class_keys(clsid).find_map(|(hive, path)| {
        read_text(&hive.key().open(path).ok()?, "").filter(|name| !name.is_empty())
    })
}

/// What a scanner knows about an entry before its image is read.
struct Found<'a> {
    id: String,
    category: AutorunCategory,
    name: String,
    path: Option<String>,
    command: Option<String>,
    enabled: bool,
    location: String,
    /// Shown when the image has no description.
    description: Option<&'a str>,
}

impl Found<'_> {
    fn into_entry(self, probe: Probe) -> AutorunEntry {
        let (description, publisher, signature) = match &self.path {
            Some(path) => probe.meta(path),
            None => (None, None, signature_str(SignatureStatus::Unknown)),
        };
        AutorunEntry {
            id: self.id,
            category: self.category,
            name: self.name,
            path: self.path,
            command: self.command,
            publisher,
            signature,
            enabled: self.enabled,
            location: self.location,
            description: description.or_else(|| self.description.map(str::to_string)),
            switch: AutorunSwitch::default(),
        }
    }
}

// ------------------------------------------------------------------ scanners

/// The entries of every [`Place`].
fn scan_places(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    for place in PLACES.iter() {
        for (key, moved) in [
            (place.key.clone(), false),
            (format!(r"{}\{DISABLED}", place.key), true),
        ] {
            scan_place(place, &key, moved, win_dir, probe, out);
        }
    }
}

/// Windows gives a 32-bit program SysWOW64 where it asks for System32.
fn image_for_32_bit(path: String, win_dir: &str) -> String {
    let system = format!(r"{win_dir}\System32\");
    match path.get(..system.len()) {
        Some(start) if start.eq_ignore_ascii_case(&system) => {
            let other = format!(r"{win_dir}\SysWOW64\{}", &path[system.len()..]);
            if std::path::Path::new(&other).is_file() {
                other
            } else {
                path
            }
        }
        _ => path,
    }
}

/// The entries of `place` in `key`, which is the place itself or its subkey
/// with the entries that were moved away.
fn scan_place(
    place: &Place,
    key: &str,
    moved: bool,
    win_dir: &str,
    probe: Probe,
    out: &mut Vec<AutorunEntry>,
) {
    let hive = place.hive.key();
    let for_32_bit = place.key.contains("Wow6432Node");
    let mut add = |name: &str,
                   shown: &str,
                   path: Option<String>,
                   command: String,
                   on: bool,
                   about: Option<&str>| {
        let path = path.map(|path| {
            if for_32_bit {
                image_for_32_bit(path, win_dir)
            } else {
                path
            }
        });
        let found = Found {
            id: place.id(name),
            category: place.category,
            name: if place.label.is_empty() {
                shown.to_string()
            } else {
                format!("{}: {shown}", place.label)
            },
            path,
            command: Some(command),
            enabled: on && !moved,
            location: place.location(),
            description: about,
        };
        out.push(found.into_entry(probe));
    };
    let class_name =
        |clsid: &str, other: &str| clsid_display_name(clsid).unwrap_or_else(|| other.to_string());

    if place.part != Part::Subkeys {
        for (name, text) in enum_values(hive, key) {
            let wanted = match place.part {
                Part::Named(names) => names.iter().any(|n| n.eq_ignore_ascii_case(&name)),
                _ => !name.is_empty(),
            };
            if !wanted {
                continue;
            }
            if place.image == Image::Name {
                let shown = class_name(&name, if text.is_empty() { &name } else { &text });
                let path = resolve_clsid_path(&name, win_dir);
                add(&name, &shown, path, name.clone(), true, Some(&text));
            } else if !text.trim().is_empty() {
                add(&name, &name, image_of(&text, win_dir), text, true, None);
            }
        }
        return;
    }

    for name in enum_subkeys(hive, key) {
        if name.eq_ignore_ascii_case(DISABLED) {
            continue;
        }
        let path = format!(r"{key}\{name}");
        let Ok(subkey) = hive.open(&path) else {
            continue;
        };
        let text = |value: &str| read_text(&subkey, value).filter(|text| !text.trim().is_empty());
        let on = place
            .flag
            .is_none_or(|(flag, off)| read_dword(&subkey, flag) != Some(off));
        match place.image {
            Image::SubText(values) => {
                let Some(command) = values.iter().find_map(|value| text(value)) else {
                    continue;
                };
                let image = image_of(&command, win_dir).or_else(|| {
                    // Print processors have a folder of their own.
                    let file = format!(r"{win_dir}\System32\spool\prtprocs\x64\{command}");
                    (!command.contains(['\\', '/', ':']) && std::path::Path::new(&file).is_file())
                        .then_some(file)
                });
                let shown = if name.starts_with(['{', '>']) {
                    text("").unwrap_or_else(|| name.clone())
                } else {
                    name.clone()
                };
                add(&name, &shown, image, command, on, None);
            }
            Image::Override => {
                let Some(command) = class_server(hive, &path) else {
                    continue;
                };
                let replaces = class_keys(&name)
                    .filter(|(hive, _)| *hive == Hive::Machine)
                    .find_map(|(hive, path)| class_server(hive.key(), &path))
                    .is_some_and(|machine| {
                        image_of(&machine, win_dir).map(|image| image.to_lowercase())
                            != image_of(&command, win_dir).map(|image| image.to_lowercase())
                    });
                if replaces {
                    let shown = text("").unwrap_or_else(|| class_name(&name, &name));
                    add(
                        &name,
                        &shown,
                        image_of(&command, win_dir),
                        command,
                        on,
                        None,
                    );
                }
            }
            Image::AddIn => {
                let class = [LOCAL_MACHINE, CURRENT_USER].into_iter().find_map(|hive| {
                    let key = hive.open(format!(r"SOFTWARE\Classes\{name}\CLSID")).ok()?;
                    read_text(&key, "")
                });
                let image = text("FileName")
                    .and_then(|file| image_of(&file, win_dir))
                    .or_else(|| resolve_clsid_path(&class?, win_dir));
                let shown = text("FriendlyName").unwrap_or_else(|| name.clone());
                let about = text("Description");
                add(&name, &shown, image, name.clone(), on, about.as_deref());
            }
            Image::Text | Image::Name | Image::NameOrDefault | Image::SubClass(_) => {
                let class = match place.image {
                    Image::SubClass(value) => text(value),
                    Image::NameOrDefault if !name.starts_with('{') => text(""),
                    _ => None,
                }
                .unwrap_or_else(|| name.clone());
                let class = normalize_clsid(&class);
                let shown = match place.image {
                    // What a protocol or a filter is for says more than the
                    // class that handles it.
                    Image::SubClass(_) => text("FriendlyName").unwrap_or_else(|| name.clone()),
                    _ => class_name(&class, text("").as_deref().unwrap_or(&name)),
                };
                let image = resolve_clsid_path(&class, win_dir);
                add(&name, &shown, image, class, on, None);
            }
        }
    }
}

/// The items of every [`super::autoruns_places::ListPlace`].
fn scan_lists(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    for list in LISTS {
        for (item, enabled) in autoruns_switch::list_items(LOCAL_MACHINE, list.key, list.value) {
            let mut name = format!("{}: {item}", list.value);
            let mut path = None;
            let mut about = None;
            match list.category {
                AutorunCategory::NetworkProviders => {
                    // The list has service names; the rest is at the service.
                    let key = format!(r"{SERVICES_KEY}\{item}\NetworkProvider");
                    name.clone_from(&item);
                    if let Ok(key) = LOCAL_MACHINE.open(key) {
                        name = read_text(&key, "Name").unwrap_or(name);
                        path =
                            read_text(&key, "ProviderPath").and_then(|dll| image_of(&dll, win_dir));
                    }
                }
                AutorunCategory::BootExecute => {
                    // `autocheck` is the kind of the command, not a program.
                    let command = item.strip_prefix("autocheck ").unwrap_or(&item);
                    let program = command.split_whitespace().next().unwrap_or_default();
                    path = image_of(program, win_dir)
                        .or_else(|| image_of(&format!("{program}.exe"), win_dir));
                }
                AutorunCategory::AppInitDLLs => {
                    name.clone_from(&item);
                    path = image_of(&item, win_dir);
                    let number =
                        |value| registry::dword(LOCAL_MACHINE, list.key, value).unwrap_or(0);
                    if number("LoadAppInit_DLLs") == 0 {
                        about = Some(i18n::tr(K::AutorunsDescAppinitDisabled));
                    } else if number("RequireSignedAppInit_DLLs") != 0 {
                        about = Some(i18n::tr(K::AutorunsDescAppinitRequireSigned));
                    }
                }
                // LSA names its packages without the extension.
                _ => {
                    path = image_of(&item, win_dir)
                        .or_else(|| image_of(&format!("{item}.dll"), win_dir));
                }
            }
            let found = Found {
                id: list.id(&item),
                category: list.category,
                name,
                path,
                command: Some(item),
                enabled,
                location: format!(r"HKLM\{}", list.key),
                description: None,
            };
            let mut entry = found.into_entry(probe);
            // That none of the DLLs load matters more than what they are.
            if let Some(about) = about {
                entry.description = Some(about.to_string());
            }
            out.push(entry);
        }
    }
}

/// Strip optional `smss.exe` flags (`*1`, etc.) and `\??\` / `\\?\` NT
/// object-manager prefixes (turning `\??\UNC\...` and `\\?\UNC\...` into
/// standard `\\...` UNC paths) so paths are readable and properly classified
/// by `authenticode::is_local_path`.
fn strip_nt_prefix(raw: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = if let Some(after_star) = raw.strip_prefix('*') {
        let rest = after_star.trim_start_matches(|c: char| c.is_ascii_digit());
        if rest.starts_with(r"\??\") || rest.starts_with(r"\\?\") {
            rest
        } else {
            raw
        }
    } else {
        raw
    };
    let rest = trimmed
        .strip_prefix(r"\??\")
        .or_else(|| trimmed.strip_prefix(r"\\?\"))
        .unwrap_or(trimmed);
    if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(r"UNC\") {
        std::borrow::Cow::Owned(format!(r"\\{}", &rest[4..]))
    } else {
        std::borrow::Cow::Borrowed(rest)
    }
}

/// One entry from `PendingFileRenameOperations` / `PendingFileRenameOperations2`.
fn pending_rename_entry(
    value: &str,
    raw_src: &str,
    raw_dst: &str,
    enabled: bool,
    probe: Probe,
) -> AutorunEntry {
    let dos_src = strip_nt_prefix(raw_src);
    let leaf = dos_src
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(dos_src.as_ref());
    let (command, fallback_desc) = if raw_dst.is_empty() {
        (
            format!("Delete {dos_src}"),
            i18n::tr(K::AutorunsDescPendingDelete),
        )
    } else if let Some(rest) = raw_dst.strip_prefix('!') {
        let dos_dst = strip_nt_prefix(rest);
        (
            format!("{dos_src} -> {dos_dst}"),
            i18n::tr(K::AutorunsDescPendingReplace),
        )
    } else {
        let dos_dst = strip_nt_prefix(raw_dst);
        (
            format!("{dos_src} -> {dos_dst}"),
            i18n::tr(K::AutorunsDescPendingRename),
        )
    };
    let name = format!("{value}: {leaf}");
    let path = authenticode::is_local_path(&dos_src).then(|| dos_src.into_owned());
    Found {
        id: autoruns_switch::pending_rename_id(value, raw_src, raw_dst),
        category: AutorunCategory::BootExecute,
        name,
        path,
        command: Some(command),
        enabled,
        location: format!(r"HKLM\{SESSION_MANAGER}\{value}"),
        description: Some(fallback_desc),
    }
    .into_entry(probe)
}

/// Pending boot-time file deletions and renames queued via
/// `MoveFileExW(..., MOVEFILE_DELAY_UNTIL_REBOOT)` and executed by `smss.exe`.
fn scan_pending_file_renames(probe: Probe, out: &mut Vec<AutorunEntry>) {
    for value in PENDING_FILE_RENAME_VALUES {
        for ((src, dst), enabled) in
            autoruns_switch::pending_rename_items(LOCAL_MACHINE, SESSION_MANAGER, value)
        {
            out.push(pending_rename_entry(value, &src, &dst, enabled, probe));
        }
    }
}

/// Scripts of the group policy. The policy brings them back, so they cannot be
/// switched here.
fn scan_policy_scripts(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Group Policy\Scripts";
    for hive in [Hive::Machine, Hive::User] {
        for event in ["Startup", "Shutdown", "Logon", "Logoff"] {
            let event_key = format!(r"{KEY}\{event}");
            for policy in enum_subkeys(hive.key(), &event_key) {
                let policy_key = format!(r"{event_key}\{policy}");
                for number in enum_subkeys(hive.key(), &policy_key) {
                    let path = format!(r"{policy_key}\{number}");
                    let Ok(key) = hive.key().open(&path) else {
                        continue;
                    };
                    let Some(script) = read_text(&key, "Script") else {
                        continue;
                    };
                    let arguments = read_text(&key, "Parameters").unwrap_or_default();
                    let found = Found {
                        id: format!(r"policy_script:{}\{path}", hive.short()),
                        category: AutorunCategory::Logon,
                        name: format!("{event}: {script}"),
                        path: image_of(&script, win_dir),
                        command: Some(format!("{script} {arguments}").trim_end().to_string()),
                        enabled: true,
                        location: format!(r"{}\{event_key}", hive.short()),
                        description: None,
                    };
                    out.push(found.into_entry(probe));
                }
            }
        }
    }
}

/// PowerShell profiles: scripts every PowerShell window runs first.
fn scan_profiles(probe: Probe, out: &mut Vec<AutorunEntry>) {
    for (index, profile) in autoruns_switch::profiles().iter().enumerate() {
        let enabled = profile.path.is_file();
        let file = if enabled {
            profile.path.clone()
        } else {
            profile.disabled_path()
        };
        let Some(folder) = profile.path.parent().filter(|_| file.is_file()) else {
            continue;
        };
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let file = file.to_string_lossy().into_owned();
        let found = Found {
            id: format!("profile:{index}"),
            category: AutorunCategory::Logon,
            name: format!("PowerShell: {name}"),
            path: Some(file.clone()),
            command: Some(file),
            enabled,
            location: folder.to_string_lossy().into_owned(),
            description: None,
        };
        out.push(found.into_entry(probe));
    }
}

/// Programs and scripts that WMI runs when an event occurs.
fn scan_wmi(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let consumers = match wmi::event_consumers() {
        Ok(consumers) => consumers,
        Err(error) => {
            tracing::debug!(%error, "WMI event consumers are not readable");
            return;
        }
    };
    for consumer in consumers {
        let found = Found {
            id: format!("wmi:{}:{}", consumer.class, consumer.name),
            category: AutorunCategory::Wmi,
            name: consumer.name,
            path: image_of(&consumer.command, win_dir),
            command: Some(consumer.command),
            enabled: true,
            location: format!(r"root\subscription:{}", consumer.class),
            description: None,
        };
        out.push(found.into_entry(probe));
    }
}

/// Scheduled tasks with at least one action.
fn scan_tasks(tasks: &[TaskDefinition], win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    out.extend(
        tasks
            .iter()
            .filter_map(|task| task_entry(task, win_dir, probe)),
    );
}

/// The entry of a task. Its first action stands for it; the others are in the
/// description.
fn task_entry(task: &TaskDefinition, win_dir: &str, probe: Probe) -> Option<AutorunEntry> {
    let text = |action: &TaskAction| match action {
        TaskAction::Program { command, arguments } => {
            format!("{command} {arguments}").trim_end().to_string()
        }
        TaskAction::Class(class) => format!("COM:{class}"),
    };
    let (first, others) = task.actions.split_first()?;
    let folder = task.path.rsplit_once('\\').map_or("", |(folder, _)| folder);
    let found = Found {
        id: format!("scheduled_task:{}", task.path),
        category: AutorunCategory::ScheduledTasks,
        name: task.path.clone(),
        path: match first {
            TaskAction::Program { command, .. } => image_of(command.trim_matches('"'), win_dir),
            TaskAction::Class(class) => resolve_clsid_path(class, win_dir),
        },
        command: Some(text(first)),
        enabled: task.enabled,
        location: format!(r"{win_dir}\System32\Tasks\{folder}"),
        description: None,
    };
    let mut entry = found.into_entry(probe);
    let mut about = Vec::new();
    if let Some(author) = &task.author {
        about.push(i18n::trf(K::AutorunsDescAuthor, &[author]));
    }
    if !others.is_empty() {
        let others = others.iter().map(text).collect::<Vec<_>>().join("; ");
        about.push(i18n::trf(K::AutorunsDescAdditionalActions, &[&others]));
    }
    about.extend(task.description.clone());
    about.extend(entry.description.take());
    entry.description = (!about.is_empty()).then(|| about.join("\n"));
    Some(entry)
}

/// IFEO: every subkey is an image name; the values that matter are `Debugger`
/// (the classic hijack point), `GlobalFlag`, `VerifierDlls`, `MitigationOptions`
/// and `UseFilter`. An entry with `Debugger` set is flagged in its description.
fn scan_ifeo(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let on = enum_subkeys(LOCAL_MACHINE, IFEO_KEY);
    let off = enum_subkeys(LOCAL_MACHINE, &format!(r"{IFEO_KEY}\{DISABLED}"));
    let images = on
        .into_iter()
        .map(|name| (name, true))
        .chain(off.into_iter().map(|name| (name, false)))
        .filter(|(name, _)| !name.eq_ignore_ascii_case(DISABLED));
    for (exe_name, enabled) in images {
        // The id names the image, wherever its options are at the moment.
        let image = format!(r"{IFEO_KEY}\{exe_name}");
        let subkey = if enabled {
            image.clone()
        } else {
            format!(r"{IFEO_KEY}\{DISABLED}\{exe_name}")
        };
        let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
            continue;
        };
        let location = format!(r"HKLM\{image}");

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
                id: format!("ifeo:{image}:Debugger"),
                category: AutorunCategory::IFEO,
                name: format!("{exe_name} (Debugger)"),
                path,
                command: Some(debugger),
                publisher,
                signature,
                enabled,
                location: location.clone(),
                description: Some(
                    description
                        .unwrap_or_else(|| i18n::tr(K::AutorunsDescIfeoDebugger).to_string()),
                ),
                switch: AutorunSwitch::default(),
            });
        }

        // VerifierDlls: application-verifier DLLs loaded into the image.
        if let Some(verifier) = read_text(&key, "VerifierDlls")
            && !verifier.trim().is_empty()
        {
            for dll in verifier.split([',', ' ']).filter(|dll| !dll.is_empty()) {
                let path = resolve_image_path(dll, win_dir);
                let (description, publisher, signature) = path
                    .as_deref()
                    .map(|p| probe.meta(p))
                    .unwrap_or((None, None, signature_str(SignatureStatus::Unknown)));
                out.push(AutorunEntry {
                    id: format!("ifeo:{image}:VerifierDlls:{dll}"),
                    category: AutorunCategory::IFEO,
                    name: format!("{exe_name} (VerifierDlls: {dll})"),
                    path,
                    command: Some(dll.to_string()),
                    publisher,
                    signature,
                    enabled,
                    location: location.clone(),
                    description,
                    switch: AutorunSwitch::default(),
                });
            }
        }

        // GlobalFlag: non-zero numeric flags (e.g. silent process exit / loader
        // snaps / page heap). Pure `MitigationOptions` (Windows Exploit
        // Protection hardening) and bare `UseFilter` flags are not autoruns and
        // are inspected per-process in Process Properties -> Influences.
        if let Some(flag) = read_dword(&key, "GlobalFlag")
            && flag != 0
        {
            out.push(AutorunEntry {
                id: format!("ifeo:{image}:flags"),
                category: AutorunCategory::IFEO,
                name: format!("{exe_name} (IFEO flags)"),
                path: None,
                command: Some(format!("GlobalFlag=0x{flag:x}")),
                publisher: None,
                signature: signature_str(SignatureStatus::Unknown),
                enabled,
                location,
                description: None,
                switch: AutorunSwitch::default(),
            });
        }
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
            switch: AutorunSwitch::default(),
        });
    }
}

/// Read a registry value as raw bytes (REG_BINARY and similar).
fn read_binary(key: &Key, name: &str) -> Option<Vec<u8>> {
    key.get_bytes(name).ok()
}

// ------------------------------------------------------- Phase 2 scanners

/// Services: every SCM-registered Win32 service is an autostart point. The
/// binary path, start type and description come from the service's registry
/// key under `HKLM\SYSTEM\CurrentControlSet\Services\<name>`, which avoids
/// the SCM round-trip per service that [`super::services::list_services`]
/// pays for its live status columns.
fn scan_services(win_dir: &str, probe: Probe, out: &mut Vec<AutorunEntry>) {
    let names = service_names();
    for service_name in enum_subkeys_capped(LOCAL_MACHINE, SERVICES_KEY, 2048) {
        let subkey = format!(r"{SERVICES_KEY}\{service_name}");
        let Ok(key) = LOCAL_MACHINE.open(&subkey) else {
            continue;
        };

        // Only Win32 services (not drivers, which have their own category, and
        // not non-service configuration/performance-counter subkeys like
        // `.NET CLR Data`, `Winsock`, or `WSearchIdxPi` that carry no `Type`).
        // Type value: 0x1 = kernel driver, 0x2 = FS driver, 0x4 = adapter,
        // 0x8 = recognizer driver (`Fs_Rec`), 0x10 = Win32 own process,
        // 0x20 = Win32 share process, 0x50/0x60 = user services.
        let Some(service_type) = read_dword(&key, "Type") else {
            continue;
        };
        if service_type & 0xF != 0 {
            // Driver / adapter / recognizer-driver bits set.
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

        let display_name = names
            .get(&service_name.to_lowercase())
            .cloned()
            .or_else(|| read_text(&key, "DisplayName"))
            .and_then(|name| match name.strip_prefix('@') {
                Some(_) => super::package::indirect_text(&name),
                None => Some(name),
            })
            .unwrap_or_else(|| service_name.clone());
        let image_path = read_text(&key, "ImagePath").unwrap_or_default();
        // Texts like `@file.dll,-100` are read from that file.
        let description_text = read_text(&key, "Description").and_then(|text| {
            if !text.starts_with('@') {
                Some(text)
            } else if probe == Probe::Images {
                super::package::indirect_text(&text)
            } else {
                None
            }
        });

        let path = if image_path.is_empty() {
            None
        } else {
            resolve_service_image_path(&image_path, win_dir)
        };
        // A shared host says nothing about the service; its DLL does.
        let path = service_dll(&subkey, &key)
            .and_then(|dll| image_of(&dll, win_dir))
            .or(path);
        scan_failure_command(&service_name, &key, win_dir, probe, out);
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
            switch: AutorunSwitch::default(),
        });
    }
}

/// The display names of the services by their lowercase name, in the language
/// of the user; the registry has mostly references to a text in some file.
fn service_names() -> HashMap<String, String> {
    use windows::Win32::System::Services::{
        SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_STATE_ALL, SERVICE_WIN32,
    };
    super::win32::scm::Manager::connect(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE)
        .and_then(|manager| manager.services(SERVICE_WIN32, SERVICE_STATE_ALL))
        .map(|list| {
            list.iter()
                .filter(|service| !service.display_name.is_empty())
                .map(|service| (service.name.to_lowercase(), service.display_name))
                .collect()
        })
        .unwrap_or_default()
}

/// The DLL a service runs inside `svchost.exe`.
fn service_dll(path: &str, key: &Key) -> Option<String> {
    LOCAL_MACHINE
        .open(format!(r"{path}\Parameters"))
        .ok()
        .and_then(|parameters| read_text(&parameters, "ServiceDll"))
        .or_else(|| read_text(key, "ServiceDll"))
}

/// Whether the stored `SERVICE_FAILURE_ACTIONS` run the failure command: five
/// 32-bit fields, the fourth being the number of (action, delay) pairs behind
/// them.
fn runs_command_on_failure(actions: &[u8]) -> bool {
    const SC_ACTION_RUN_COMMAND: u32 = 3;
    let (fields, _) = actions.as_chunks::<4>();
    let fields: Vec<u32> = fields
        .iter()
        .map(|field| u32::from_le_bytes(*field))
        .collect();
    let count = fields.get(3).map_or(0, |count| *count as usize);
    fields
        .get(5..)
        .unwrap_or_default()
        .chunks(2)
        .take(count)
        .any(|action| action[0] == SC_ACTION_RUN_COMMAND)
}

/// The command a service runs when it fails.
fn scan_failure_command(
    service: &str,
    key: &Key,
    win_dir: &str,
    probe: Probe,
    out: &mut Vec<AutorunEntry>,
) {
    if !read_binary(key, "FailureActions").is_some_and(|raw| runs_command_on_failure(&raw)) {
        return;
    }
    let path = format!(r"{SERVICES_KEY}\{service}");
    let moved = || {
        let key = LOCAL_MACHINE.open(format!(r"{path}\{DISABLED}")).ok()?;
        read_text(&key, "FailureCommand")
    };
    let live = read_text(key, "FailureCommand").filter(|text| !text.trim().is_empty());
    let enabled = live.is_some();
    let Some(command) = live.or_else(moved) else {
        return;
    };
    let found = Found {
        id: format!("failure_command:{service}"),
        category: AutorunCategory::Services,
        name: format!("FailureCommand: {service}"),
        path: image_of(&command, win_dir),
        command: Some(command),
        enabled,
        location: format!(r"HKLM\{path}"),
        description: None,
    };
    out.push(found.into_entry(probe));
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
            switch: AutorunSwitch::default(),
        });
    }
}

// ------------------------------------------------------- Phase 3 scanners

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
                switch: AutorunSwitch::default(),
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

// ------------------------------------------------------------------ entry point

/// Scan every autostart extensibility point and return all entries, sorted by
/// category then name. The `Logon` category comes from the existing
/// Run-key/Startup-folder scan.
///
/// Reading the entries takes a fraction of a second, verifying the several
/// hundred images behind them takes seconds on a cold cache. `preview` gets
/// the entries before any image is read; then the images are verified on a few
/// threads, and the complete list is built from the warm caches.
///
/// `tasks` are the scheduled tasks; who may see all of them is for the caller
/// to know.
pub fn list_autoruns(
    tasks: &[TaskDefinition],
    preview: &mut dyn FnMut(Vec<AutorunEntry>),
) -> Vec<AutorunEntry> {
    let entries = scan(Probe::Skip, tasks);
    let images = pending_images(&entries);
    preview(entries);
    warm_image_caches(&images);
    scan(Probe::Images, tasks)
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
    super::authenticode::for_each_in_parallel(images, |path| {
        let _ = Probe::Images.meta(path);
    });
}

fn scan(probe: Probe, tasks: &[TaskDefinition]) -> Vec<AutorunEntry> {
    let win_dir = windows_dir();
    let mut out = Vec::new();

    // Logon: reuse the existing Run-key + Startup-folder + packaged-app scan.
    for item in startup::list_startup() {
        let pkg_info = item
            .id
            .strip_prefix("package:")
            .and_then(|_| item.command.split_once('!'))
            .and_then(|(family, task)| startup::resolve_package_executable(family, task));
        let path = pkg_info
            .as_ref()
            .map(|(exe, _)| exe.clone())
            .or_else(|| startup::command_target(&item.command));
        let (description, publisher, mut signature) =
            path.as_deref().map(|p| probe.meta(p)).unwrap_or((
                None,
                item.publisher.clone(),
                signature_str(SignatureStatus::Unknown),
            ));
        // MSIX / Store packages (e.g. Microsoft Photos) sign the package via
        // `AppxSignature.p7x` rather than embedding Authenticode in every inner
        // `.exe`. Fall back to verifying `AppxSignature.p7x` when the exe
        // itself has no embedded/catalog signature.
        if probe == Probe::Images
            && signature == "Unsigned"
            && let Some((_, pkg_root)) = &pkg_info
        {
            let p7x = std::path::Path::new(pkg_root).join("AppxSignature.p7x");
            let p7x_str = p7x.to_string_lossy().to_string();
            if authenticode::is_local_path(&p7x_str) && p7x.is_file() {
                let pkg_sig = authenticode::verify_file_signature(&p7x_str);
                if matches!(
                    pkg_sig,
                    SignatureStatus::Microsoft | SignatureStatus::Signed
                ) {
                    signature = signature_str(pkg_sig);
                }
            }
        }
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
            switch: AutorunSwitch::default(),
        });
    }

    scan_places(&win_dir, probe, &mut out);
    scan_lists(&win_dir, probe, &mut out);
    scan_pending_file_renames(probe, &mut out);
    scan_policy_scripts(&win_dir, probe, &mut out);
    scan_profiles(probe, &mut out);
    scan_ifeo(&win_dir, probe, &mut out);
    scan_known_dlls(&win_dir, probe, &mut out);
    scan_tasks(tasks, &win_dir, probe, &mut out);
    scan_services(&win_dir, probe, &mut out);
    scan_drivers(probe, &mut out);
    scan_winsock(&win_dir, probe, &mut out);
    scan_wmi(&win_dir, probe, &mut out);

    // Deduplicate by id (an entry that is there again although it was switched
    // off must not appear twice; the live one comes first) and sort by category order, then name.
    let mut seen = HashSet::new();
    out.retain(|entry| seen.insert(entry.id.clone()));
    for entry in &mut out {
        entry.switch = autoruns_switch::switch_of(&entry.id);
    }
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
        let entries = list_autoruns(&super::super::scheduled_tasks::list().unwrap(), &mut |_| {});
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
        let complete = list_autoruns(&[], &mut |entries| previews.push(entries));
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
    fn resolve_image_path_handles_spaced_unquoted_paths_and_ignores_directories() {
        let base = std::env::temp_dir().join(format!("tm-autoruns-space-{}", std::process::id()));
        let dir_prefix = base.join("Windows");
        let nested = base.join("Windows Defender").join("Platform");
        let exe = nested.join("MpCmdRun.exe");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&dir_prefix).expect("create directory prefix");
        std::fs::create_dir_all(&nested).expect("create nested dir");
        std::fs::write(&exe, b"stub").expect("create stub exe");

        let win_dir = windows_dir();
        let cmd = format!("{} -IdleTask -TaskName WdCleanup", exe.display());
        // Even though `<base>\Windows` exists as a directory, resolution must
        // keep walking whitespace boundaries to the real `.exe` file.
        assert_eq!(
            resolve_image_path(&cmd, &win_dir).as_deref(),
            Some(exe.to_string_lossy().as_ref())
        );
        assert_eq!(
            image_of(&exe.to_string_lossy(), &win_dir).as_deref(),
            Some(exe.to_string_lossy().as_ref())
        );
        // Extensionless bare System32 commands resolve to their `.exe`.
        let cmd_exe = resolve_image_path("cmd /c echo hi", &win_dir);
        assert!(
            cmd_exe
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase().ends_with(r"\system32\cmd.exe")),
            "expected System32\\cmd.exe, got {cmd_exe:?}"
        );
        // Relative `system32\` paths expand against `win_dir`.
        assert_eq!(
            expand_system_root(r"system32\svchost.exe", r"C:\Windows"),
            r"C:\Windows\system32\svchost.exe"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn strip_nt_prefix_strips_smss_star_flags() {
        assert_eq!(
            strip_nt_prefix(r"*1\??\C:\Windows\System32\gamingservicesproxy.dll.0").as_ref(),
            r"C:\Windows\System32\gamingservicesproxy.dll.0"
        );
        assert_eq!(
            strip_nt_prefix(r"\??\UNC\server\share\file.dll").as_ref(),
            r"\\server\share\file.dll"
        );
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

    #[test]
    fn a_task_names_its_other_actions() {
        let program = |command: &str, arguments: &str| TaskAction::Program {
            command: command.into(),
            arguments: arguments.into(),
        };
        let task = TaskDefinition {
            path: r"Vendor\Update".into(),
            enabled: false,
            author: Some("TEST".into()),
            description: None,
            actions: vec![
                program(r"C:\first.exe", "-a"),
                program(r"C:\second.exe", ""),
            ],
        };
        let entry = task_entry(&task, r"C:\Windows", Probe::Images).expect("an entry");
        assert_eq!(entry.id, r"scheduled_task:Vendor\Update");
        assert!(!entry.enabled);
        assert_eq!(entry.command.as_deref(), Some(r"C:\first.exe -a"));
        assert!(entry.location.ends_with(r"\Tasks\Vendor"));
        let about = entry.description.expect("a description");
        assert!(
            about.contains("TEST") && about.contains("second.exe"),
            "{about}"
        );
    }

    #[test]
    fn a_failure_command_counts_only_when_it_is_run() {
        let raw = |actions: &[u32]| -> Vec<u8> {
            let mut fields = vec![86400, 0, 0, actions.len() as u32, 20];
            for action in actions {
                fields.extend([*action, 1000]);
            }
            fields.into_iter().flat_map(u32::to_le_bytes).collect()
        };
        assert!(runs_command_on_failure(&raw(&[1, 3])));
        assert!(!runs_command_on_failure(&raw(&[1, 0])));
        assert!(!runs_command_on_failure(&[]));
    }

    /// Every listed entry can be found again by its id, so the page offers no
    /// switch that the service would refuse as unknown.
    #[test]
    fn the_switch_knows_every_listed_entry() {
        for entry in scan(Probe::Skip, &[]) {
            assert!(!entry.id.contains(DISABLED), "{}", entry.id);
            let fixed = entry.id.starts_with("wmi:")
                || entry.id.starts_with("policy_script:")
                || entry.id.starts_with("winsock:")
                || entry.id.starts_with("driver:");
            assert!(
                fixed || entry.switch != AutorunSwitch::Unswitchable,
                "{}",
                entry.id
            );
        }
    }

    #[test]
    fn pending_file_rename_entries_format_deletes_renames_and_replaces() {
        let del = pending_rename_entry(
            "PendingFileRenameOperations",
            r"\??\C:\Program Files\NVIDIA Corporation\nvcontainer.dll",
            "",
            true,
            Probe::Skip,
        );
        assert_eq!(del.category, AutorunCategory::BootExecute);
        assert_eq!(del.name, "PendingFileRenameOperations: nvcontainer.dll");
        assert_eq!(
            del.path.as_deref(),
            Some(r"C:\Program Files\NVIDIA Corporation\nvcontainer.dll")
        );
        assert_eq!(
            del.command.as_deref(),
            Some(r"Delete C:\Program Files\NVIDIA Corporation\nvcontainer.dll")
        );
        assert_eq!(
            del.description.as_deref(),
            Some(i18n::tr(K::AutorunsDescPendingDelete))
        );
        assert_eq!(
            del.location,
            r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\PendingFileRenameOperations"
        );

        let replace = pending_rename_entry(
            "PendingFileRenameOperations2",
            r"\??\C:\Temp\new.dll",
            r"!\??\C:\App\old.dll",
            false,
            Probe::Skip,
        );
        assert!(!replace.enabled);
        assert_eq!(replace.name, "PendingFileRenameOperations2: new.dll");
        assert_eq!(
            replace.command.as_deref(),
            Some(r"C:\Temp\new.dll -> C:\App\old.dll")
        );
        assert_eq!(
            replace.description.as_deref(),
            Some(i18n::tr(K::AutorunsDescPendingReplace))
        );

        let rename = pending_rename_entry(
            "PendingFileRenameOperations",
            r"\\?\C:\Temp\a.bin",
            r"\\?\C:\Temp\b.bin",
            true,
            Probe::Skip,
        );
        assert_eq!(
            rename.description.as_deref(),
            Some(i18n::tr(K::AutorunsDescPendingRename))
        );

        // UNC paths never become local image paths (prevents SMB probing).
        let unc = pending_rename_entry(
            "PendingFileRenameOperations",
            r"\??\UNC\server\share\file.dll",
            "",
            true,
            Probe::Skip,
        );
        assert_eq!(unc.path, None);
    }
}
