//! Startup applications: registry Run keys + Startup folders,
//! with enable/disable via the StartupApproved convention.

use std::collections::HashMap;
use tm_core::error::{Result, TmError};
use tm_core::model::{StartupImpact, StartupItem};

use super::autoruns_switch::{DISABLED, move_file, move_value};
use super::win32::registry::{self, CURRENT_USER, Key, LOCAL_MACHINE, Type};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

struct RunLocation {
    hive: &'static Key,
    subkey: &'static str,
    approved_subkey: &'static str,
    label: &'static str,
}

const LOCATIONS: &[RunLocation] = &[
    RunLocation {
        hive: CURRENT_USER,
        subkey: RUN_KEY,
        approved_subkey: "Run",
        label: r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
    },
    RunLocation {
        hive: LOCAL_MACHINE,
        subkey: RUN_KEY,
        approved_subkey: "Run",
        label: r"HKLM\Software\Microsoft\Windows\CurrentVersion\Run",
    },
    RunLocation {
        hive: LOCAL_MACHINE,
        subkey: r"Software\Wow6432Node\Microsoft\Windows\CurrentVersion\Run",
        approved_subkey: "Run32",
        label: r"HKLM\Software\Wow6432Node\...\Run",
    },
];

pub fn list_startup() -> Vec<StartupItem> {
    let mut out = Vec::new();

    // Registry run keys.
    for loc in LOCATIONS {
        let values = read_registry_values(loc.hive, loc.subkey);
        let approved = read_registry_binary(
            loc.hive,
            &format!(r"{APPROVED_KEY}\{}", loc.approved_subkey),
        );
        // What Sysinternals Autoruns switched off is in a subkey.
        let moved: Vec<_> = read_registry_values(loc.hive, &format!(r"{}\{DISABLED}", loc.subkey))
            .into_iter()
            .filter(|(name, _)| {
                !values
                    .iter()
                    .any(|(live, _)| live.eq_ignore_ascii_case(name))
            })
            .collect();
        let values = values.into_iter().map(|value| (value, true));
        for ((name, command), live) in values.chain(moved.into_iter().map(|value| (value, false))) {
            let enabled = live && approval_says_enabled(approved.get(&name).map(Vec::as_slice));
            let publisher = resolve_publisher(&command);
            out.push(StartupItem {
                id: format!("reg:{}:{}", loc.label, name),
                name,
                command,
                location: loc.label.to_string(),
                publisher,
                enabled,
                // Audit §13: native TM shows "None" for disabled items — a
                // disabled app cannot have been measured at all. Real
                // Low/Medium/High telemetry (CPU ms / disk KB thresholds)
                // arrives with the SRUM-backed startup provider.
                impact: if enabled {
                    StartupImpact::Unknown
                } else {
                    StartupImpact::None
                },
            });
        }
    }

    // Startup folders (user + common). The approval state lives under the
    // FULL StartupApproved\StartupFolder subkey — passing just "StartupFolder"
    // would open a nonexistent key next to Explorer's, silently reporting
    // disabled items as enabled.
    for scope in [FolderScope::User, FolderScope::Common] {
        let Some(dir_path) = startup_folder(scope) else {
            continue;
        };
        let hive = match scope {
            FolderScope::Common => LOCAL_MACHINE,
            FolderScope::User => CURRENT_USER,
        };
        let approved = read_registry_binary(hive, &format!(r"{APPROVED_KEY}\StartupFolder"));
        let files = |dir: &str| {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .collect::<Vec<_>>()
        };
        let live = files(&dir_path);
        // What Sysinternals Autoruns switched off is in a subfolder.
        let moved: Vec<_> = files(&format!(r"{dir_path}\{DISABLED}"))
            .into_iter()
            .filter(|e| !live.iter().any(|l| l.file_name() == e.file_name()))
            .collect();
        let live = live.into_iter().map(|e| (e, true));
        for (e, live) in live.chain(moved.into_iter().map(|e| (e, false))) {
            let file_name = e.file_name().to_string_lossy().to_string();
            if !file_name.to_ascii_lowercase().ends_with(".lnk")
                && !file_name.to_ascii_lowercase().ends_with(".url")
                && !file_name.to_ascii_lowercase().ends_with(".exe")
            {
                continue;
            }
            let enabled =
                live && approval_says_enabled(approved.get(&file_name).map(Vec::as_slice));
            // Stable structured identity: scope is encoded explicitly instead
            // of guessed from path substrings like "ProgramData".
            out.push(StartupItem {
                id: format!("folder:{scope}:{dir_path}\\{file_name}"),
                name: std::path::Path::new(&file_name)
                    .file_stem()
                    .map_or_else(|| file_name.clone(), |s| s.to_string_lossy().to_string()),
                command: e.path().to_string_lossy().to_string(),
                location: startup_folder_label(scope),
                publisher: resolve_publisher(&e.path().to_string_lossy()),
                enabled,
                // Disabled → None; only ENABLED items without measured
                // telemetry are "Not measured" (audit §13).
                impact: if enabled {
                    StartupImpact::Unknown
                } else {
                    StartupImpact::None
                },
            });
        }
    }

    out.extend(package_tasks());
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// The startup tasks of packaged apps, which Windows keeps for each user.
const PACKAGES_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";
/// Per-user installed AppX/MSIX packages mapping full package names to their
/// `PackageRootFolder` on disk.
const REPO_PACKAGES_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

/// `Windows.ApplicationModel.StartupTaskState`.
mod task_state {
    pub const DISABLED_BY_USER: u32 = 1;
    pub const ENABLED: u32 = 2;
    pub const DISABLED_BY_POLICY: u32 = 3;
    pub const ENABLED_BY_POLICY: u32 = 4;
}

/// Match a PackageFullName (`<Name>_<Version>_<Arch>_<ResourceId>_<PublisherId>`)
/// against a PackageFamilyName (`<Name>_<PublisherId>`).
fn package_full_matches_family(full_name: &str, family: &str) -> bool {
    let Some((fam_name, fam_pub)) = family.rsplit_once('_') else {
        return false;
    };
    let Some((full_name_part, rest)) = full_name.split_once('_') else {
        return false;
    };
    let Some((_, full_pub)) = rest.rsplit_once('_') else {
        return false;
    };
    full_name_part.eq_ignore_ascii_case(fam_name) && full_pub.eq_ignore_ascii_case(fam_pub)
}

/// Extract a double-quoted XML attribute value from a single tag slice.
fn xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let idx = tag.find(&needle)?;
    let rest = &tag[idx + needle.len()..];
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    (!val.is_empty()).then_some(val)
}

