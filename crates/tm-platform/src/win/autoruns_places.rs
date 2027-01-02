//! The registry places whose entries all have the same form.
//!
//! One table serves the scanner ([`super::autoruns`]) and the switch
//! ([`super::autoruns_switch`]), so what is listed and what can be switched are
//! the same places. Entries with a form of their own (services, tasks, image
//! options, KnownDLLs, Winsock, WMI) have their own code there.

use std::sync::LazyLock;

use tm_core::model::AutorunCategory as Category;

use super::win32::registry::{CURRENT_USER, Key, LOCAL_MACHINE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hive {
    Machine,
    User,
}

impl Hive {
    pub fn key(self) -> &'static Key {
        match self {
            Self::Machine => LOCAL_MACHINE,
            Self::User => CURRENT_USER,
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Machine => "HKLM",
            Self::User => "HKCU",
        }
    }
}

/// What in the key is an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    /// Every text value.
    Values,
    /// These values only; the key holds other things too.
    Named(&'static [&'static str]),
    /// Every subkey.
    Subkeys,
}

/// Where an entry names the image it loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Image {
    /// The value is a command or a path.
    Text,
    /// The first of these values of the subkey is. Without one of them the
    /// subkey starts nothing.
    SubText(&'static [&'static str]),
    /// The name is a class id.
    Name,
    /// The name is a class id, or else the subkey's default value.
    NameOrDefault,
    /// This value of the subkey is a class id.
    SubClass(&'static str),
    /// The subkey is a class id registered for the user alone. Listed when it
    /// takes the place of a class of the machine with another image.
    Override,
    /// The name is an Office add-in's program id.
    AddIn,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub hive: Hive,
    pub key: String,
    pub part: Part,
    pub image: Image,
    pub category: Category,
    /// Put in front of the entry's name, unless empty.
    pub label: &'static str,
    /// Switching an entry off can lock the user out or cut the network.
    pub risky: bool,
    /// The value with which Windows itself switches a subkey off, and what it
    /// is then. Other entries are moved away.
    pub flag: Option<(&'static str, u32)>,
}

impl Place {
    /// The id of the entry `name`, and with an empty name what all of them
    /// begin with.
    pub fn id(&self, name: &str) -> String {
        format!("place:{}\\{}:{name}", self.hive.short(), self.key)
    }

    pub fn location(&self) -> String {
        format!("{}\\{}", self.hive.short(), self.key)
    }

    fn risky(mut self) -> Self {
        self.risky = true;
        self
    }

    fn flag(mut self, name: &'static str, off: u32) -> Self {
        self.flag = Some((name, off));
        self
    }
}

/// A value that lists several entries.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ListPlace {
    pub key: &'static str,
    pub value: &'static str,
    pub category: Category,
}

impl ListPlace {
    pub fn id(&self, item: &str) -> String {
        format!("list:{}:{}:{item}", self.key, self.value)
    }
}

const WINLOGON: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon";
const WINDOWS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Windows";
pub(super) const WINDOWS_32: &str =
    r"SOFTWARE\Wow6432Node\Microsoft\Windows NT\CurrentVersion\Windows";
const LSA: &str = r"SYSTEM\CurrentControlSet\Control\Lsa";
pub(super) const SESSION_MANAGER: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager";

/// `REG_MULTI_SZ` `(source, target)` pair values executed by `smss.exe` early
/// at boot (`MoveFileExW(..., MOVEFILE_DELAY_UNTIL_REBOOT)`).
pub(super) const PENDING_FILE_RENAME_VALUES: &[&str] = &[
    "PendingFileRenameOperations",
    "PendingFileRenameOperations2",
];

