//! Switch single autorun entries off and on again.
//!
//! The off state is kept where Sysinternals Autoruns keeps it, so each program
//! can undo what the other did:
//! * values and subkeys move into an `AutorunsDisabled` subkey next to them,
//! * an item of a list value moves into the value of the same name there,
//! * a service or driver gets the start type Disabled, and its previous one
//!   goes into the value `AutorunsDisabled` of its key.
//!
//! Scheduled tasks and namespace providers have a switch of their own. Logon
//! entries use the one of Windows' Startup page, see [`super::startup`].
//!
//! An entry is named by its [`AutorunEntry::id`](tm_core::model::AutorunEntry).
//! [`Target::parse`] accepts only the keys the scanner reads, because the
//! LocalSystem service runs this code for the window: an id never leads to any
//! other place in the registry.

use std::path::{Path, PathBuf};

use tm_core::error::{Result, TmError};
use tm_core::model::AutorunSwitch;

use super::autoruns::{
    IFEO_KEY, SERVICES_KEY, WINSOCK_NAMESPACE_CATALOG_KEY, WINSOCK_NAMESPACE_CATALOG64_KEY,
};
use super::autoruns_places::{
    Hive, LISTS, ListPlace, PENDING_FILE_RENAME_VALUES, PLACES, Part as PlacePart, Place,
    SESSION_MANAGER,
};
use super::win32::registry::{self, Key, LOCAL_MACHINE, Type};
use super::win32::{file, scm, winsock};
use super::{scheduled_tasks, startup};
use windows::Win32::System::Services::{SC_MANAGER_CONNECT, SERVICE_CHANGE_CONFIG};
use windows::Win32::UI::Shell::FOLDERID_Documents;

/// The subkey (and, for services, the value) that holds what is switched off.
pub(super) const DISABLED: &str = "AutorunsDisabled";

/// Prefix of the value that remembers the order of a list while items of it
/// are switched off.
const ORDER_PREFIX: &str = "TaskManOrder.";

const START_DEMAND: u32 = 3;
const START_DISABLED: u32 = 4;

/// Services Windows cannot start or sign a user in without. Critical boot
/// drivers are recognized by their registration instead.
const REQUIRED_SERVICES: &[&str] = &[
    "BrokerInfrastructure",
    "CoreMessagingRegistrar",
    "DcomLaunch",
    "disk",
    "LSM",
    "Ntfs",
    "PlugPlay",
    "Power",
    "ProfSvc",
    "RpcEptMapper",
    "RpcSs",
    "SamSs",
    "SystemEventsBroker",
    "UserManager",
    "volume",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Value,
    Subkey,
}