/// Parse an `AppxManifest.xml` to locate the relative executable path for
/// `task_id` (falling back to the package's primary `<Application Executable=...>`).
fn manifest_startup_executable(xml: &str, task_id: &str) -> Option<String> {
    let mut app_exe: Option<&str> = None;
    let mut ext_exe: Option<&str> = None;
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        let after_lt = &rest[lt + 1..];
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let tag = after_lt[..gt].trim();
        rest = &after_lt[gt + 1..];

        if let Some(closing) = tag.strip_prefix('/') {
            let close_name = closing.split(':').next_back().unwrap_or("").trim();
            if close_name.eq_ignore_ascii_case("Extension") {
                ext_exe = None;
            }
            continue;
        }
        let raw_name = tag.split_whitespace().next().unwrap_or("");
        let local_name = raw_name.split(':').next_back().unwrap_or(raw_name);
        if local_name.eq_ignore_ascii_case("Application") {
            if let Some(exe) = xml_attr(tag, "Executable")
                && app_exe.is_none()
            {
                app_exe = Some(exe);
            }
        } else if local_name.eq_ignore_ascii_case("Extension") {
            if let Some(exe) = xml_attr(tag, "Executable") {
                ext_exe = Some(exe);
            }
        } else if local_name.eq_ignore_ascii_case("StartupTask")
            && xml_attr(tag, "TaskId").is_some_and(|tid| tid.eq_ignore_ascii_case(task_id))
            && let Some(exe) = xml_attr(tag, "Executable").or(ext_exe).or(app_exe)
        {
            return Some(exe.to_string());
        }
    }
    app_exe.map(str::to_string)
}