pub(super) const LISTS: &[ListPlace] = &{
    const fn list(key: &'static str, value: &'static str, category: Category) -> ListPlace {
        ListPlace {
            key,
            value,
            category,
        }
    }
    [
        list(WINLOGON, "Userinit", Category::Winlogon),
        list(WINLOGON, "Shell", Category::Winlogon),
        list(WINLOGON, "System", Category::Winlogon),
        list(WINDOWS, "AppInit_DLLs", Category::AppInitDLLs),
        list(WINDOWS_32, "AppInit_DLLs", Category::AppInitDLLs),
        list(LSA, "Authentication Packages", Category::Lsa),
        list(LSA, "Security Packages", Category::Lsa),
        list(LSA, "Notification Packages", Category::Lsa),
        list(
            r"SYSTEM\CurrentControlSet\Control\Lsa\OSConfig",
            "Security Packages",
            Category::Lsa,
        ),
        list(
            r"SYSTEM\CurrentControlSet\Control\LsaExtensionConfig\LsaSrv",
            "Extensions",
            Category::Lsa,
        ),
        list(
            r"SYSTEM\CurrentControlSet\Control\SecurityProviders",
            "SecurityProviders",
            Category::Lsa,
        ),
        list(
            r"SYSTEM\CurrentControlSet\Control\NetworkProvider\Order",
            "ProviderOrder",
            Category::NetworkProviders,
        ),
        list(SESSION_MANAGER, "BootExecute", Category::BootExecute),
        list(SESSION_MANAGER, "SetupExecute", Category::BootExecute),
        list(SESSION_MANAGER, "Execute", Category::BootExecute),
        list(SESSION_MANAGER, "PlatformExecute", Category::BootExecute),
        list(SESSION_MANAGER, "S0InitialCommand", Category::BootExecute),
    ]
};