/// What an entry id stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target<'a> {
    Logon(&'a str),
    Service(&'a str),
    Task(&'a str),
    Place {
        place: &'static Place,
        name: &'a str,
    },
    Item {
        list: &'static ListPlace,
        item: &'a str,
    },
    /// An entry of `PendingFileRenameOperations[2]` under Session Manager:
    /// a `(src, dst)` pair executed by `smss.exe` at next boot.
    PendingRename {
        value: &'static str,
        src: &'a str,
        dst: &'a str,
    },
    /// The options of an image; all of them live in one key and move together.
    Image(&'a str),
    FailureCommand(&'a str),
    /// A PowerShell profile, by its position in [`profiles`].
    Profile(usize),
    /// An entry of the namespace catalog at `key`.
    Namespace {
        key: &'static str,
        entry: &'a str,
    },
    KnownDll,
    WinsockProtocol,
}

/// `rest` behind `key` and `separator`.
fn behind<'a>(id: &'a str, key: &str, separator: char) -> Option<&'a str> {
    id.strip_prefix(key)?.strip_prefix(separator)
}

/// Whether `name` is one single, switchable subkey.
fn is_subkey_name(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.eq_ignore_ascii_case(DISABLED)
}

fn is_value_name(name: &str) -> bool {
    !name.is_empty() && name.encode_utf16().count() <= 1024 && !name.contains('\0')
}

impl<'a> Target<'a> {
    fn parse(id: &'a str) -> Option<Self> {
        let (kind, rest) = id.split_once(':')?;
        match kind {
            "logon" => Some(Self::Logon(rest)),
            "service" | "driver" => is_subkey_name(rest).then_some(Self::Service(rest)),
            "failure_command" => is_subkey_name(rest).then_some(Self::FailureCommand(rest)),
            "scheduled_task" => (!rest.is_empty()).then_some(Self::Task(rest)),
            "profile" => rest.parse().ok().map(Self::Profile),
            "known_dlls" => Some(Self::KnownDll),
            "place" => {
                let (hive, rest) = rest.split_once('\\')?;
                PLACES.iter().find_map(|place| {
                    let name = behind(rest, &place.key, ':')?;
                    let known = match place.part {
                        PlacePart::Values => is_value_name(name),
                        PlacePart::Named(names) => {
                            names.iter().any(|known| known.eq_ignore_ascii_case(name))
                        }
                        PlacePart::Subkeys => is_subkey_name(name),
                    };
                    (known && place.hive.short() == hive).then_some(Self::Place { place, name })
                })
            }
            "list" => LISTS.iter().find_map(|list| {
                let item = behind(behind(rest, list.key, ':')?, list.value, ':')?;
                is_value_name(item).then_some(Self::Item { list, item })
            }),
            "pending_rename" => {
                let (value, pair) = rest.split_once(':')?;
                let value = PENDING_FILE_RENAME_VALUES
                    .iter()
                    .copied()
                    .find(|known| known.eq_ignore_ascii_case(value))?;
                let (src, dst) = pair.split_once('\t')?;
                (!src.is_empty()
                    && !src.contains('\0')
                    && !dst.contains('\0')
                    && src.encode_utf16().count() <= 1024
                    && dst.encode_utf16().count() <= 1024)
                    .then_some(Self::PendingRename { value, src, dst })
            }
            "ifeo" => {
                let image = behind(rest, IFEO_KEY, '\\')?.split(':').next()?;
                is_subkey_name(image).then_some(Self::Image(image))
            }
            "winsock" => {
                let namespace = [
                    WINSOCK_NAMESPACE_CATALOG_KEY,
                    WINSOCK_NAMESPACE_CATALOG64_KEY,
                ]
                .into_iter()
                .find_map(|key| {
                    let entry = behind(rest, key, '\\').filter(|name| is_subkey_name(name))?;
                    Some(Self::Namespace { key, entry })
                });
                Some(namespace.unwrap_or(Self::WinsockProtocol))
            }
            _ => None,
        }
    }

    fn switch(&self) -> AutorunSwitch {
        match self {
            Self::Logon(_)
            | Self::Task(_)
            | Self::Image(_)
            | Self::FailureCommand(_)
            | Self::Profile(_) => AutorunSwitch::Free,
            Self::Place { place, .. } if place.risky => AutorunSwitch::Risky,
            Self::Place { .. } => AutorunSwitch::Free,
            Self::Service(name) => service_switch(name),
            Self::Item { list, item } => item_switch(list.value, item),
            Self::PendingRename { .. } => AutorunSwitch::Risky,
            Self::Namespace { .. } => AutorunSwitch::Risky,
            Self::KnownDll => AutorunSwitch::WindowsOwned,
            Self::WinsockProtocol => AutorunSwitch::Unswitchable,
        }
    }
}

/// How the entry `id` can be switched.
pub fn switch_of(id: &str) -> AutorunSwitch {
    Target::parse(id).map_or(AutorunSwitch::Unswitchable, |target| target.switch())
}

/// Whether switching the entry needs rights over the whole machine. What
/// belongs to the user has to be done in the user's own process: for the
/// service "the current user" is LocalSystem.
pub fn is_machine_wide(id: &str) -> bool {
    match Target::parse(id) {
        Some(Target::Logon(item)) => startup::is_machine_item(item),
        Some(Target::Place { place, .. }) => place.hive == Hive::Machine,
        Some(Target::Profile(index)) => profiles().get(index).is_none_or(|p| p.machine),
        _ => true,
    }
}

fn service_switch(name: &str) -> AutorunSwitch {
    let Ok(key) = LOCAL_MACHINE.open(format!(r"{SERVICES_KEY}\{name}")) else {
        // A kernel module that is loaded without being registered.
        return AutorunSwitch::Unswitchable;
    };
    let number = |value: &str| key.get_u32(value).ok();
    let driver = number("Type").is_some_and(|kind| kind & 0x3 != 0);
    let critical_boot = number("Start") == Some(0) && number("ErrorControl") == Some(3);
    let listed = |names: &[&str]| names.iter().any(|known| known.eq_ignore_ascii_case(name));
    if critical_boot || listed(REQUIRED_SERVICES) || listed(&[super::core_service::SERVICE_NAME]) {
        AutorunSwitch::Required
    } else if driver {
        AutorunSwitch::Risky
    } else {
        AutorunSwitch::Free
    }
}

fn item_switch(value: &str, item: &str) -> AutorunSwitch {
    let program = item.to_ascii_lowercase();
    let is_file = |name: &str| {
        program == name
            || program
                .strip_suffix(name)
                .is_some_and(|folder| folder.ends_with('\\'))
    };
    match value {
        "Userinit" if is_file("userinit.exe") => AutorunSwitch::Required,
        "Shell" if is_file("explorer.exe") => AutorunSwitch::Required,
        "Authentication Packages" if program == "msv1_0" => AutorunSwitch::Required,
        "Extensions" if is_file("lsasrv.dll") => AutorunSwitch::Required,
        "AppInit_DLLs" => AutorunSwitch::Free,
        _ => AutorunSwitch::Risky,
    }
}

fn failed(action: &'static str) -> impl Fn(windows::core::Error) -> TmError {
    move |error| TmError::platform(action, error.to_string())
}

/// Switch the entry `id` off or on.
pub fn set_enabled(id: &str, enabled: bool) -> Result<()> {
    let target = Target::parse(id)
        .ok_or_else(|| TmError::platform("autoruns", "this is not a known autorun entry"))?;
    match target.switch() {
        AutorunSwitch::WindowsOwned | AutorunSwitch::Unswitchable => {
            return Err(TmError::platform(
                "autoruns",
                "Windows has no way to switch this entry",
            ));
        }
        AutorunSwitch::Required if !enabled => {
            return Err(TmError::platform(
                "autoruns",
                "this entry is required and cannot be switched off",
            ));
        }
        _ => {}
    }
    match &target {
        Target::Logon(item) => startup::set_startup_enabled(item, "", enabled)?,
        Target::Service(name) => set_service(name, enabled)?,
        Target::Task(path) => scheduled_tasks::set_enabled(path, enabled)
            .map_err(failed("switch a scheduled task"))?,
        Target::Place { place, name } => set_place(place, name, enabled)?,
        Target::Image(name) => {
            move_part(LOCAL_MACHINE, IFEO_KEY, name, Part::Subkey, enabled)?;
        }
        Target::FailureCommand(service) => {
            let key = format!(r"{SERVICES_KEY}\{service}");
            move_part(LOCAL_MACHINE, &key, "FailureCommand", Part::Value, enabled)?;
        }
        Target::Profile(index) => {
            let profiles = profiles();
            let profile = profiles
                .get(*index)
                .ok_or_else(|| TmError::platform("autoruns", "no such profile"))?;
            move_file(&profile.path, enabled)?;
        }
        Target::Item { list, item } => {
            set_item(LOCAL_MACHINE, list.key, list.value, item, enabled)?;
        }
        Target::PendingRename { value, src, dst } => {
            change_pending_rename(LOCAL_MACHINE, SESSION_MANAGER, value, src, dst, enabled)
                .map_err(failed("change pending boot file operations"))?;
        }
        Target::Namespace { key, entry } => set_namespace(key, entry, enabled)?,
        Target::KnownDll | Target::WinsockProtocol => unreachable!("refused above"),
    }
    tracing::info!(id, enabled, "autorun entry switched");
    Ok(())
}

/// Permanently remove the autorun registration named by `id` (both active and
/// any `AutorunsDisabled` backup). Refuses entries that are required for
/// Windows/TaskMan, owned by Windows, unswitchable, packaged Store tasks, or
/// Winsock namespace providers.
pub fn delete(id: &str) -> Result<()> {
    let target = Target::parse(id)
        .ok_or_else(|| TmError::platform("autoruns", "this is not a known autorun entry"))?;
    match target.switch() {
        AutorunSwitch::WindowsOwned | AutorunSwitch::Unswitchable => {
            return Err(TmError::platform(
                "autoruns",
                "this entry cannot be deleted",
            ));
        }
        AutorunSwitch::Required => {
            return Err(TmError::platform(
                "autoruns",
                "this entry is required and cannot be deleted",
            ));
        }
        AutorunSwitch::Free | AutorunSwitch::Risky => {}
    }
    match &target {
        Target::Logon(item) => startup::delete_startup_item(item)?,
        Target::Service(name) => delete_service(name)?,
        Target::Task(path) => {
            scheduled_tasks::delete(path).map_err(failed("delete a scheduled task"))?;
        }
        Target::Place { place, name } => {
            let part = match place.part {
                PlacePart::Values | PlacePart::Named(_) => Part::Value,
                PlacePart::Subkeys => Part::Subkey,
            };
            delete_part(place.hive.key(), &place.key, name, part)?;
        }
        Target::Image(name) => {
            delete_part(LOCAL_MACHINE, IFEO_KEY, name, Part::Subkey)?;
        }
        Target::FailureCommand(service) => {
            let key = format!(r"{SERVICES_KEY}\{service}");
            delete_part(LOCAL_MACHINE, &key, "FailureCommand", Part::Value)?;
        }
        Target::Profile(index) => {
            let profiles = profiles();
            let profile = profiles
                .get(*index)
                .ok_or_else(|| TmError::platform("autoruns", "no such profile"))?;
            delete_file(&profile.path)?;
        }
        Target::Item { list, item } => {
            delete_from_list(LOCAL_MACHINE, list.key, list.value, item)
                .map_err(failed("delete an autorun list item"))?;
        }
        Target::PendingRename { value, src, dst } => {
            delete_pending_rename(LOCAL_MACHINE, SESSION_MANAGER, value, src, dst)
                .map_err(failed("delete a pending boot file operation"))?;
        }
        Target::Namespace { .. } => {
            return Err(TmError::platform(
                "autoruns",
                "Winsock namespace providers can only be disabled here, not deleted",
            ));
        }
        Target::KnownDll | Target::WinsockProtocol => unreachable!("refused above"),
    }
    tracing::info!(id, "autorun entry deleted");
    Ok(())
}

/// Remove a value or subkey from both `parent` and `parent\AutorunsDisabled`.
fn delete_part(hive: &Key, parent: &str, name: &str, part: Part) -> Result<()> {
    let off = format!(r"{parent}\{DISABLED}");
    let mut removed = false;
    for dir in [parent, off.as_str()] {
        match part {
            Part::Value => {
                if let Ok(key) = open_writable(hive, dir)
                    && key.get_value(name).is_ok()
                {
                    registry::remove_value(&key, name)
                        .map_err(failed("delete an autorun value"))?;
                    removed = true;
                }
            }
            Part::Subkey => {
                let sub = format!(r"{dir}\{name}");
                if hive.open(&sub).is_ok() {
                    remove_tree(hive, &sub).map_err(failed("delete an autorun key"))?;
                    removed = true;
                }
            }
        }
    }
    if !removed {
        return Err(TmError::platform(
            "autoruns",
            "autorun entry no longer exists",
        ));
    }
    Ok(())
}

/// Delete an autorun file from both its active path and `AutorunsDisabled`.
fn delete_file(path: &Path) -> Result<()> {
    let off = disabled_file(path);
    let refused =
        |error: std::io::Error| TmError::platform("delete an autorun file", error.to_string());
    let mut removed = false;
    for candidate in [path, off.as_path()] {
        if candidate.is_file() {
            std::fs::remove_file(candidate).map_err(refused)?;
            removed = true;
        }
    }
    if !removed {
        return Err(refused(std::io::ErrorKind::NotFound.into()));
    }
    Ok(())
}

/// Remove `item` permanently from both the active list and `AutorunsDisabled`.
fn delete_from_list(hive: &Key, key: &str, value: &str, item: &str) -> windows::core::Result<()> {
    let off_path = format!(r"{key}\{DISABLED}");
    let order_name = format!("{ORDER_PREFIX}{value}");
    let mut removed = false;
    if let Ok(on_key) = open_writable(hive, key)
        && let Ok(mut on) = read_list(&on_key, value)
        && let Some(at) = position(&on.items, item)
    {
        on.items.remove(at);
        write_list(&on_key, value, &on)?;
        removed = true;
    }
    if let Ok(off_key) = open_writable(hive, &off_path)
        && let Ok(mut off) = read_list(&off_key, value)
        && let Some(at) = position(&off.items, item)
    {
        off.items.remove(at);
        if off.items.is_empty() {
            registry::remove_value(&off_key, value)?;
            let _ = registry::remove_value(&off_key, &order_name);
        } else {
            write_list(&off_key, value, &off)?;
        }
        removed = true;
    }
    if !removed {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult(),
        ));
    }
    Ok(())
}

