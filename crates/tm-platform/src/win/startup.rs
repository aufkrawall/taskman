//! Startup applications: registry Run keys + Startup folders,
//! with enable/disable via the StartupApproved convention.

use std::collections::HashMap;
use tm_core::error::{Result, TmError};
use tm_core::model::{StartupImpact, StartupItem};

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
        for (name, command) in values {
            let enabled = approval_says_enabled(approved.get(&name).map(Vec::as_slice));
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
    for (scope, dir_path) in [
        (
            FolderScope::User,
            std::env::var("APPDATA")
                .map(|a| format!(r"{a}\Microsoft\Windows\Start Menu\Programs\Startup"))
                .ok(),
        ),
        (
            FolderScope::Common,
            std::env::var("PROGRAMDATA")
                .map(|p| format!(r"{p}\Microsoft\Windows\Start Menu\Programs\StartUp"))
                .ok(),
        ),
    ] {
        let Some(dir_path) = dir_path else { continue };
        let Ok(entries) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        let hive = match scope {
            FolderScope::Common => LOCAL_MACHINE,
            FolderScope::User => CURRENT_USER,
        };
        let approved = read_registry_binary(hive, &format!(r"{APPROVED_KEY}\StartupFolder"));
        for e in entries.flatten() {
            let file_name = e.file_name().to_string_lossy().to_string();
            if !file_name.to_ascii_lowercase().ends_with(".lnk")
                && !file_name.to_ascii_lowercase().ends_with(".url")
                && !file_name.to_ascii_lowercase().ends_with(".exe")
            {
                continue;
            }
            let enabled = approval_says_enabled(approved.get(&file_name).map(Vec::as_slice));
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

    out.sort_by_key(|a| a.name.to_lowercase());
    out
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
    Err(TmError::platform("startup", "malformed item id"))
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
    if file_name.is_empty() {
        return Err(TmError::platform("startup", "folder id without file name"));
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
}