/// Shell extension handlers below `SOFTWARE\Classes`. Their DLLs load into
/// Explorer when the user deals with a matching object.
const SHELLEX_HANDLERS: &[(&str, &str)] = &[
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
        r"Directory\Background\shellex\ContextMenuHandlers",
        "BackgroundContextMenuHandler",
    ),
    (
        r"Drive\shellex\ContextMenuHandlers",
        "DriveContextMenuHandler",
    ),
    (r"Drive\shellex\DragDropHandlers", "DriveDragDropHandler"),
    (
        r"Folder\shellex\ContextMenuHandlers",
        "FolderContextMenuHandler",
    ),
    (r"Folder\shellex\DragDropHandlers", "FolderDragDropHandler"),
    (
        r"Folder\shellex\PropertySheetHandlers",
        "FolderPropertySheetHandler",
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

const OFFICE_PROGRAMS: [&str; 8] = [
    "Access",
    "Excel",
    "MS Project",
    "OneNote",
    "Outlook",
    "PowerPoint",
    "Visio",
    "Word",
];

/// Class categories whose instances load into every program that plays media.
const MEDIA_CATEGORIES: [(&str, &str); 4] = [
    ("{083863F1-70DE-11d0-BD40-00A0C911CE86}", "DirectShow"),
    ("{ABE3B9A4-257D-4B97-BD1A-294AF496222E}", "ImagingEncoder"),
    ("{AC757296-3522-4E11-9862-C17BE5A1767E}", "ImagingFormat"),
    ("{7ED96837-96F0-4812-B211-F13C24117ED3}", "ImagingDecoder"),
];

pub(super) static PLACES: LazyLock<Vec<Place>> = LazyLock::new(places);

fn places() -> Vec<Place> {
    use Hive::{Machine, User};
    let place = |hive, key: &str, part, image, category, label| Place {
        hive,
        key: key.to_string(),
        part,
        image,
        category,
        label,
        risky: false,
        flag: None,
    };
    const CV: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion";
    const CV_32: &str = r"SOFTWARE\Wow6432Node\Microsoft\Windows\CurrentVersion";
    const NT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    const NT_32: &str = r"SOFTWARE\Wow6432Node\Microsoft\Windows NT\CurrentVersion";
    let text = |hive, key: &str, category, label| {
        place(hive, key, Part::Values, Image::Text, category, label)
    };
    let named = |hive, key: &str, names, category, label| {
        place(hive, key, Part::Named(names), Image::Text, category, label)
    };
    let mut all = Vec::new();

    // ---- Logon
    for (hive, key) in [
        (Machine, format!(r"{CV}\RunOnce")),
        (Machine, format!(r"{CV_32}\RunOnce")),
        (User, format!(r"{CV}\RunOnce")),
    ] {
        all.push(text(hive, &key, Category::Logon, "RunOnce"));
    }
    for hive in [Machine, User] {
        let policies = format!(r"{CV}\Policies");
        all.push(text(
            hive,
            &format!(r"{policies}\Explorer\Run"),
            Category::Logon,
            "Policy",
        ));
        all.push(named(
            hive,
            &format!(r"{policies}\System"),
            &["Shell"],
            Category::Logon,
            "Policy",
        ));
        all.push(named(
            hive,
            r"SOFTWARE\Microsoft\Command Processor",
            &["AutoRun"],
            Category::Logon,
            "Command Processor",
        ));
    }
    for key in [
        r"SOFTWARE\Microsoft\Active Setup\Installed Components",
        r"SOFTWARE\Wow6432Node\Microsoft\Active Setup\Installed Components",
    ] {
        all.push(place(
            Machine,
            key,
            Part::Subkeys,
            Image::SubText(&["StubPath"]),
            Category::Logon,
            "Active Setup",
        ));
    }
    all.push(named(User, WINDOWS, &["Load", "Run"], Category::Logon, ""));
    all.push(named(User, WINLOGON, &["Shell"], Category::Logon, ""));
    all.push(named(
        User,
        "Environment",
        &["UserInitMprLogonScript"],
        Category::Logon,
        "",
    ));
    all.push(named(
        User,
        r"Control Panel\Desktop",
        &["SCRNSAVE.EXE"],
        Category::Logon,
        "",
    ));

    // ---- Winlogon
    all.push(named(
        Machine,
        WINLOGON,
        &["GinaDLL", "UIHost", "Notify"],
        Category::Winlogon,
        "",
    ));
    for (key, label) in [
        ("Credential Providers", "Credential Provider"),
        ("Credential Provider Filters", "Credential Provider Filter"),
        ("PLAP Providers", "PLAP Provider"),
    ] {
        let key = format!(r"{CV}\Authentication\{key}");
        let place = place(
            Machine,
            &key,
            Part::Subkeys,
            Image::Name,
            Category::Winlogon,
            label,
        );
        all.push(place.risky().flag("Disabled", 1));
    }
    all.push(
        place(
            Machine,
            &format!(r"{NT}\Winlogon\GPExtensions"),
            Part::Subkeys,
            Image::SubText(&["DllName"]),
            Category::Winlogon,
            "Group Policy",
        )
        .risky(),
    );
    all.push(
        named(
            Machine,
            r"SYSTEM\CurrentControlSet\Control\SafeBoot",
            &["AlternateShell"],
            Category::Winlogon,
            "",
        )
        .risky(),
    );

    // ---- Image options, and what runs when a program crashes or ends
    all.push(place(
        Machine,
        &format!(r"{NT}\SilentProcessExit"),
        Part::Subkeys,
        Image::SubText(&["MonitorProcess"]),
        Category::IFEO,
        "SilentProcessExit",
    ));
    for nt in [NT, NT_32] {
        let key = format!(r"{nt}\AeDebug");
        all.push(named(
            Machine,
            &key,
            &["Debugger"],
            Category::IFEO,
            "AeDebug",
        ));
    }
    all.push(named(
        Machine,
        r"SOFTWARE\Microsoft\Windows\Windows Error Reporting\Hangs",
        &["Debugger"],
        Category::IFEO,
        "Hangs",
    ));

    all.push(text(
        Machine,
        &format!(r"{SESSION_MANAGER}\AppCertDlls"),
        Category::AppInitDLLs,
        "AppCertDlls",
    ));
    all.push(text(
        Machine,
        r"SOFTWARE\Microsoft\Netsh",
        Category::NetworkProviders,
        "netsh",
    ));
    all.push(
        place(
            Machine,
            r"SYSTEM\CurrentControlSet\Services\W32Time\TimeProviders",
            Part::Subkeys,
            Image::SubText(&["DllName"]),
            Category::Services,
            "Time Provider",
        )
        .flag("Enabled", 0),
    );

    // ---- Printing
    for (key, label) in [
        (r"Monitors", "Monitor"),
        (r"Providers", "Provider"),
        (
            r"Environments\Windows x64\Print Processors",
            "Print Processor",
        ),
        (
            r"Environments\Windows ARM64\Print Processors",
            "Print Processor",
        ),
    ] {
        all.push(place(
            Machine,
            &format!(r"SYSTEM\CurrentControlSet\Control\Print\{key}"),
            Part::Subkeys,
            Image::SubText(&["Driver"]),
            Category::PrintMonitors,
            label,
        ));
    }

    // ---- Explorer
    for cv in [CV, CV_32] {
        let explorer = |key: &str, part, image, label| {
            place(
                Machine,
                &format!(r"{cv}\Explorer\{key}"),
                part,
                image,
                Category::Explorer,
                label,
            )
        };
        all.push(explorer(
            "ShellExecuteHooks",
            Part::Values,
            Image::Name,
            "ShellExecuteHook",
        ));
        for (key, image, label) in [
            ("ShellServiceObjects", Image::Name, "ShellServiceObject"),
            (
                "Browser Helper Objects",
                Image::Name,
                "Browser Helper Object",
            ),
            (
                "ShellIconOverlayIdentifiers",
                Image::NameOrDefault,
                "IconOverlay",
            ),
        ] {
            all.push(explorer(key, Part::Subkeys, image, label));
        }
    }
    for hive in [Machine, User] {
        let class = |key: &str, image, label| {
            place(
                hive,
                &format!(r"SOFTWARE\Classes\{key}"),
                Part::Subkeys,
                image,
                Category::Explorer,
                label,
            )
        };
        for (key, label) in SHELLEX_HANDLERS {
            all.push(class(key, Image::NameOrDefault, label));
        }
        all.push(class(
            r"Protocols\Filter",
            Image::SubClass("CLSID"),
            "Protocol Filter",
        ));
        all.push(class(
            r"Protocols\Handler",
            Image::SubClass("CLSID"),
            "Protocol Handler",
        ));
    }
    all.push(place(
        User,
        r"SOFTWARE\Classes\CLSID",
        Part::Subkeys,
        Image::Override,
        Category::Explorer,
        "COM override",
    ));

    // ---- Codecs
    for (hive, key, label) in [
        (Machine, format!(r"{NT}\Drivers32"), ""),
        (Machine, format!(r"{NT_32}\Drivers32"), "32-bit"),
        (User, format!(r"{NT}\Drivers32"), ""),
        (Machine, format!(r"{NT}\Font Drivers"), "Font Driver"),
    ] {
        all.push(text(hive, &key, Category::Codecs, label));
    }
    for (category, label) in MEDIA_CATEGORIES {
        for classes in [r"SOFTWARE\Classes", r"SOFTWARE\Classes\Wow6432Node"] {
            all.push(place(
                Machine,
                &format!(r"{classes}\CLSID\{category}\Instance"),
                Part::Subkeys,
                Image::SubClass("CLSID"),
                Category::Codecs,
                label,
            ));
        }
    }

    // ---- Office
    for program in OFFICE_PROGRAMS {
        for (hive, software) in [
            (Machine, "SOFTWARE"),
            (Machine, r"SOFTWARE\Wow6432Node"),
            (User, "SOFTWARE"),
        ] {
            all.push(place(
                hive,
                &format!(r"{software}\Microsoft\Office\{program}\Addins"),
                Part::Subkeys,
                Image::AddIn,
                Category::Office,
                program,
            ));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An id is looked up by what it begins with.
    #[test]
    fn places_are_distinct() {
        let mut seen = std::collections::HashSet::new();
        for place in PLACES.iter() {
            assert!(
                seen.insert((
                    place.id("").to_ascii_lowercase(),
                    place.part == Part::Subkeys
                )),
                "{place:?}"
            );
            assert!(!place.key.contains(':'), "{place:?}");
        }
        for list in LISTS {
            assert!(
                seen.insert((list.id("").to_ascii_lowercase(), false)),
                "{list:?}"
            );
        }
    }
}