/// Resolve the executable path and package root folder for an AppX/MSIX startup
/// task (`family!task_id`). Returns `(exe_path, package_root_folder)`.
pub(crate) fn resolve_package_executable(family: &str, task_id: &str) -> Option<(String, String)> {
    let repo = CURRENT_USER.open(REPO_PACKAGES_KEY).ok()?;
    let keys = repo.keys().ok()?;
    for full_name in keys.take(MAX_PACKAGES) {
        if !package_full_matches_family(&full_name, family) {
            continue;
        }
        let Ok(pkg_key) = repo.open(&full_name) else {
            continue;
        };
        let Ok(root) = pkg_key.get_string("PackageRootFolder") else {
            continue;
        };
        if !super::authenticode::is_local_path(&root) {
            continue;
        }
        let manifest_path = std::path::Path::new(&root).join("AppxManifest.xml");
        let Ok(xml) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Some(rel_exe) = manifest_startup_executable(&xml, task_id) else {
            continue;
        };
        let normalized_rel = rel_exe.replace('/', "\\");
        let candidate = std::path::Path::new(&root).join(&normalized_rel);
        let candidate_str = candidate.to_string_lossy().to_string();
        if super::authenticode::is_local_path(&candidate_str) && candidate.is_file() {
            return Some((candidate_str, root));
        }
    }
    None
}

fn package_tasks() -> Vec<StartupItem> {
    let keys = |path: &str| -> Vec<String> {
        CURRENT_USER
            .open(path)
            .and_then(|key| Ok(key.keys()?.take(MAX_PACKAGES).collect()))
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for family in keys(PACKAGES_KEY) {
        for task in keys(&format!(r"{PACKAGES_KEY}\{family}")) {
            let path = format!(r"{PACKAGES_KEY}\{family}\{task}");
            // Other data of the app has no state.
            let Some(state) = registry::dword(CURRENT_USER, &path, "State") else {
                continue;
            };
            let enabled = matches!(state, task_state::ENABLED | task_state::ENABLED_BY_POLICY);
            // The family name is the package's name and a hash of its publisher.
            let name = family
                .rsplit_once('_')
                .map_or(family.as_str(), |(name, _)| name);
            let publisher = resolve_package_executable(&family, &task)
                .and_then(|(exe, _)| resolve_publisher(&exe));
            out.push(StartupItem {
                id: format!(r"package:{family}\{task}"),
                name: name.to_string(),
                command: format!("{family}!{task}"),
                location: r"HKCU\...\AppModel\SystemAppData".to_string(),
                publisher,
                enabled,
                impact: if enabled {
                    StartupImpact::Unknown
                } else {
                    StartupImpact::None
                },
            });
        }
    }
    out
}

fn set_package_enabled(rest: &str, enabled: bool) -> Result<()> {
    let malformed = || TmError::platform("startup", "malformed package id");
    let (family, task) = rest.split_once('\\').ok_or_else(malformed)?;
    if family.is_empty() || task.is_empty() || task.contains('\\') {
        return Err(malformed());
    }
    let failed = |error: windows::core::Error| TmError::platform("startup task", error.to_string());
    let key = CURRENT_USER
        .options()
        .read()
        .write()
        .open(format!(r"{PACKAGES_KEY}\{family}\{task}"))
        .map_err(failed)?;
    let state = key.get_u32("State").map_err(failed)?;
    if matches!(
        state,
        task_state::DISABLED_BY_POLICY | task_state::ENABLED_BY_POLICY
    ) {
        return Err(TmError::platform(
            "startup task",
            "a policy of your organization decides this",
        ));
    }
    let state = if enabled {
        task_state::ENABLED
    } else {
        task_state::DISABLED_BY_USER
    };
    key.set_u32("State", state).map_err(failed)?;
    if enabled {
        let _ = key.set_u32("UserEnabledStartupOnce", 1);
    }
    Ok(())
}

fn startup_folder(scope: FolderScope) -> Option<String> {
    let base = std::env::var(match scope {
        FolderScope::User => "APPDATA",
        FolderScope::Common => "PROGRAMDATA",
    })
    .ok()?;
    Some(format!(
        r"{base}\Microsoft\Windows\Start Menu\Programs\Startup"
    ))
}

/// Whether the item starts for every user, so that switching it needs rights
/// over the machine.
pub(super) fn is_machine_item(item_id: &str) -> bool {
    if let Some(rest) = item_id.strip_prefix("reg:") {
        return LOCATIONS
            .iter()
            .find(|loc| {
                rest.split_once(':')
                    .is_some_and(|(label, _)| label == loc.label)
            })
            .is_none_or(|loc| loc.label.starts_with("HKLM"));
    }
    !item_id.starts_with("folder:user:") && !item_id.starts_with("package:")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderScope {
    User,
    Common,
}

impl std::fmt::Display for FolderScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FolderScope::User => "user",
            FolderScope::Common => "common",
        })
    }
}