/// Remove matching `(src, dst)` pairs permanently from both the active value
/// and `AutorunsDisabled`.
fn delete_pending_rename(
    hive: &Key,
    key: &str,
    value: &str,
    src: &str,
    dst: &str,
) -> windows::core::Result<()> {
    let off_path = format!(r"{key}\{DISABLED}");
    let order_name = format!("{ORDER_PREFIX}{value}");
    let mut removed = false;
    if let Ok(on_key) = open_writable(hive, key)
        && let Ok(mut on) = read_pending_rename_pairs(&on_key, value)
    {
        let before = on.len();
        on.retain(|pair| !pair_eq(pair, src, dst));
        if on.len() != before {
            write_pending_rename_pairs(&on_key, value, &on)?;
            removed = true;
        }
    }
    if let Ok(off_key) = open_writable(hive, &off_path)
        && let Ok(mut off) = read_pending_rename_pairs(&off_key, value)
    {
        let before = off.len();
        off.retain(|pair| !pair_eq(pair, src, dst));
        if off.len() != before {
            if off.is_empty() {
                registry::remove_value(&off_key, value)?;
                let _ = registry::remove_value(&off_key, &order_name);
            } else {
                write_pending_rename_pairs(&off_key, value, &off)?;
            }
            removed = true;
        }
    }
    if !removed {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult(),
        ));
    }
    Ok(())
}

fn delete_service(name: &str) -> Result<()> {
    let service = scm::Manager::connect(SC_MANAGER_CONNECT)
        .and_then(|manager| manager.open(name, scm::SERVICE_DELETE))
        .map_err(failed("open the service for deletion"))?;
    service.delete().map_err(failed("delete the service"))
}

// ------------------------------------------------------------ jump to entry

const REGEDIT_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Applets\Regedit";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JumpTarget {
    /// Full registry key path starting with `HKEY_*` (without `Computer\`).
    Registry(String),
    /// Local file or folder to reveal in Explorer.
    File(String),
    /// Scheduled task — opens Task Scheduler (`taskschd.msc`).
    TaskScheduler,
}

fn hive_full_name(hive: Hive) -> &'static str {
    match hive {
        Hive::Machine => "HKEY_LOCAL_MACHINE",
        Hive::User => "HKEY_CURRENT_USER",
    }
}