fn startup_folder_label(scope: FolderScope) -> String {
    match scope {
        FolderScope::User => r"HKCU\...Explorer\StartupApproved\StartupFolder".to_string(),
        FolderScope::Common => r"HKLM\...Explorer\StartupApproved\StartupFolder".to_string(),
    }
}

/// Toggle via the StartupApproved registry mechanism:
/// - disable → write `03 00 00 00 <8-byte FILETIME>`
/// - enable  → delete the approval value (default = enabled)
pub fn set_startup_enabled(item_id: &str, _location: &str, enabled: bool) -> Result<()> {
    if let Some(rest) = item_id.strip_prefix("reg:") {
        return set_reg_startup_enabled(rest, enabled);
    }
    if let Some(rest) = item_id.strip_prefix("folder:") {
        return set_folder_startup_enabled(rest, enabled);
    }
    if let Some(rest) = item_id.strip_prefix("package:") {
        return set_package_enabled(rest, enabled);
    }
    Err(TmError::platform("startup", "malformed item id"))
}

/// Permanently delete a registry Run-key entry or Startup-folder shortcut
/// (removing both the active copy and any `AutorunsDisabled` backup, plus its
/// `StartupApproved` state). Packaged Store app tasks cannot be deleted here.
pub fn delete_startup_item(item_id: &str) -> Result<()> {
    if let Some(rest) = item_id.strip_prefix("reg:") {
        return delete_reg_startup(rest);
    }
    if let Some(rest) = item_id.strip_prefix("folder:") {
        return delete_folder_startup(rest);
    }
    if item_id.starts_with("package:") {
        return Err(TmError::platform(
            "startup",
            "packaged app startup tasks can only be disabled, not deleted",
        ));
    }
    Err(TmError::platform("startup", "malformed item id"))
}

fn delete_reg_startup(rest: &str) -> Result<()> {
    let Some((label, value_name)) = rest.split_once(':') else {
        return Err(TmError::platform("startup", "malformed item id"));
    };
    let loc = LOCATIONS
        .iter()
        .find(|l| l.label == label)
        .ok_or_else(|| TmError::platform("startup", "unknown location"))?;
    let mut removed = false;
    for path in [
        loc.subkey.to_string(),
        format!(r"{}\{DISABLED}", loc.subkey),
    ] {
        if let Ok(key) = loc.hive.options().read().write().open(&path)
            && key.get_value(value_name).is_ok()
        {
            registry::remove_value(&key, value_name)
                .map_err(|error| TmError::platform("RegDeleteValueW", error.to_string()))?;
            removed = true;
        }
    }
    let approved_path = format!(r"{APPROVED_KEY}\{}", loc.approved_subkey);
    if let Ok(key) = loc.hive.options().read().write().open(&approved_path) {
        let _ = registry::remove_value(&key, value_name);
    }
    if !removed {
        return Err(TmError::platform(
            "startup",
            "startup entry no longer exists",
        ));
    }
    tracing::info!(item = value_name, location = label, "startup item deleted");
    Ok(())
}

fn delete_folder_startup(rest: &str) -> Result<()> {
    let Some((scope_str, tail)) = rest.split_once(':') else {
        return Err(TmError::platform("startup", "malformed folder id"));
    };
    let scope = match scope_str {
        "user" => FolderScope::User,
        "common" => FolderScope::Common,
        _ => return Err(TmError::platform("startup", "unknown folder scope")),
    };
    let file_name = tail.rsplit('\\').next().unwrap_or_default();
    if file_name.is_empty() || file_name == ".." || file_name.contains(['/', ':']) {
        return Err(TmError::platform("startup", "folder id without file name"));
    }
    let folder = startup_folder(scope)
        .ok_or_else(|| TmError::platform("startup", "startup folder unavailable"))?;
    let live = std::path::Path::new(&folder).join(file_name);
    let disabled = live.with_file_name(DISABLED).join(file_name);
    let mut removed = false;
    for path in [&live, &disabled] {
        if path.is_file() {
            std::fs::remove_file(path)
                .map_err(|error| TmError::platform("delete startup file", error.to_string()))?;
            removed = true;
        }
    }
    let hive = match scope {
        FolderScope::Common => LOCAL_MACHINE,
        FolderScope::User => CURRENT_USER,
    };
    if let Ok(key) = hive
        .options()
        .read()
        .write()
        .open(format!(r"{APPROVED_KEY}\StartupFolder"))
    {
        let _ = registry::remove_value(&key, file_name);
    }
    if !removed {
        return Err(TmError::platform(
            "startup",
            "startup file no longer exists",
        ));
    }
    tracing::info!(file = file_name, scope = scope_str, "startup file deleted");
    Ok(())
}

/// Resolve where a Logon startup item lives so "Jump to entry" can open
/// Regedit or Explorer directly at it. Returns `(is_registry, path)`.
pub(crate) fn jump_target(item_id: &str) -> Option<(bool, String)> {
    if let Some(rest) = item_id.strip_prefix("reg:") {
        let (label, value_name) = rest.split_once(':')?;
        let loc = LOCATIONS.iter().find(|l| l.label == label)?;
        let hive_name = if std::ptr::eq(loc.hive, CURRENT_USER) {
            "HKEY_CURRENT_USER"
        } else {
            "HKEY_LOCAL_MACHINE"
        };
        let has_live = loc
            .hive
            .open(loc.subkey)
            .and_then(|k| k.get_value(value_name))
            .is_ok();
        let disabled_subkey = format!(r"{}\{DISABLED}", loc.subkey);
        let subkey = if !has_live
            && loc
                .hive
                .open(&disabled_subkey)
                .and_then(|k| k.get_value(value_name))
                .is_ok()
        {
            disabled_subkey
        } else {
            loc.subkey.to_string()
        };
        return Some((true, format!(r"{hive_name}\{subkey}")));
    }
    if let Some(rest) = item_id.strip_prefix("folder:") {
        let (scope_str, tail) = rest.split_once(':')?;
        let scope = match scope_str {
            "user" => FolderScope::User,
            "common" => FolderScope::Common,
            _ => return None,
        };
        let file_name = tail.rsplit('\\').next().unwrap_or_default();
        if file_name.is_empty() || file_name == ".." || file_name.contains(['/', ':']) {
            return None;
        }
        let folder = startup_folder(scope)?;
        let live = std::path::Path::new(&folder).join(file_name);
        let disabled = live.with_file_name(DISABLED).join(file_name);
        let target = if live.is_file() {
            live
        } else if disabled.is_file() {
            disabled
        } else {
            std::path::PathBuf::from(folder)
        };
        return Some((false, target.to_string_lossy().to_string()));
    }
    if let Some(rest) = item_id.strip_prefix("package:") {
        let (family, task) = rest.split_once('\\')?;
        if family.is_empty() || task.is_empty() || task.contains('\\') {
            return None;
        }
        return Some((
            true,
            format!(r"HKEY_CURRENT_USER\{PACKAGES_KEY}\{family}\{task}"),
        ));
    }
    None
}