/// Expand short hive prefixes (`HKLM\...`, `HKCU\...`, `HKCR\...`, `HKU\...`,
/// `HKCC\...`) into the full `HKEY_*` names Regedit expects.
fn expand_registry_location(location: &str) -> Option<String> {
    let trimmed = location.trim();
    if trimmed.contains("...") {
        return None;
    }
    for (short, full) in [
        (r"HKLM\", r"HKEY_LOCAL_MACHINE\"),
        (r"HKCU\", r"HKEY_CURRENT_USER\"),
        (r"HKCR\", r"HKEY_CLASSES_ROOT\"),
        (r"HKU\", r"HKEY_USERS\"),
        (r"HKCC\", r"HKEY_CURRENT_CONFIG\"),
        (r"HKEY_LOCAL_MACHINE\", r"HKEY_LOCAL_MACHINE\"),
        (r"HKEY_CURRENT_USER\", r"HKEY_CURRENT_USER\"),
        (r"HKEY_CLASSES_ROOT\", r"HKEY_CLASSES_ROOT\"),
        (r"HKEY_USERS\", r"HKEY_USERS\"),
        (r"HKEY_CURRENT_CONFIG\", r"HKEY_CURRENT_CONFIG\"),
    ] {
        if trimmed.len() > short.len() && trimmed[..short.len()].eq_ignore_ascii_case(short) {
            return Some(format!("{full}{}", &trimmed[short.len()..]));
        }
    }
    None
}

/// Choose between the live key and its `AutorunsDisabled` sibling when the
/// entry has been switched off.
fn live_or_disabled_key(hive: &Key, parent: &str, name: &str, part: Part) -> String {
    let off = format!(r"{parent}\{DISABLED}");
    match part {
        Part::Value => {
            if !exists(hive, parent, name, Part::Value) && exists(hive, &off, name, Part::Value) {
                off
            } else {
                parent.to_string()
            }
        }
        Part::Subkey => {
            let live = format!(r"{parent}\{name}");
            let disabled = format!(r"{off}\{name}");
            if hive.open(&live).is_ok() {
                live
            } else if hive.open(&disabled).is_ok() {
                disabled
            } else {
                parent.to_string()
            }
        }
    }
}

/// Resolve the registry key, file, or shell snap-in for "Jump to entry".
pub(crate) fn jump_target(id: &str, location: &str) -> Option<JumpTarget> {
    if let Some(target) = Target::parse(id) {
        match target {
            Target::Logon(item) => {
                let (is_reg, path) = startup::jump_target(item)?;
                return Some(if is_reg {
                    JumpTarget::Registry(path)
                } else {
                    JumpTarget::File(path)
                });
            }
            Target::Service(name) => {
                let subkey = format!(r"{SERVICES_KEY}\{name}");
                return LOCAL_MACHINE
                    .open(&subkey)
                    .ok()
                    .map(|_| JumpTarget::Registry(format!(r"HKEY_LOCAL_MACHINE\{subkey}")));
            }
            Target::FailureCommand(service) => {
                return Some(JumpTarget::Registry(format!(
                    r"HKEY_LOCAL_MACHINE\{SERVICES_KEY}\{service}"
                )));
            }
            Target::Task(_) => return Some(JumpTarget::TaskScheduler),
            Target::Place { place, name } => {
                let part = match place.part {
                    PlacePart::Values | PlacePart::Named(_) => Part::Value,
                    PlacePart::Subkeys => Part::Subkey,
                };
                let key = live_or_disabled_key(place.hive.key(), &place.key, name, part);
                return Some(JumpTarget::Registry(format!(
                    r"{}\{key}",
                    hive_full_name(place.hive)
                )));
            }
            Target::Item { list, .. } => {
                return Some(JumpTarget::Registry(format!(
                    r"HKEY_LOCAL_MACHINE\{}",
                    list.key
                )));
            }
            Target::PendingRename { .. } => {
                return Some(JumpTarget::Registry(format!(
                    r"HKEY_LOCAL_MACHINE\{SESSION_MANAGER}"
                )));
            }
            Target::Image(name) => {
                let key = live_or_disabled_key(LOCAL_MACHINE, IFEO_KEY, name, Part::Subkey);
                return Some(JumpTarget::Registry(format!(r"HKEY_LOCAL_MACHINE\{key}")));
            }
            Target::Profile(index) => {
                let profile = profiles().into_iter().nth(index)?;
                let target = if profile.path.is_file() {
                    profile.path
                } else if profile.disabled_path().is_file() {
                    profile.disabled_path()
                } else {
                    return None;
                };
                return Some(JumpTarget::File(target.to_string_lossy().to_string()));
            }
            Target::Namespace { key, entry } => {
                return Some(JumpTarget::Registry(format!(
                    r"HKEY_LOCAL_MACHINE\{key}\{entry}"
                )));
            }
            Target::KnownDll => {
                return Some(JumpTarget::Registry(format!(
                    r"HKEY_LOCAL_MACHINE\{SESSION_MANAGER}\KnownDLLs"
                )));
            }
            Target::WinsockProtocol => {}
        }
    }
    if let Some(reg) = expand_registry_location(location) {
        return Some(JumpTarget::Registry(reg));
    }
    None
}

/// Format a `LastKey` string for Regedit, preserving any localized root label
/// (e.g. `Computer` / `Ordinateur`) already stored in `existing_last_key`.
fn format_regedit_last_key(existing_last_key: Option<&str>, full_key: &str) -> String {
    let root = existing_last_key
        .and_then(|s| s.split_once('\\'))
        .filter(|(prefix, rest)| !prefix.is_empty() && rest.starts_with("HKEY_"))
        .map_or("Computer", |(prefix, _)| prefix);
    format!(r"{root}\{full_key}")
}

/// Open the autorun registration's own location: Regedit positioned at its
/// registry key, Explorer selecting its startup/profile file, or Task Scheduler.
pub fn jump_to_entry(id: &str, location: &str) -> Result<()> {
    let target = jump_target(id, location)
        .ok_or_else(|| TmError::platform("autoruns", "this entry has no location to jump to"))?;
    match target {
        JumpTarget::Registry(full_key) => {
            let regedit = registry::CURRENT_USER
                .create(REGEDIT_KEY)
                .map_err(failed("open Regedit settings"))?;
            let existing = regedit.get_string("LastKey").ok();
            let last_key = format_regedit_last_key(existing.as_deref(), &full_key);
            regedit
                .set_string("LastKey", &last_key)
                .map_err(failed("set Regedit LastKey"))?;
            super::process_ops::open_regedit()
        }
        JumpTarget::File(path) => super::process_ops::open_file_location(&path),
        JumpTarget::TaskScheduler => super::process_ops::open_task_scheduler(),
    }
}

/// Open an existing key for changes; unlike `create` it makes none.
fn open_writable(hive: &Key, path: &str) -> windows::core::Result<Key> {
    hive.options().read().write().open(path)
}

// ------------------------------------------------------- values and subkeys

fn set_place(place: &Place, name: &str, enabled: bool) -> Result<()> {
    let hive = place.hive.key();
    let part = match place.part {
        PlacePart::Values | PlacePart::Named(_) => Part::Value,
        PlacePart::Subkeys => Part::Subkey,
    };
    let Some((flag, off)) = place.flag else {
        return move_part(hive, &place.key, name, part, enabled);
    };
    // Sysinternals Autoruns moves these away as well.
    if enabled && !exists(hive, &place.key, name, part) {
        move_part(hive, &place.key, name, part, true)?;
    }
    open_writable(hive, &format!(r"{}\{name}", place.key))
        .and_then(|key| key.set_u32(flag, if enabled { 1 - off } else { off }))
        .map_err(failed("switch an autorun entry"))
}

/// Move a value or a subkey of `parent` into its `AutorunsDisabled` subkey, or
/// back. The copy is complete before the original goes.
fn move_part(hive: &Key, parent: &str, name: &str, part: Part, enabled: bool) -> Result<()> {
    let off = format!(r"{parent}\{DISABLED}");
    let (from, to) = if enabled {
        (off.as_str(), parent)
    } else {
        (parent, off.as_str())
    };
    if enabled && exists(hive, to, name, part) {
        return Err(TmError::platform(
            "autoruns",
            "an enabled entry with this name already exists",
        ));
    }
    match part {
        Part::Value => move_value(hive, from, to, name),
        Part::Subkey => move_subkey(hive, from, to, name),
    }
    .map_err(failed("move an autorun entry"))
}

fn exists(hive: &Key, parent: &str, name: &str, part: Part) -> bool {
    match part {
        Part::Value => hive
            .open(parent)
            .and_then(|key| key.get_value(name))
            .is_ok(),
        Part::Subkey => hive.open(format!(r"{parent}\{name}")).is_ok(),
    }
}

/// Move a registry value between two places of the same hive.
pub(super) fn move_value(
    hive: &Key,
    from: &str,
    to: &str,
    name: &str,
) -> windows::core::Result<()> {
    let source = open_writable(hive, from)?;
    let value = source.get_value(name)?;
    let target = hive.create(to)?;
    target.set_value(name, &value)?;
    source.remove_value(name).inspect_err(|_| {
        let _ = target.remove_value(name);
    })
}

fn move_subkey(hive: &Key, from: &str, to: &str, name: &str) -> windows::core::Result<()> {
    let source = format!(r"{from}\{name}");
    let target = format!(r"{to}\{name}");
    // Nothing is created for an entry that does not exist.
    hive.open(&source)?;
    // An older copy from an entry that came back by other means.
    remove_tree(hive, &target)?;
    if let Err(error) = copy_tree(hive, &source, &target, 0) {
        let _ = remove_tree(hive, &target);
        return Err(error);
    }
    if let Err(error) = remove_tree(hive, &source) {
        // Parts of it may be gone already.
        if copy_tree(hive, &target, &source, 0).is_ok() {
            let _ = remove_tree(hive, &target);
        }
        return Err(error);
    }
    Ok(())
}

/// Delete a key with everything in it. One that does not exist is gone.
fn remove_tree(hive: &Key, path: &str) -> windows::core::Result<()> {
    match hive.remove_tree(path) {
        Err(error) if !registry::is_missing(&error) => Err(error),
        _ => Ok(()),
    }
}

fn copy_tree(hive: &Key, from: &str, to: &str, depth: usize) -> windows::core::Result<()> {
    // The registry itself ends at 512 levels; no autorun entry has even ten.
    if depth > 32 {
        return Err(windows::Win32::Foundation::ERROR_INVALID_DATA
            .to_hresult()
            .into());
    }
    let source = hive.open(from)?;
    let target = hive.create(to)?;
    for (name, value) in source.values()? {
        target.set_value(name, &value)?;
    }
    for name in source.keys()? {
        copy_tree(
            hive,
            &format!(r"{from}\{name}"),
            &format!(r"{to}\{name}"),
            depth + 1,
        )?;
    }
    Ok(())
}

// ------------------------------------------------------- files

/// A script PowerShell runs at every start.
pub(super) struct Profile {
    pub path: PathBuf,
    /// For all users, in a folder only administrators change.
    pub machine: bool,
}

impl Profile {
    pub fn disabled_path(&self) -> PathBuf {
        disabled_file(&self.path)
    }
}

/// Where the profiles are, whether they exist or not.
pub(super) fn profiles() -> Vec<Profile> {
    let variable = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let documents = file::known_folder(&FOLDERID_Documents).ok();
    let folders = [
        (
            variable("SystemRoot").map(|dir| dir.join(r"System32\WindowsPowerShell\v1.0")),
            true,
        ),
        (
            variable("ProgramFiles").map(|dir| dir.join(r"PowerShell\7")),
            true,
        ),
        (
            documents.as_ref().map(|dir| dir.join("WindowsPowerShell")),
            false,
        ),
        (documents.as_ref().map(|dir| dir.join("PowerShell")), false),
    ];
    // Every folder keeps its place, so that an index means the same file in
    // the window and in the service.
    folders
        .into_iter()
        .flat_map(|(folder, machine)| {
            ["profile.ps1", "Microsoft.PowerShell_profile.ps1"].map(|name| Profile {
                path: folder.clone().unwrap_or_default().join(name),
                machine,
            })
        })
        .collect()
}

fn disabled_file(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default();
    path.with_file_name(DISABLED).join(name)
}

/// Move a file into the folder `AutorunsDisabled` beside it, or back.
pub(super) fn move_file(path: &Path, enabled: bool) -> Result<()> {
    let off = disabled_file(path);
    let (from, to) = if enabled {
        (off.as_path(), path)
    } else {
        (path, off.as_path())
    };
    let refused =
        |error: std::io::Error| TmError::platform("move an autorun file", error.to_string());
    if !from.is_file() {
        return Err(refused(std::io::ErrorKind::NotFound.into()));
    }
    if enabled && to.exists() {
        return Err(refused(std::io::ErrorKind::AlreadyExists.into()));
    }
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder).map_err(refused)?;
    }
    std::fs::rename(from, to).map_err(refused)
}

// ------------------------------------------------------- list values

/// What separates the items of a text value. Only `AppInit_DLLs` is documented
/// to take spaces as well; elsewhere they belong to the paths.
fn separators(value: &str) -> &'static [char] {
    if value == "AppInit_DLLs" {
        &[',', ' ']
    } else {
        &[',']
    }
}

fn split_text(value: &str, text: &str) -> Vec<String> {
    text.split(separators(value))
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// A list value with what is needed to write it back in the same form.
struct List {
    ty: Type,
    items: Vec<String>,
    /// Userinit ends with a comma.
    trailing: bool,
}

fn read_list(key: &Key, value: &str) -> windows::core::Result<List> {
    let raw = key.get_value(value)?;
    let ty = raw.ty();
    if ty == Type::MultiString {
        return Ok(List {
            ty,
            items: key.get_multi_string(value)?,
            trailing: false,
        });
    }
    if !matches!(ty, Type::String | Type::ExpandString) {
        return Err(windows::Win32::Foundation::ERROR_INVALID_DATATYPE
            .to_hresult()
            .into());
    }
    let text = registry::decode(&raw);
    Ok(List {
        ty,
        items: split_text(value, &text),
        trailing: text.trim_end().ends_with(','),
    })
}

fn write_list(key: &Key, value: &str, list: &List) -> windows::core::Result<()> {
    let text = if list.ty == Type::MultiString {
        let mut text = list.items.join("\0");
        if !list.items.is_empty() {
            text.push('\0');
        }
        text
    } else {
        let mut text = list.items.join(",");
        if list.trailing && !list.items.is_empty() {
            text.push(',');
        }
        text
    };
    let bytes: Vec<u8> = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    key.set_bytes(value, list.ty, &bytes)
}

fn position(items: &[String], item: &str) -> Option<usize> {
    items.iter().position(|i| i.eq_ignore_ascii_case(item))
}

/// The items of a list value and whether each is switched on.
pub(super) fn list_items(hive: &Key, key: &str, value: &str) -> Vec<(String, bool)> {
    let read = |path: &str| {
        hive.open(path)
            .and_then(|key| read_list(&key, value))
            .map(|list| list.items)
            .unwrap_or_default()
    };
    let on = read(key);
    let off = read(&format!(r"{key}\{DISABLED}"));
    let off: Vec<_> = off
        .into_iter()
        .filter(|item| position(&on, item).is_none())
        .map(|item| (item, false))
        .collect();
    on.into_iter()
        .map(|item| (item, true))
        .chain(off)
        // An empty `Security Packages` holds the two quotes literally.
        .filter(|(item, _)| !item.trim().is_empty() && item != "\"\"")
        .collect()
}

/// Where `item` belongs in `items`, going by the remembered `order`: behind the
/// nearest of its former predecessors that is still there.
fn insert_at(order: &[String], items: &[String], item: &str) -> usize {
    let Some(former) = position(order, item) else {
        return items.len();
    };
    order[..former]
        .iter()
        .rev()
        .find_map(|before| position(items, before))
        .map_or(0, |at| at + 1)
}

fn set_item(hive: &Key, key: &str, value: &str, item: &str, enabled: bool) -> Result<()> {
    change_list(hive, key, value, item, enabled).map_err(failed("change an autorun list"))
}

fn change_list(
    hive: &Key,
    key: &str,
    value: &str,
    item: &str,
    enabled: bool,
) -> windows::core::Result<()> {
    let missing = || {
        windows::core::Error::from(windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult())
    };
    let off_path = format!(r"{key}\{DISABLED}");
    let order_name = format!("{ORDER_PREFIX}{value}");
    let on_key = open_writable(hive, key)?;
    let mut on = read_list(&on_key, value)?;

    if enabled {
        let off_key = open_writable(hive, &off_path)?;
        let mut off = read_list(&off_key, value)?;
        let at = position(&off.items, item).ok_or_else(missing)?;
        let item = off.items.remove(at);
        if position(&on.items, &item).is_none() {
            let order = off_key.get_multi_string(&order_name).unwrap_or_default();
            let at = insert_at(&order, &on.items, &item);
            on.items.insert(at, item);
            write_list(&on_key, value, &on)?;
        }
        // The entry is on. What is left behind does no harm.
        if off.items.is_empty() {
            registry::remove_value(&off_key, value)?;
            return registry::remove_value(&off_key, &order_name);
        }
        return write_list(&off_key, value, &off);
    }

    let at = position(&on.items, item).ok_or_else(missing)?;
    let off_key = hive.create(&off_path)?;
    let mut off = match read_list(&off_key, value) {
        Ok(list) => list,
        Err(error) if registry::is_missing(&error) => List {
            ty: on.ty,
            items: Vec::new(),
            trailing: false,
        },
        Err(error) => return Err(error),
    };
    let order = off_key.get_multi_string(&order_name).unwrap_or_default();
    if on.items.iter().any(|i| position(&order, i).is_none()) {
        let order = List {
            ty: Type::MultiString,
            items: on.items.clone(),
            trailing: false,
        };
        write_list(&off_key, &order_name, &order)?;
    }
    let item = on.items.remove(at);
    if position(&off.items, &item).is_none() {
        off.items.push(item);
        write_list(&off_key, value, &off)?;
    }
    write_list(&on_key, value, &on)
}

// ---------------------------------------------- PendingFileRenameOperations

/// Stable entry id for one `(src, dst)` boot file rename/delete pair.
pub(super) fn pending_rename_id(value: &str, src: &str, dst: &str) -> String {
    format!("pending_rename:{value}:{src}\t{dst}")
}

/// Parse a `REG_MULTI_SZ` byte buffer of `(source, target)` UTF-16LE pairs.
///
/// Unlike ordinary multi-string lists, `PendingFileRenameOperations` encodes a
/// deletion as an empty target string (`src\0\0`), which means empty strings in
/// the second slot of a pair are meaningful and MUST NOT terminate or be
/// stripped before pairing. Only an empty `source` ends the list.
pub(super) fn parse_pending_rename_pairs(bytes: &[u8]) -> Vec<(String, String)> {
    let (chunks, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = chunks
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let parts: Vec<&[u16]> = units.split(|c| *c == 0).collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 1 < parts.len() {
        let src = parts[i];
        let dst = parts[i + 1];
        if src.is_empty() {
            break;
        }
        out.push((String::from_utf16_lossy(src), String::from_utf16_lossy(dst)));
        i += 2;
    }
    out
}

/// Encode `(source, target)` pairs into the `REG_MULTI_SZ` UTF-16LE layout
/// expected by `smss.exe` (preserving empty targets for deletions).
pub(super) fn encode_pending_rename_pairs(pairs: &[(String, String)]) -> Vec<u8> {
    let mut units = Vec::new();
    for (src, dst) in pairs {
        units.extend(src.encode_utf16());
        units.push(0);
        units.extend(dst.encode_utf16());
        units.push(0);
    }
    units.push(0);
    if pairs.is_empty() {
        units.push(0);
    }
    units.into_iter().flat_map(u16::to_le_bytes).collect()
}

fn read_pending_rename_pairs(
    key: &Key,
    value: &str,
) -> windows::core::Result<Vec<(String, String)>> {
    let raw = key.get_value(value)?;
    if raw.ty() != Type::MultiString {
        return Err(windows::Win32::Foundation::ERROR_INVALID_DATATYPE
            .to_hresult()
            .into());
    }
    Ok(parse_pending_rename_pairs(&raw))
}

fn write_pending_rename_pairs(
    key: &Key,
    value: &str,
    pairs: &[(String, String)],
) -> windows::core::Result<()> {
    if pairs.is_empty() {
        return registry::remove_value(key, value);
    }
    let bytes = encode_pending_rename_pairs(pairs);
    key.set_bytes(value, Type::MultiString, &bytes)
}

fn pair_eq(a: &(String, String), src: &str, dst: &str) -> bool {
    a.0.eq_ignore_ascii_case(src) && a.1.eq_ignore_ascii_case(dst)
}

fn pair_token(src: &str, dst: &str) -> String {
    format!("{src}\t{dst}")
}

/// Active and disabled `(src, dst)` boot file rename/delete pairs for `value`.
pub(super) fn pending_rename_items(
    hive: &Key,
    key: &str,
    value: &str,
) -> Vec<((String, String), bool)> {
    let read = |path: &str| {
        hive.open(path)
            .and_then(|k| read_pending_rename_pairs(&k, value))
            .unwrap_or_default()
    };
    let on = read(key);
    let off = read(&format!(r"{key}\{DISABLED}"));
    let off: Vec<_> = off
        .into_iter()
        .filter(|(src, dst)| !on.iter().any(|live| pair_eq(live, src, dst)))
        .map(|pair| (pair, false))
        .collect();
    on.into_iter().map(|pair| (pair, true)).chain(off).collect()
}

fn change_pending_rename(
    hive: &Key,
    key: &str,
    value: &str,
    src: &str,
    dst: &str,
    enabled: bool,
) -> windows::core::Result<()> {
    let missing = || {
        windows::core::Error::from(windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult())
    };
    let off_path = format!(r"{key}\{DISABLED}");
    let order_name = format!("{ORDER_PREFIX}{value}");
    let on_key = open_writable(hive, key)?;
    let mut on = match read_pending_rename_pairs(&on_key, value) {
        Ok(pairs) => pairs,
        Err(error) if registry::is_missing(&error) => Vec::new(),
        Err(error) => return Err(error),
    };

    if enabled {
        let off_key = open_writable(hive, &off_path)?;
        let mut off = read_pending_rename_pairs(&off_key, value)?;
        let at = off
            .iter()
            .position(|pair| pair_eq(pair, src, dst))
            .ok_or_else(missing)?;
        let pair = off.remove(at);
        if !on.iter().any(|live| pair_eq(live, &pair.0, &pair.1)) {
            let order = off_key.get_multi_string(&order_name).unwrap_or_default();
            let live_tokens: Vec<String> = on.iter().map(|(s, d)| pair_token(s, d)).collect();
            let at = insert_at(&order, &live_tokens, &pair_token(&pair.0, &pair.1));
            on.insert(at, pair);
            write_pending_rename_pairs(&on_key, value, &on)?;
        }
        if off.is_empty() {
            registry::remove_value(&off_key, value)?;
            return registry::remove_value(&off_key, &order_name);
        }
        return write_pending_rename_pairs(&off_key, value, &off);
    }

    let at = on
        .iter()
        .position(|pair| pair_eq(pair, src, dst))
        .ok_or_else(missing)?;
    let off_key = hive.create(&off_path)?;
    let mut off = match read_pending_rename_pairs(&off_key, value) {
        Ok(pairs) => pairs,
        Err(error) if registry::is_missing(&error) => Vec::new(),
        Err(error) => return Err(error),
    };
    let order = off_key.get_multi_string(&order_name).unwrap_or_default();
    let on_tokens: Vec<String> = on.iter().map(|(s, d)| pair_token(s, d)).collect();
    if on_tokens.iter().any(|t| position(&order, t).is_none()) {
        let order = List {
            ty: Type::MultiString,
            items: on_tokens,
            trailing: false,
        };
        write_list(&off_key, &order_name, &order)?;
    }
    let pair = on.remove(at);
    // Drop any exact duplicates too so disabling stops the operation at boot.
    on.retain(|other| !pair_eq(other, &pair.0, &pair.1));
    if !off.iter().any(|other| pair_eq(other, &pair.0, &pair.1)) {
        off.push(pair);
        write_pending_rename_pairs(&off_key, value, &off)?;
    }
    write_pending_rename_pairs(&on_key, value, &on)
}

// ------------------------------------------------------- services, namespaces

/// The start type a disabled service gets back.
fn restored_start(remembered: Option<u32>, driver: bool) -> u32 {
    match remembered {
        // Only a driver can start with the kernel.
        Some(start) if start == 2 || start == START_DEMAND || (driver && start < 2) => start,
        // Disabled by other means: on demand runs nothing by itself.
        _ => START_DEMAND,
    }
}

fn set_service(name: &str, enabled: bool) -> Result<()> {
    let key = open_writable(LOCAL_MACHINE, &format!(r"{SERVICES_KEY}\{name}"))
        .map_err(failed("open the service's key"))?;
    let start = key
        .get_u32("Start")
        .map_err(failed("read the service's start type"))?;
    if (start != START_DISABLED) == enabled {
        return Ok(());
    }
    let service = scm::Manager::connect(SC_MANAGER_CONNECT)
        .and_then(|manager| manager.open(name, SERVICE_CHANGE_CONFIG))
        .map_err(failed("open the service"))?;
    if enabled {
        let driver = key.get_u32("Type").is_ok_and(|kind| kind & 0x3 != 0);
        let start = restored_start(key.get_u32(DISABLED).ok(), driver);
        service
            .set_start_type(start)
            .map_err(failed("enable the service"))?;
        // Stale once the service is on; whoever disables it writes a new one.
        let _ = registry::remove_value(&key, DISABLED);
        return Ok(());
    }
    key.set_u32(DISABLED, start)
        .map_err(failed("remember the service's start type"))?;
    service.set_start_type(START_DISABLED).map_err(|error| {
        let _ = registry::remove_value(&key, DISABLED);
        failed("disable the service")(error)
    })
}

fn set_namespace(catalog: &str, entry: &str, enabled: bool) -> Result<()> {
    let provider = LOCAL_MACHINE
        .open(format!(r"{catalog}\{entry}"))
        .and_then(|key| key.get_bytes("ProviderId"))
        .map_err(failed("read the namespace provider"))?;
    let provider: [u8; 16] = provider
        .try_into()
        .map_err(|_| TmError::platform("autoruns", "malformed provider id"))?;
    let catalog_64 = catalog == WINSOCK_NAMESPACE_CATALOG64_KEY;
    winsock::enable_namespace_provider(provider, catalog_64, enabled)
        .map_err(failed("switch the namespace provider"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::win32::registry::CURRENT_USER;

    /// A key of this test alone, removed at the end.
    struct Scratch(String);

    impl Scratch {
        fn new(test: &str) -> Option<Self> {
            if crate::in_agent_sandbox() {
                eprintln!("skipping: requires registry access denied by agent sandbox");
                return None;
            }
            let path = format!(
                r"Software\TaskManTest-autoruns-{test}-{}",
                std::process::id()
            );
            let _ = CURRENT_USER.remove_tree(&path);
            CURRENT_USER.create(&path).expect("test key");
            Some(Self(path))
        }

        fn key(&self, path: &str) -> Key {
            CURRENT_USER
                .create(format!(r"{}\{path}", self.0))
                .expect("key")
        }

        fn order(&self) -> String {
            format!(r"{}\Order", self.0)
        }

        fn has(&self, path: &str) -> bool {
            CURRENT_USER.open(format!(r"{}\{path}", self.0)).is_ok()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = CURRENT_USER.remove_tree(&self.0);
        }
    }

    #[test]
    fn a_value_moves_to_the_place_of_sysinternals_and_back() {
        let Some(scratch) = Scratch::new("value") else {
            return;
        };
        let live = scratch.key("Drivers32");
        live.set_expand_string("vidc.x", "%SystemRoot%\\x.dll")
            .unwrap();
        let parent = format!(r"{}\Drivers32", scratch.0);
        let toggle = |on| move_part(CURRENT_USER, &parent, "vidc.x", Part::Value, on);

        toggle(false).unwrap();
        assert!(live.get_value("vidc.x").is_err());
        let off = scratch.key(r"Drivers32\AutorunsDisabled");
        assert_eq!(off.get_type("vidc.x").unwrap(), Type::ExpandString);

        toggle(true).unwrap();
        assert_eq!(live.get_type("vidc.x").unwrap(), Type::ExpandString);
        assert_eq!(live.get_string("vidc.x").unwrap(), "%SystemRoot%\\x.dll");
        assert!(off.get_value("vidc.x").is_err());
        assert!(toggle(true).is_err(), "already on");
    }

    #[test]
    fn a_subkey_moves_with_everything_in_it() {
        let Some(scratch) = Scratch::new("subkey") else {
            return;
        };
        let image = scratch.key(r"Images\app.exe");
        image.set_string("Debugger", "x.exe").unwrap();
        image.set_u32("GlobalFlag", 2).unwrap();
        scratch
            .key(r"Images\app.exe\0")
            .set_bytes("Filter", Type::Bytes, &[1, 2, 3])
            .unwrap();
        // Left over from an earlier time; the live entry is the newer one.
        scratch
            .key(r"Images\AutorunsDisabled\app.exe")
            .set_u32("Stale", 1)
            .unwrap();
        drop(image);
        let parent = format!(r"{}\Images", scratch.0);

        move_part(CURRENT_USER, &parent, "app.exe", Part::Subkey, false).unwrap();
        assert!(!scratch.has(r"Images\app.exe"));
        let off = scratch.key(r"Images\AutorunsDisabled\app.exe");
        assert!(off.get_value("Stale").is_err());

        move_part(CURRENT_USER, &parent, "app.exe", Part::Subkey, true).unwrap();
        let back = scratch.key(r"Images\app.exe");
        assert_eq!(back.get_string("Debugger").unwrap(), "x.exe");
        assert_eq!(back.get_u32("GlobalFlag").unwrap(), 2);
        let filter = scratch.key(r"Images\app.exe\0");
        assert_eq!(filter.get_bytes("Filter").unwrap(), [1, 2, 3]);
        assert!(!scratch.has(r"Images\AutorunsDisabled\app.exe"));

        assert!(
            move_part(CURRENT_USER, &parent, "none.exe", Part::Subkey, false).is_err(),
            "nothing to move"
        );
        assert!(!scratch.has(r"Images\AutorunsDisabled\none.exe"));
    }

    /// The order of network providers and LSA packages has a meaning, so an
    /// item returns to its place whatever else was switched in between.
    #[test]
    fn list_items_return_to_their_place() {
        let Some(scratch) = Scratch::new("list") else {
            return;
        };
        let key = scratch.key("Order");
        key.set_string("ProviderOrder", "A,B C,D,E").unwrap();
        let set =
            |item: &str, on| change_list(CURRENT_USER, &scratch.order(), "ProviderOrder", item, on);
        let text = || key.get_string("ProviderOrder").unwrap();

        set("b c", false).unwrap();
        set("D", false).unwrap();
        assert_eq!(text(), "A,E");
        assert_eq!(
            list_items(CURRENT_USER, &scratch.order(), "ProviderOrder"),
            [
                ("A".to_string(), true),
                ("E".to_string(), true),
                ("B C".to_string(), false),
                ("D".to_string(), false),
            ]
        );
        set("D", true).unwrap();
        assert_eq!(text(), "A,D,E");
        set("B C", true).unwrap();
        assert_eq!(text(), "A,B C,D,E");
        assert!(set("B C", true).is_err(), "already on");
        let off = scratch.key(r"Order\AutorunsDisabled");
        assert_eq!(off.values().unwrap().count(), 0, "nothing stays behind");
    }

    #[test]
    fn multi_strings_and_the_userinit_comma_survive() {
        let Some(scratch) = Scratch::new("forms") else {
            return;
        };
        let key = scratch.key("Order");
        key.set_multi_string("Packages", &["msv1_0", "evil"])
            .unwrap();
        key.set_string("Userinit", r"C:\Windows\userinit.exe,C:\a b\evil.exe,")
            .unwrap();
        let path = scratch.order();
        change_list(CURRENT_USER, &path, "Packages", "msv1_0", false).unwrap();
        assert_eq!(key.get_multi_string("Packages").unwrap(), ["evil"]);
        change_list(CURRENT_USER, &path, "Packages", "msv1_0", true).unwrap();
        assert_eq!(
            key.get_multi_string("Packages").unwrap(),
            ["msv1_0", "evil"]
        );
        change_list(CURRENT_USER, &path, "Userinit", r"C:\a b\evil.exe", false).unwrap();
        assert_eq!(
            key.get_string("Userinit").unwrap(),
            r"C:\Windows\userinit.exe,"
        );
    }

    /// The service takes ids from the window, so an id reaches the scanned
    /// places and nothing else.
    #[test]
    fn ids_reach_only_scanned_places() {
        let print = r"place:HKLM\SYSTEM\CurrentControlSet\Control\Print\Monitors";
        let winlogon = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
        for id in [
            String::new(),
            "service:".into(),
            r"service:Spooler\Parameters".into(),
            r"failure_command:..\Lsa".into(),
            r"place:HKLM\SYSTEM\CurrentControlSet\Control\Lsa:x".into(),
            r"place:HKLM\SOFTWARE\Classes\CLSID:{1}".into(),
            format!(r"{print}\Sub:x"),
            format!(r"{print}:a\b"),
            format!("{print}:{DISABLED}"),
            format!(r"place:HKLM\{winlogon}:DefaultPassword"),
            format!("list:{winlogon}:DefaultPassword:x"),
            r"list:SYSTEM\CurrentControlSet\Control\Lsa:LimitBlankPasswordUse:1".into(),
            r"place:HKLM\SOFTWARE\Classes\exefile\shell:open".into(),
            format!(r"ifeo:{IFEO_KEY}\{DISABLED}:flags"),
            "profile:x".into(),
            "unknown:x".into(),
        ] {
            assert_eq!(Target::parse(&id), None, "{id}");
            assert!(set_enabled(&id, false).is_err(), "{id}");
        }
        assert!(set_enabled("profile:99", false).is_err());
        let found =
            Target::parse(r"place:HKLM\SOFTWARE\Classes\*\shellex\ContextMenuHandlers:7-Zip");
        assert!(
            matches!(found, Some(Target::Place { place, name: "7-Zip" }) if place.hive == Hive::Machine),
            "{found:?}"
        );
        let shell = format!(r"list:{winlogon}:Shell:C:\x.exe");
        let found = Target::parse(&shell);
        assert!(
            matches!(found, Some(Target::Item { list, item: r"C:\x.exe" }) if list.value == "Shell"),
            "{found:?}"
        );
    }

    #[test]
    fn what_windows_cannot_do_without_stays_on() {
        for id in ["service:RpcSs", "driver:disk", "driver:partmgr"] {
            assert_eq!(switch_of(id), AutorunSwitch::Required, "{id}");
            assert!(set_enabled(id, false).is_err(), "{id}");
        }
        for (value, item) in [
            ("Userinit", r"C:\Windows\system32\USERINIT.exe"),
            ("Shell", "explorer.exe"),
            ("Extensions", "lsasrv.dll"),
        ] {
            assert_eq!(item_switch(value, item), AutorunSwitch::Required, "{item}");
        }
        assert_eq!(
            item_switch("Userinit", r"C:\evil\notuserinit.exe"),
            AutorunSwitch::Risky
        );
        assert_eq!(switch_of("service:Spooler"), AutorunSwitch::Free);
        assert_eq!(switch_of("driver:Beep"), AutorunSwitch::Risky);
        assert_eq!(
            switch_of("driver:no-such-driver.sys"),
            AutorunSwitch::Unswitchable
        );
        assert_eq!(
            switch_of("known_dlls:x:kernel32"),
            AutorunSwitch::WindowsOwned
        );
    }

    /// Windows' own switch is used where there is one, and an entry that
    /// Sysinternals Autoruns moved away comes back all the same.
    #[test]
    fn a_flagged_entry_uses_the_flag() {
        let Some(scratch) = Scratch::new("flag") else {
            return;
        };
        let place = Place {
            hive: Hive::User,
            key: format!(r"{}\Providers", scratch.0),
            part: PlacePart::Subkeys,
            image: super::super::autoruns_places::Image::Name,
            category: tm_core::model::AutorunCategory::Winlogon,
            label: "",
            risky: true,
            flag: Some(("Disabled", 1)),
        };
        let live = scratch.key(r"Providers\{1}");
        set_place(&place, "{1}", false).unwrap();
        assert_eq!(live.get_u32("Disabled").unwrap(), 1);
        set_place(&place, "{1}", true).unwrap();
        assert_eq!(live.get_u32("Disabled").unwrap(), 0);

        scratch.key(r"Providers\AutorunsDisabled\{2}");
        set_place(&place, "{2}", true).unwrap();
        assert!(scratch.has(r"Providers\{2}"));
        assert!(!scratch.has(r"Providers\AutorunsDisabled\{2}"));
        assert!(set_place(&place, "{3}", false).is_err());
        assert!(!scratch.has(r"Providers\{3}"));
    }

    #[test]
    fn a_file_moves_beside_its_place_and_back() {
        let folder = std::env::temp_dir().join(format!("tm-autorun-file-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("profile.ps1");
        std::fs::write(&file, "1").unwrap();
        move_file(&file, false).unwrap();
        assert!(!file.exists() && folder.join(DISABLED).join("profile.ps1").is_file());
        std::fs::write(&file, "2").unwrap();
        assert!(move_file(&file, true).is_err(), "never over a newer file");
        std::fs::remove_file(&file).unwrap();
        move_file(&file, true).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "1");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_service_gets_its_start_type_back() {
        assert_eq!(restored_start(Some(2), false), 2);
        assert_eq!(restored_start(Some(0), true), 0);
        assert_eq!(restored_start(Some(0), false), START_DEMAND);
        assert_eq!(restored_start(Some(4), true), START_DEMAND);
        assert_eq!(restored_start(None, false), START_DEMAND);
    }

    #[test]
    fn only_the_users_own_logon_entries_stay_in_the_window() {
        assert!(!is_machine_wide(
            r"logon:reg:HKCU\Software\Microsoft\Windows\CurrentVersion\Run:App"
        ));
        assert!(is_machine_wide(
            r"logon:reg:HKLM\Software\Microsoft\Windows\CurrentVersion\Run:App"
        ));
        assert!(!is_machine_wide(r"logon:folder:user:C:\x\a.lnk"));
        assert!(is_machine_wide(r"logon:folder:common:C:\x\a.lnk"));
        assert!(is_machine_wide("service:Spooler"));
        assert!(is_machine_wide(&pending_rename_id(
            "PendingFileRenameOperations",
            r"\??\C:\nv.dll",
            "",
        )));
    }

    #[test]
    fn pending_rename_pairs_preserve_empty_delete_targets_across_round_trip() {
        let pairs = vec![
            (
                r"\??\C:\Program Files\NVIDIA\a.dll".to_string(),
                String::new(),
            ),
            (
                r"\??\C:\temp\new.dll".to_string(),
                r"!\??\C:\Program Files\App\old.dll".to_string(),
            ),
            (
                r"\??\C:\Program Files\NVIDIA\b.dll".to_string(),
                String::new(),
            ),
        ];
        let encoded = encode_pending_rename_pairs(&pairs);
        assert_eq!(parse_pending_rename_pairs(&encoded), pairs);
        assert_eq!(
            parse_pending_rename_pairs(&encode_pending_rename_pairs(&[])),
            vec![]
        );
    }

    #[test]
    fn pending_rename_target_validation_is_allowlisted_and_risky() {
        let valid = pending_rename_id("PendingFileRenameOperations", r"\??\C:\a.dll", "");
        assert_eq!(switch_of(&valid), AutorunSwitch::Risky);
        let valid2 = pending_rename_id(
            "PendingFileRenameOperations2",
            r"\??\C:\a.tmp",
            r"!\??\C:\b.dll",
        );
        assert_eq!(switch_of(&valid2), AutorunSwitch::Risky);

        // Unknown value names, empty source, or missing separator are rejected.
        assert_eq!(
            Target::parse("pending_rename:BootExecute:\\??\\C:\\a\t"),
            None
        );
        assert_eq!(
            Target::parse("pending_rename:PendingFileRenameOperations:\t"),
            None
        );
        assert_eq!(
            Target::parse("pending_rename:PendingFileRenameOperations:\\??\\C:\\a"),
            None
        );
    }

    #[test]
    fn pending_rename_switch_disables_and_restores_in_order() {
        let Some(scratch) = Scratch::new("pending_rename") else {
            return;
        };
        let key_path = format!(r"{}\Session Manager", scratch.0);
        let live = scratch.key("Session Manager");
        let val = "PendingFileRenameOperations";
        let a = (
            r"\??\C:\Program Files\NVIDIA\a.dll".to_string(),
            String::new(),
        );
        let b = (
            r"\??\C:\temp\b.tmp".to_string(),
            r"!\??\C:\Program Files\App\b.dll".to_string(),
        );
        let c = (
            r"\??\C:\Program Files\NVIDIA\c.dll".to_string(),
            String::new(),
        );
        write_pending_rename_pairs(&live, val, &[a.clone(), b.clone(), c.clone()]).unwrap();

        // Disable the first deletion: moves into AutorunsDisabled, B and C remain live.
        change_pending_rename(CURRENT_USER, &key_path, val, &a.0, &a.1, false).unwrap();
        let items = pending_rename_items(CURRENT_USER, &key_path, val);
        assert_eq!(
            items,
            vec![(b.clone(), true), (c.clone(), true), (a.clone(), false)]
        );

        // Re-enable A: returns to index 0 (before B and C), and AutorunsDisabled cleans up.
        change_pending_rename(CURRENT_USER, &key_path, val, &a.0, &a.1, true).unwrap();
        let items = pending_rename_items(CURRENT_USER, &key_path, val);
        assert_eq!(
            items,
            vec![(a.clone(), true), (b.clone(), true), (c.clone(), true)]
        );

        // Disable all three: active value is removed cleanly; re-enabling B recreates it.
        for pair in [&a, &b, &c] {
            change_pending_rename(CURRENT_USER, &key_path, val, &pair.0, &pair.1, false).unwrap();
        }
        assert!(live.get_value(val).is_err(), "empty active value removed");
        change_pending_rename(CURRENT_USER, &key_path, val, &b.0, &b.1, true).unwrap();
        assert_eq!(read_pending_rename_pairs(&live, val).unwrap(), vec![b]);
    }

    #[test]
    fn delete_refuses_protected_package_and_namespace_entries() {
        assert!(delete("known_dlls:ntdll").is_err());
        assert!(delete("service:RpcSs").is_err());
        assert!(delete("service:TaskManCoreService").is_err());
        assert!(delete("logon:package:Microsoft.WindowsTerminal_8wekyb3d8bbwe\\Start").is_err());
        assert!(
            delete(&format!(
                "winsock:{WINSOCK_NAMESPACE_CATALOG64_KEY}\\000000000001"
            ))
            .is_err()
        );
    }

    #[test]
    fn delete_part_and_list_and_pending_rename_remove_live_and_disabled() {
        let Some(scratch) = Scratch::new("delete_all") else {
            return;
        };
        // Value + subkey (live and disabled).
        let run = scratch.key("Run");
        run.set_string("LiveVal", "a.exe").unwrap();
        run.set_string("OffVal", "b.exe").unwrap();
        let run_path = format!(r"{}\Run", scratch.0);
        move_part(CURRENT_USER, &run_path, "OffVal", Part::Value, false).unwrap();
        delete_part(CURRENT_USER, &run_path, "LiveVal", Part::Value).unwrap();
        delete_part(CURRENT_USER, &run_path, "OffVal", Part::Value).unwrap();
        assert!(!exists(CURRENT_USER, &run_path, "LiveVal", Part::Value));
        assert!(!exists(
            CURRENT_USER,
            &format!(r"{run_path}\{DISABLED}"),
            "OffVal",
            Part::Value
        ));

        let sub = scratch.key(r"Addins\Foo");
        sub.set_string("FriendlyName", "Foo").unwrap();
        let addins_path = format!(r"{}\Addins", scratch.0);
        move_part(CURRENT_USER, &addins_path, "Foo", Part::Subkey, false).unwrap();
        delete_part(CURRENT_USER, &addins_path, "Foo", Part::Subkey).unwrap();
        assert!(!scratch.has(&format!(r"Addins\{DISABLED}\Foo")));

        // List item (live and disabled).
        let lsa = scratch.key("Lsa");
        let lsa_path = format!(r"{}\Lsa", scratch.0);
        write_list(
            &lsa,
            "Packages",
            &List {
                ty: Type::MultiString,
                items: vec!["one".into(), "two".into(), "three".into()],
                trailing: false,
            },
        )
        .unwrap();
        change_list(CURRENT_USER, &lsa_path, "Packages", "two", false).unwrap();
        delete_from_list(CURRENT_USER, &lsa_path, "Packages", "two").unwrap();
        delete_from_list(CURRENT_USER, &lsa_path, "Packages", "one").unwrap();
        assert_eq!(
            list_items(CURRENT_USER, &lsa_path, "Packages"),
            vec![("three".into(), true)]
        );

        // Pending rename (live and disabled).
        let sm = scratch.key("SM");
        let sm_path = format!(r"{}\SM", scratch.0);
        let a = (r"\??\C:\a.dll".to_string(), String::new());
        let b = (r"\??\C:\b.dll".to_string(), String::new());
        write_pending_rename_pairs(&sm, "PendingFileRenameOperations", &[a.clone(), b.clone()])
            .unwrap();
        change_pending_rename(
            CURRENT_USER,
            &sm_path,
            "PendingFileRenameOperations",
            &b.0,
            &b.1,
            false,
        )
        .unwrap();
        delete_pending_rename(
            CURRENT_USER,
            &sm_path,
            "PendingFileRenameOperations",
            &b.0,
            &b.1,
        )
        .unwrap();
        delete_pending_rename(
            CURRENT_USER,
            &sm_path,
            "PendingFileRenameOperations",
            &a.0,
            &a.1,
        )
        .unwrap();
        assert!(
            pending_rename_items(CURRENT_USER, &sm_path, "PendingFileRenameOperations").is_empty()
        );
    }

    #[test]
    fn jump_target_resolves_registry_tasks_packages_and_localized_last_key() {
        assert_eq!(
            jump_target(
                r"logon:reg:HKLM\Software\Wow6432Node\...\Run:Foo",
                r"HKLM\Software\Wow6432Node\...\Run"
            ),
            Some(JumpTarget::Registry(
                r"HKEY_LOCAL_MACHINE\Software\Wow6432Node\Microsoft\Windows\CurrentVersion\Run"
                    .into()
            ))
        );
        assert_eq!(
            jump_target(
                r"logon:package:Microsoft.WindowsTerminal_8wekyb3d8bbwe\StartTask",
                r"HKCU\...\AppModel\SystemAppData"
            ),
            Some(JumpTarget::Registry(
                r"HKEY_CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData\Microsoft.WindowsTerminal_8wekyb3d8bbwe\StartTask"
                    .into()
            ))
        );
        assert_eq!(
            jump_target(
                "scheduled_task:MyFolder\\MyTask",
                r"C:\Windows\System32\Tasks\MyFolder"
            ),
            Some(JumpTarget::TaskScheduler)
        );
        assert_eq!(
            jump_target(
                &pending_rename_id("PendingFileRenameOperations", r"\??\C:\a.dll", ""),
                r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\PendingFileRenameOperations"
            ),
            Some(JumpTarget::Registry(
                r"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Session Manager".into()
            ))
        );
        assert_eq!(
            jump_target(
                "known_dlls:ntdll",
                r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs"
            ),
            Some(JumpTarget::Registry(
                r"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs"
                    .into()
            ))
        );
        assert_eq!(
            jump_target("wmi:root\\subscription:Foo", "root\\subscription"),
            None
        );

        assert_eq!(
            format_regedit_last_key(None, r"HKEY_LOCAL_MACHINE\SOFTWARE\Run"),
            r"Computer\HKEY_LOCAL_MACHINE\SOFTWARE\Run"
        );
        assert_eq!(
            format_regedit_last_key(
                Some(r"Ordinateur\HKEY_CURRENT_USER\Software"),
                r"HKEY_LOCAL_MACHINE\SOFTWARE\Run"
            ),
            r"Ordinateur\HKEY_LOCAL_MACHINE\SOFTWARE\Run"
        );
    }
}