fn set_reg_startup_enabled(rest: &str, enabled: bool) -> Result<()> {
    // rest = "<label>:<value-name>"; our labels contain no ':'.
    let Some((label, value_name)) = rest.split_once(':') else {
        return Err(TmError::platform("startup", "malformed item id"));
    };

    let loc = LOCATIONS
        .iter()
        .find(|l| l.label == label)
        .ok_or_else(|| TmError::platform("startup", "unknown location"))?;

    let moved = format!(r"{}\{DISABLED}", loc.subkey);
    let has = |path: &str| {
        let value = loc
            .hive
            .open(path)
            .and_then(|key| key.get_value(value_name));
        value.is_ok()
    };
    if enabled && !has(loc.subkey) && has(&moved) {
        move_value(loc.hive, &moved, loc.subkey, value_name)
            .map_err(|error| TmError::platform("startup", error.to_string()))?;
    }
    let subkey = format!(r"{APPROVED_KEY}\{}", loc.approved_subkey);
    set_approval(loc.hive, &subkey, value_name, enabled)?;
    tracing::info!(item = value_name, enabled, "startup item toggled");
    Ok(())
}

/// Write or remove the `StartupApproved` value that switches an item off.
fn set_approval(hive: &Key, subkey: &str, name: &str, enabled: bool) -> Result<()> {
    let key = hive
        .create(subkey)
        .map_err(|error| TmError::platform("RegCreateKeyExW", error.to_string()))?;
    if enabled {
        // Missing value is fine (already enabled); everything else must
        // surface — silently swallowing access-denied made "enable" appear to
        // succeed when it did nothing.
        registry::remove_value(&key, name)
            .map_err(|error| TmError::platform("RegDeleteValueW", error.to_string()))
    } else {
        let data = disabled_approval_blob(std::time::SystemTime::now());
        key.set_bytes(name, Type::Bytes, &data)
            .map_err(|error| TmError::platform("RegSetValueExW", error.to_string()))
    }
}

fn set_folder_startup_enabled(rest: &str, enabled: bool) -> Result<()> {
    // rest = "user|common:<dir>\\<file name>"; the file name is the approval
    // value inside StartupApproved\StartupFolder.
    let Some((scope_str, tail)) = rest.split_once(':') else {
        return Err(TmError::platform("startup", "malformed folder id"));
    };
    let scope = match scope_str {
        "user" => FolderScope::User,
        "common" => FolderScope::Common,
        _ => return Err(TmError::platform("startup", "unknown folder scope")),
    };
    let file_name = tail.rsplit('\\').next().unwrap_or_default();
    // The name becomes part of a path again.
    if file_name.is_empty() || file_name == ".." || file_name.contains(['/', ':']) {
        return Err(TmError::platform("startup", "folder id without file name"));
    }
    if enabled && let Some(folder) = startup_folder(scope) {
        let file = std::path::Path::new(&folder).join(file_name);
        if !file.exists() && file.with_file_name(DISABLED).join(file_name).is_file() {
            move_file(&file, true)?;
        }
    }
    let hive = match scope {
        FolderScope::Common => LOCAL_MACHINE,
        FolderScope::User => CURRENT_USER,
    };
    set_approval(
        hive,
        &format!(r"{APPROVED_KEY}\StartupFolder"),
        file_name,
        enabled,
    )?;
    tracing::info!(item = file_name, enabled, "startup folder item toggled");
    Ok(())
}

// ------------------------------------------------------------------ helpers

/// Resolve the display executable behind a startup command and query its
/// version-resource company as the publisher column value. Runs on the
/// startup worker thread; failures simply leave the publisher empty.
fn resolve_publisher(command: &str) -> Option<String> {
    let exe = resolve_command_target(command)?;
    let ver = crate::win::version::query(&exe);
    (!ver[1].is_empty()).then(|| ver[1].clone())
}

/// Best-effort target extraction from common startup command shapes:
/// quoted paths, argument-bearing commands, environment variables and
/// `.lnk` shortcuts (resolved through their link target arguments kept
/// intact). The original command stays untouched for diagnostics.
/// Executable a startup command launches, if it can be resolved.
///
/// Exposed for the Startup tab's measured-impact join: the impact store is
/// keyed by image path, so the UI needs the same resolution the enumeration
/// already does for publisher metadata.
pub fn command_target(command: &str) -> Option<String> {
    resolve_command_target(command)
}

fn resolve_command_target(command: &str) -> Option<String> {
    let cmd = command.trim();
    let candidate = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next()?.to_string()
    } else if cmd.to_ascii_lowercase().ends_with(".lnk") {
        cmd.to_string()
    } else {
        cmd.split_whitespace().next()?.to_string()
    };
    if candidate.is_empty() {
        return None;
    }
    // Expand %VAR% forms so version lookup finds real files.
    let expanded = expand_env_vars(&candidate);
    if std::path::Path::new(&expanded).exists() {
        return Some(expanded);
    }
    // A .lnk points at its target elsewhere; try the raw name first.
    if candidate.to_ascii_lowercase().ends_with(".exe") && std::path::Path::new(&candidate).exists()
    {
        return Some(candidate);
    }
    None
}

fn expand_env_vars(s: &str) -> String {
    expand_env_vars_impl(s)
}

/// Public wrapper for the autoruns scanner, which resolves `%VAR%` forms in
/// the same way the Run-key scan does.
pub(crate) fn expand_env_vars_pub(s: &str) -> String {
    expand_env_vars_impl(s)
}

fn expand_env_vars_impl(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------ registry helpers

/// More values than this in one key are not startup entries.
const MAX_VALUES: usize = 200;
/// More packages, or subkeys of one, than this are not looked at.
const MAX_PACKAGES: usize = 2048;

fn read_registry_values(hive: &Key, subkey: &str) -> Vec<(String, String)> {
    let Ok(key) = hive.open(subkey) else {
        return Vec::new();
    };
    let Ok(values) = key.values() else {
        return Vec::new();
    };
    values
        .take(MAX_VALUES)
        .map(|(name, value)| {
            // REG_EXPAND_SZ is still text; its %VARS% are expanded where
            // the command is resolved. Shipping Windows entries use it
            // (SecurityHealth's `%windir%\...`), and they rendered as
            // "N bytes" with no publisher or impact.
            let text = match value.ty() {
                Type::String | Type::ExpandString => registry::decode(&value),
                _ => format!("{} bytes", value.len()),
            };
            (name, text)
        })
        .collect()
}

fn read_registry_binary(hive: &Key, subkey: &str) -> HashMap<String, Vec<u8>> {
    let Ok(key) = hive.open(subkey) else {
        return HashMap::new();
    };
    let Ok(values) = key.values() else {
        return HashMap::new();
    };
    values
        .take(MAX_VALUES)
        .map(|(name, value)| (name, value.to_vec()))
        .collect()
}

/// Read a `StartupApproved` value as "is this item enabled".
///
/// Windows stores a 12-byte blob per approved item: a flag byte, three bytes
/// of padding, then the FILETIME of the last toggle. Bit 0 of the flag byte
/// is the disabled bit — `0x02`/`0x06` are enabled states, `0x03` is what the
/// Startup page writes when the user disables an item.
///
/// A value that is absent means nobody ever disabled the item, so it is
/// enabled. A value that is present but EMPTY means the same thing: nothing
/// in it says "disabled". Reading an empty blob as disabled (which the two
/// open-coded copies of this rule did) invents a state the registry never
/// recorded, and the user sees an item greyed out that Windows will happily
/// run at the next logon.
fn approval_says_enabled(data: Option<&[u8]>) -> bool {
    data.is_none_or(|bytes| bytes.first().is_none_or(|flags| flags & 1 == 0))
}

/// The blob that marks an item disabled, stamped with when it happened.
fn disabled_approval_blob(at: std::time::SystemTime) -> [u8; 12] {
    let mut data = [0u8; 12];
    data[0] = 0x03;
    data[4..12].copy_from_slice(&systemtime_to_filetime(at).to_le_bytes());
    data
}

fn systemtime_to_filetime(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64 / 100)
        // FILETIME epoch offset (1601-01-01)
        + 116_444_736_000_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_approval_means_enabled() {
        // Nothing ever disabled it. This is the common case: most Run values
        // have no StartupApproved counterpart at all.
        assert!(approval_says_enabled(None));
    }

    #[test]
    fn empty_approval_means_enabled() {
        // Regression: the two open-coded copies of this rule read an empty
        // blob as DISABLED, because `first()` on an empty slice is `None`.
        // Nothing in an empty value says "disabled", and Windows will run the
        // item at the next logon, so showing it greyed out is a fabricated
        // state — the same class of bug as rendering missing telemetry as 0.
        assert!(approval_says_enabled(Some(&[])));
    }

    #[test]
    fn flag_bit_zero_is_the_disabled_bit() {
        // 0x02 / 0x06 are the enabled states Windows writes; 0x03 is what the
        // Startup page writes when the user disables an item.
        assert!(approval_says_enabled(Some(&[0x02, 0, 0, 0])));
        assert!(approval_says_enabled(Some(&[0x06, 0, 0, 0])));
        assert!(!approval_says_enabled(Some(&[0x03, 0, 0, 0])));
        assert!(!approval_says_enabled(Some(&[0x01, 0, 0, 0])));
    }

    #[test]
    fn disabled_blob_has_the_shape_windows_expects() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let blob = disabled_approval_blob(at);
        assert_eq!(blob.len(), 12, "Windows reads a 12-byte approval value");
        assert_eq!(blob[0], 0x03, "flag byte must set the disabled bit");
        assert_eq!(&blob[1..4], &[0, 0, 0], "bytes 1..4 are padding");
        let stamp = u64::from_le_bytes(blob[4..12].try_into().unwrap());
        assert_eq!(
            stamp,
            systemtime_to_filetime(at),
            "the tail is a little-endian FILETIME of the toggle"
        );
        // And it round-trips through the reader as disabled.
        assert!(!approval_says_enabled(Some(&blob)));
    }

    #[test]
    fn filetime_uses_the_1601_epoch() {
        assert_eq!(
            systemtime_to_filetime(std::time::UNIX_EPOCH),
            116_444_736_000_000_000,
            "the Unix epoch is exactly the FILETIME offset"
        );
        assert_eq!(
            systemtime_to_filetime(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            116_444_736_000_000_000 + 10_000_000,
            "FILETIME ticks are 100 ns"
        );
    }

    #[test]
    fn env_expansion_leaves_unknown_and_unpaired_percents_alone() {
        // A command line is shown to the user verbatim when it cannot be
        // resolved, so a failed expansion must not eat characters.
        assert_eq!(
            expand_env_vars(r"%NO_SUCH_VAR_HERE%\app.exe"),
            r"%NO_SUCH_VAR_HERE%\app.exe"
        );
        assert_eq!(expand_env_vars("100% cpu"), "100% cpu");
        assert_eq!(expand_env_vars("%%"), "%%");
        assert_eq!(expand_env_vars("plain"), "plain");
    }

    #[test]
    fn env_expansion_substitutes_a_known_variable() {
        let path = std::env::var("PATH").expect("PATH is always set");
        assert_eq!(expand_env_vars("<%PATH%>"), format!("<{path}>"));
    }

    #[test]
    fn package_manifest_extracts_startup_task_executable() {
        assert!(package_full_matches_family(
            "Microsoft.WindowsTerminal_1.25.3551.0_x64__8wekyb3d8bbwe",
            "Microsoft.WindowsTerminal_8wekyb3d8bbwe"
        ));
        assert!(!package_full_matches_family(
            "Microsoft.WindowsTerminal_1.25.3551.0_x64__otherpub",
            "Microsoft.WindowsTerminal_8wekyb3d8bbwe"
        ));
        let xml = r#"
        <Package>
          <Applications>
            <Application Id="App" Executable="Main.exe">
              <Extensions>
                <desktop:Extension Category="windows.startupTask" Executable="Tray.exe">
                  <desktop:StartupTask TaskId="MyStartup" Enabled="true" />
                </desktop:Extension>
              </Extensions>
            </Application>
          </Applications>
        </Package>
        "#;
        assert_eq!(
            manifest_startup_executable(xml, "MyStartup").as_deref(),
            Some("Tray.exe")
        );
        assert_eq!(
            manifest_startup_executable(xml, "OtherTask").as_deref(),
            Some("Main.exe")
        );
    }
}
