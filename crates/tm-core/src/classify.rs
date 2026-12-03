//! Process classification into Windows-Task-Manager-like groups: Apps /
//! Background / System, plus Unknown when the platform cannot supply positive
//! ownership or desktop-role evidence. Pure logic, unit-tested.
//!
//! The native rule is deliberately conservative (Raymond Chen, "How does
//! Task Manager categorize processes as App, Background Process, or Windows
//! Process?"): a visible window makes an App, a *critical* process or one of
//! a short list of core OS images is a Windows process, and a process the
//! platform OBSERVED to be windowless is a Background process. The shell's own
//! session processes (Explorer, the shell infrastructure and experience hosts)
//! are Windows processes while they show no window, and an App when they do. What the
//! platform cannot answer for is [`ProcCategory::Unknown`], never a
//! Background made up from a missing observation. Microsoft-signed background
//! machinery (WMI Provider Host, SmartScreen, shell brokers, windowless
//! PowerShell) is therefore a Background process on a stock system, not a
//! Windows process.

use crate::model::ProcCategory;
use serde::{Deserialize, Serialize};

/// Kernel pseudo-process names that are not image files at all.
const KERNEL_NAMES: &[&str] = &[
    "system",
    "registry",
    "memory compression",
    "secure system",
    "system idle process",
    "[system process]",
    // Minimal processes Hyper-V creates for a utility VM's memory (WSL 2,
    // Windows Sandbox, containers). No image file backs them; native Task
    // Manager lists them with Memory Compression under Windows processes.
    "vmmem",
    "vmmemwsl",
];

/// Core Windows session/OS images. This is the conservative native set:
/// it is combined with `IsProcessCritical`, but NOT with "any Microsoft
/// binary under %SystemRoot%". Shell brokers (`RuntimeBroker`, `dllhost`,
/// `taskhostw`, `sihost`, ...), WMI hosts, SmartScreen and user-launchable
/// tools (`powershell.exe`, `cmd.exe`, `notepad.exe`) are Background unless
/// they own a visible window.
const WINDOWS_CORE_IMAGES: &[&str] = &[
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "lsaiso.exe",
    "svchost.exe",
    "winlogon.exe",
    "dwm.exe",
    "conhost.exe",
];

/// The interactive shell's own session processes. Unlike the core images
/// these are only Windows processes while they show no window: Explorer with
/// an open folder window is an App, exactly as in native Task Manager. They
/// are NOT tree boundaries ([`is_core_os_image`]): Explorer must stay
/// groupable as an app root.
const WINDOWS_SHELL_IMAGES: &[&str] = &["explorer.exe", "sihost.exe", "shellexperiencehost.exe"];

/// Unix kernel-thread name prefixes. These are absolute System evidence just
/// like Windows kernel pseudo-process names, but the trailing separator is
/// deliberate: a normal macOS application named "Migration Assistant" is not
/// the Linux `migration/<cpu>` kernel thread.
const UNIX_KERNEL_PREFIXES: &[&str] = &[
    "kworker/",
    "ksoftirqd/",
    "migration/",
    "rcu_",
    "watchdog/",
    "cpuhp/",
];

/// Unix user-space infrastructure names. A positive desktop App/Background
/// role can refine these; the name alone remains a conservative fallback for
/// older/unsupported collectors.
const UNIX_USERSPACE_INFRASTRUCTURE: &[&str] = &[
    "systemd",
    "systemd-journal",
    "systemd-udevd",
    "systemd-logind",
    "dbus-daemon",
    "dbus-broker",
    "launchd",
    "loginwindow",
    "windowserver",
];

fn normalize(name: &str) -> String {
    name.trim_start_matches('/').to_ascii_lowercase()
}

fn is_kernel_name(name_lower: &str) -> bool {
    KERNEL_NAMES.contains(&name_lower)
}

/// True only for the kernel's bare pseudo-process names.
///
/// The caller must still establish that the name came from the kernel. A
/// path-backed image can use any basename, including these names.
pub fn is_kernel_pseudo_name(name: &str) -> bool {
    is_kernel_name(&normalize(name))
}

fn is_unix_kernel_name(name_lower: &str) -> bool {
    let bare = name_lower
        .strip_prefix('[')
        .and_then(|name| name.strip_suffix(']'))
        .unwrap_or(name_lower);
    bare == "kthreadd"
        || bare == "kernel_task"
        || UNIX_KERNEL_PREFIXES
            .iter()
            .any(|prefix| bare.starts_with(prefix))
}

fn is_windows_core_image(name_lower: &str) -> bool {
    WINDOWS_CORE_IMAGES.contains(&name_lower)
}

fn is_windows_shell_image(name_lower: &str) -> bool {
    WINDOWS_SHELL_IMAGES.contains(&name_lower)
}

fn is_unix_userspace_infrastructure(name_lower: &str) -> bool {
    UNIX_USERSPACE_INFRASTRUCTURE
        .iter()
        .any(|name| name_lower.starts_with(name) || name_lower == *name)
}

fn matches_core(name_lower: &str) -> bool {
    is_kernel_name(name_lower)
        || is_unix_kernel_name(name_lower)
        || is_windows_core_image(name_lower)
        || is_unix_userspace_infrastructure(name_lower)
}

/// True for a kernel pseudo-process or a core OS image, by name alone.
///
/// The presentation layer uses the same set as process-tree boundaries, so
/// the platform and the UI cannot drift apart on what a core-name boundary is.
/// Classification still applies role/window precedence: Unix userspace names
/// are only a fallback, and Windows core images require accepted ownership.
pub fn is_core_os_image(name: &str) -> bool {
    matches_core(&normalize(name))
}

/// Positive desktop-session role evidence supplied by the platform.
///
/// This is deliberately only a role, not a window inventory. Linux derives it
/// from validated systemd cgroup membership and conservative per-process
/// desktop-launch metadata; native Wayland has no portable whole-window list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopRoleEvidence {
    App,
    Background,
    System,
    /// Authoritative Linux role collection ran, but the available cgroup and
    /// environment evidence could not support App, Background, or System.
    Unknown,
}

/// The platform whose name and PID rules apply to a classification decision.
///
/// Callers must choose explicitly rather than relying on which build is
/// running: snapshots and tests can be inspected on a host other than the
/// platform that produced them. `Unix` covers Linux and macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessPlatform {
    Windows,
    Unix,
}

/// Classification input gathered from a snapshot's raw fields.
#[derive(Debug, Clone)]
pub struct ClassifyInput<'a> {
    /// Selects the platform-specific hard System rules. Windows applies its
    /// PID 0-4 and core-image names; Unix applies kernel-thread names and its
    /// conservative userspace-infrastructure fallback.
    pub platform: ProcessPlatform,
    pub pid: u32,
    pub name: &'a str,
    /// Window ownership when the platform could observe it. `None` means the
    /// platform cannot answer for this process; it must not become a negative
    /// "no window" fact.
    pub has_window: Option<bool>,
    /// Windows `IsProcessCritical`. `None` when it could not be queried;
    /// unknown must never be read as "critical".
    pub critical: Option<bool>,
    /// Positive signal that the executable is Microsoft-published from a
    /// Windows-owned path. Rejects BOTH of [`classify`]'s name matches: a
    /// spoofed core image name (a third-party `svchost.exe` in a user directory
    /// must not become a Windows process) and a file that merely carries a
    /// kernel pseudo-process's bare name.
    ///
    /// `None` = metadata unavailable, so a known core image name is trusted and
    /// a bare kernel pseudo-name stays System. `Some(false)` therefore MEANS the
    /// caller proved the executable is a real file outside a Windows-owned
    /// location — a caller that cannot tell "no image at all" from "an image
    /// that is not under `%SystemRoot%`" must pass `None` for the kernel names,
    /// or the kernel's own rows stop being System.
    pub windows_owned: Option<bool>,
    /// Desktop-session role evidence. `None` means the platform supplied no
    /// authoritative marker; [`DesktopRoleEvidence::Unknown`] means collection
    /// ran but could not support a role. Neither means "windowless".
    pub desktop_role: Option<DesktopRoleEvidence>,
}

/// Precedence: platform-specific hard System evidence, a positive System
/// desktop role, observed window ownership, positive desktop App/Background
/// evidence, userspace Unix infrastructure-name fallback, then Unknown. A
/// missing window observation is never a negative window fact.
pub fn classify(input: ClassifyInput<'_>) -> ProcCategory {
    let name = normalize(input.name);

    match input.platform {
        ProcessPlatform::Windows => {
            if input.pid <= 4 {
                return ProcCategory::System;
            }
            // Kernel pseudo-processes have no image file. A real image with a
            // kernel-like basename still carries ownership evidence, so it
            // must not inherit System merely from its name.
            if is_kernel_name(&name) && input.windows_owned.is_none() {
                return ProcCategory::System;
            }
            if input.critical == Some(true) {
                return ProcCategory::System;
            }
            if is_windows_core_image(&name) && input.windows_owned.unwrap_or(true) {
                return ProcCategory::System;
            }
        }
        ProcessPlatform::Unix => {
            // Unix `critical` and `windows_owned` fields are Windows-only
            // evidence and must not leak into the Unix decision.
            if is_unix_kernel_name(&name) {
                return ProcCategory::System;
            }
        }
    }

    // system.slice/init.scope membership is positive system evidence. It
    // must win over a window: a system service may own a window without
    // becoming an application.
    if input.desktop_role == Some(DesktopRoleEvidence::System) {
        return ProcCategory::System;
    }

    // The shell's session processes without a window, under the same spoof
    // guard as the core images. Unknown window ownership does not demote them
    // either: the name and ownership are the evidence here, not the window.
    if input.platform == ProcessPlatform::Windows
        && input.has_window != Some(true)
        && is_windows_shell_image(&name)
        && input.windows_owned.unwrap_or(true)
    {
        return ProcCategory::System;
    }

    match input.has_window {
        Some(true) => ProcCategory::App,
        Some(false) => ProcCategory::Background,
        None => match input.desktop_role {
            Some(DesktopRoleEvidence::App) => ProcCategory::App,
            Some(DesktopRoleEvidence::Background) => ProcCategory::Background,
            Some(DesktopRoleEvidence::System) => ProcCategory::System,
            Some(DesktopRoleEvidence::Unknown) => ProcCategory::Unknown,
            None if input.platform == ProcessPlatform::Unix
                && is_unix_userspace_infrastructure(&name) =>
            {
                ProcCategory::System
            }
            None => ProcCategory::Unknown,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify_win(
        pid: u32,
        name: &str,
        has_window: bool,
        critical: Option<bool>,
        windows_owned: Option<bool>,
    ) -> ProcCategory {
        classify(ClassifyInput {
            platform: ProcessPlatform::Windows,
            pid,
            name,
            has_window: Some(has_window),
            critical,
            windows_owned,
            desktop_role: None,
        })
    }

    fn classify_unix(
        pid: u32,
        name: &str,
        has_window: Option<bool>,
        desktop_role: Option<DesktopRoleEvidence>,
    ) -> ProcCategory {
        classify(ClassifyInput {
            platform: ProcessPlatform::Unix,
            pid,
            name,
            has_window,
            critical: None,
            windows_owned: None,
            desktop_role,
        })
    }

    #[test]
    fn windowed_process_is_app() {
        assert_eq!(
            classify_win(4000, "firefox.exe", true, None, Some(false)),
            ProcCategory::App
        );
    }

    #[test]
    fn windowed_windows_tool_is_still_an_app() {
        // Native: a visible window wins. System32 tools the user launched
        // (regedit, mmc, notepad) are Apps, not Windows processes.
        assert_eq!(
            classify_win(4000, "regedit.exe", true, None, Some(true)),
            ProcCategory::App
        );
    }

    #[test]
    fn svchost_is_system_even_without_window() {
        assert_eq!(
            classify_win(1200, "svchost.exe", false, None, Some(true)),
            ProcCategory::System
        );
    }

    #[test]
    fn core_os_image_without_metadata_is_still_system() {
        // Protected processes often refuse metadata queries; the name is
        // enough when ownership is genuinely unknown.
        assert_eq!(
            classify_win(700, "csrss.exe", false, None, None),
            ProcCategory::System
        );
    }

    #[test]
    fn spoofed_core_image_name_is_not_system() {
        // A third-party binary named svchost.exe in a user directory has
        // readable metadata that says it is NOT Windows-owned.
        assert_eq!(
            classify_win(9000, "svchost.exe", false, None, Some(false)),
            ProcCategory::Background
        );
    }

    #[test]
    fn critical_process_is_system_even_with_unknown_name() {
        assert_eq!(
            classify_win(3000, "vendor-protector.exe", false, Some(true), Some(false)),
            ProcCategory::System
        );
    }

    #[test]
    fn unknown_critical_state_is_not_critical() {
        assert_eq!(
            classify_win(3000, "vendor-protector.exe", false, None, Some(false)),
            ProcCategory::Background
        );
    }

    #[test]
    fn unknown_window_ownership_is_not_a_negative_window_fact() {
        assert_eq!(
            classify(ClassifyInput {
                platform: ProcessPlatform::Windows,
                pid: 3000,
                name: "app",
                has_window: None,
                critical: None,
                windows_owned: None,
                desktop_role: None,
            }),
            ProcCategory::Unknown
        );
    }

    #[test]
    fn desktop_roles_classify_only_when_window_evidence_is_absent() {
        let category = |has_window, desktop_role| {
            classify(ClassifyInput {
                platform: ProcessPlatform::Windows,
                pid: 3000,
                name: "desktop-app",
                has_window,
                critical: None,
                windows_owned: None,
                desktop_role,
            })
        };
        assert_eq!(
            category(None, Some(DesktopRoleEvidence::App)),
            ProcCategory::App
        );
        assert_eq!(
            category(None, Some(DesktopRoleEvidence::Background)),
            ProcCategory::Background
        );
        assert_eq!(
            category(Some(true), Some(DesktopRoleEvidence::Background)),
            ProcCategory::App
        );
        assert_eq!(
            category(Some(false), Some(DesktopRoleEvidence::App)),
            ProcCategory::Background
        );
    }

    #[test]
    fn system_role_wins_over_window_evidence() {
        let category = |has_window, desktop_role| {
            classify(ClassifyInput {
                platform: ProcessPlatform::Windows,
                pid: 3000,
                name: "desktop-infrastructure",
                has_window,
                critical: None,
                windows_owned: None,
                desktop_role,
            })
        };
        assert_eq!(
            category(Some(true), Some(DesktopRoleEvidence::System)),
            ProcCategory::System
        );
        assert_eq!(
            category(Some(false), Some(DesktopRoleEvidence::System)),
            ProcCategory::System
        );
        assert_eq!(
            classify(ClassifyInput {
                platform: ProcessPlatform::Windows,
                pid: 3000,
                name: "svchost.exe",
                has_window: Some(true),
                critical: None,
                windows_owned: Some(true),
                desktop_role: Some(DesktopRoleEvidence::App),
            }),
            ProcCategory::System
        );
    }

    #[test]
    fn classification_precedence_is_system_window_negative_app_background_unknown() {
        let category = |has_window, desktop_role| {
            classify(ClassifyInput {
                platform: ProcessPlatform::Windows,
                pid: 3000,
                name: "desktop-process",
                has_window,
                critical: None,
                windows_owned: None,
                desktop_role,
            })
        };
        assert_eq!(
            category(None, Some(DesktopRoleEvidence::System)),
            ProcCategory::System
        );
        assert_eq!(
            category(Some(true), Some(DesktopRoleEvidence::App)),
            ProcCategory::App
        );
        assert_eq!(
            category(Some(false), Some(DesktopRoleEvidence::App)),
            ProcCategory::Background
        );
        assert_eq!(
            category(None, Some(DesktopRoleEvidence::App)),
            ProcCategory::App
        );
        assert_eq!(
            category(None, Some(DesktopRoleEvidence::Background)),
            ProcCategory::Background
        );
        assert_eq!(category(None, None), ProcCategory::Unknown);
    }

    #[test]
    fn microsoft_background_machinery_is_background() {
        // Observed in native Windows 11 Task Manager's Background processes
        // list; the old "Microsoft + %SystemRoot%" rule mislabelled all of
        // these as Windows processes.
        for name in [
            "WmiPrvSE.exe",
            "smartscreen.exe",
            "fontdrvhost.exe",
            "TextInputHost.exe",
            "WUDFHost.exe",
            "RuntimeBroker.exe",
            "dllhost.exe",
            "taskhostw.exe",
            "StartMenuExperienceHost.exe",
            "SearchHost.exe",
            "powershell.exe",
            "cmd.exe",
        ] {
            assert_eq!(
                classify_win(3000, name, false, None, Some(true)),
                ProcCategory::Background,
                "{name} must stay Background"
            );
        }
    }

    #[test]
    fn windowless_shell_session_processes_are_windows_processes() {
        // Native Windows 11 Task Manager (side-by-side capture, 2026-12-03)
        // lists none of these under Background processes: Explorer without a
        // folder window, the shell infrastructure host and the shell
        // experience host are Windows processes.
        for name in ["explorer.exe", "sihost.exe", "ShellExperienceHost.exe"] {
            assert_eq!(
                classify_win(3000, name, false, None, Some(true)),
                ProcCategory::System,
                "{name} without a window is a Windows process"
            );
            assert_eq!(
                classify(ClassifyInput {
                    platform: ProcessPlatform::Windows,
                    pid: 3000,
                    name,
                    has_window: None,
                    critical: None,
                    windows_owned: None,
                    desktop_role: None,
                }),
                ProcCategory::System,
                "{name}: unknown window ownership is not a reason to demote it"
            );
        }
    }

    #[test]
    fn explorer_with_a_window_is_an_app_and_not_a_tree_boundary() {
        assert_eq!(
            classify_win(3000, "explorer.exe", true, None, Some(true)),
            ProcCategory::App
        );
        // Programs launched from Explorer group under it as an app root; a
        // core-image boundary would split them off.
        assert!(!is_core_os_image("explorer.exe"));
        assert!(!is_core_os_image("sihost.exe"));
    }

    #[test]
    fn a_spoofed_shell_image_name_is_not_a_windows_process() {
        assert_eq!(
            classify_win(3000, "explorer.exe", false, None, Some(false)),
            ProcCategory::Background
        );
    }

    #[test]
    fn utility_vm_memory_processes_are_windows_processes() {
        for name in ["vmmemWSL", "vmmem"] {
            assert_eq!(
                classify_win(3000, name, false, None, None),
                ProcCategory::System,
                "{name} has no image file and is kernel-created"
            );
            assert_eq!(
                classify_win(3000, name, false, None, Some(false)),
                ProcCategory::Background,
                "a real file named {name} borrows the name"
            );
        }
    }

    #[test]
    fn shell_names_do_not_leak_into_unix_classification() {
        assert_eq!(
            classify_unix(3000, "explorer.exe", Some(false), None),
            ProcCategory::Background
        );
    }

    #[test]
    fn third_party_service_is_background() {
        assert_eq!(
            classify_win(3000, "vendor-service.exe", false, None, Some(false)),
            ProcCategory::Background
        );
    }

    #[test]
    fn windows_low_pids_are_system() {
        assert_eq!(
            classify_win(4, "System", false, Some(true), None),
            ProcCategory::System
        );
        assert_eq!(
            classify_win(0, "System Idle Process", false, None, None),
            ProcCategory::System
        );
    }

    #[test]
    fn unix_kernel_threads_are_system() {
        assert_eq!(
            classify_unix(55, "kworker/u16:2", Some(false), None),
            ProcCategory::System
        );
        assert_eq!(
            classify_unix(1, "systemd", None, None),
            ProcCategory::System
        );
        assert_eq!(
            classify_unix(66, "[kworker/0:1]", Some(false), None),
            ProcCategory::System
        );
    }

    #[test]
    fn windows_does_not_apply_unix_kernel_name_rules() {
        for name in ["migration.exe", "kworker.exe", "systemd", "dbus-daemon"] {
            assert_eq!(
                classify_win(3000, name, false, None, Some(false)),
                ProcCategory::Background,
                "{name} must not inherit a Unix name rule on Windows"
            );
        }
    }

    #[test]
    fn kernel_pseudo_names_require_positive_kernel_evidence_on_windows() {
        assert_eq!(
            classify_win(3000, "Registry", false, None, Some(false)),
            ProcCategory::Background,
            "a user image named Registry is not a kernel pseudo-process"
        );
        assert_eq!(
            classify_win(3000, "Registry", false, None, None),
            ProcCategory::System,
            "the kernel's bare pseudo-process name remains trusted"
        );
    }

    #[test]
    fn macos_application_names_do_not_match_linux_kernel_prefixes() {
        assert_eq!(
            classify_unix(3000, "Migration Assistant", None, None),
            ProcCategory::Unknown,
            "macOS application names must not match Linux kernel threads"
        );
        assert_eq!(
            classify_unix(3000, "[not-a-kernel-thread]", None, None),
            ProcCategory::Unknown,
            "an arbitrary bracketed executable is not kernel evidence"
        );
    }

    #[test]
    fn unix_low_pids_are_not_assumed_system() {
        for pid in 1..=4 {
            assert_eq!(
                classify_unix(pid, "container-worker", None, None),
                ProcCategory::Unknown,
                "PID {pid} has no Windows-style boot-process meaning on Unix"
            );
        }
    }

    #[test]
    fn positive_desktop_role_refines_unix_userspace_infrastructure_names() {
        for name in ["systemd", "dbus-daemon", "dbus-broker"] {
            assert_eq!(
                classify(ClassifyInput {
                    platform: ProcessPlatform::Unix,
                    pid: 3000,
                    name,
                    has_window: None,
                    critical: None,
                    windows_owned: None,
                    desktop_role: Some(DesktopRoleEvidence::Background),
                }),
                ProcCategory::Background,
                "{name} inside a validated user session is user infrastructure"
            );
        }

        for name in ["systemd-journald", "dbus-daemon", "dbus-broker"] {
            assert_eq!(
                classify(ClassifyInput {
                    platform: ProcessPlatform::Unix,
                    pid: 3000,
                    name,
                    has_window: None,
                    critical: None,
                    windows_owned: None,
                    desktop_role: Some(DesktopRoleEvidence::System),
                }),
                ProcCategory::System,
                "{name} in system.slice remains a system process"
            );
        }
    }

    #[test]
    fn hard_kernel_and_windows_evidence_wins_over_a_desktop_role() {
        for (pid, name) in [(1, "[kworker/0:1]"), (3000, "kworker/u16:2")] {
            assert_eq!(
                classify_unix(pid, name, None, Some(DesktopRoleEvidence::Background)),
                ProcCategory::System,
                "{name} must remain hard System evidence"
            );
        }
        assert_eq!(
            classify_win(3000, "svchost.exe", false, None, Some(true)),
            ProcCategory::System,
            "a verified Windows core image must remain hard System evidence"
        );
    }

    #[test]
    fn positive_unix_roles_win_over_userspace_names_even_at_low_pids() {
        for (pid, name) in [(1, "systemd"), (2, "dbus-daemon"), (3, "dbus-broker")] {
            assert_eq!(
                classify_unix(pid, name, None, Some(DesktopRoleEvidence::Background)),
                ProcCategory::Background,
                "{name} inside an authoritative user session is not a Windows boot PID"
            );
        }
    }

    #[test]
    fn unix_ignores_windows_only_critical_and_ownership_evidence() {
        assert_eq!(
            classify(ClassifyInput {
                platform: ProcessPlatform::Unix,
                pid: 3000,
                name: "vendor-protector",
                has_window: Some(false),
                critical: Some(true),
                windows_owned: Some(true),
                desktop_role: None,
            }),
            ProcCategory::Background
        );
    }

    #[test]
    fn authoritative_unknown_does_not_become_a_desktop_fact() {
        assert_eq!(
            classify(ClassifyInput {
                platform: ProcessPlatform::Unix,
                pid: 3000,
                name: "dbus-daemon",
                has_window: None,
                critical: None,
                windows_owned: None,
                desktop_role: Some(DesktopRoleEvidence::Unknown),
            }),
            ProcCategory::Unknown
        );
    }

    #[test]
    fn legacy_unknown_platform_evidence_retains_the_unix_name_fallback() {
        assert_eq!(
            classify(ClassifyInput {
                platform: ProcessPlatform::Unix,
                pid: 3000,
                name: "dbus-daemon",
                has_window: None,
                critical: None,
                windows_owned: None,
                desktop_role: None,
            }),
            ProcCategory::System
        );
    }

    #[test]
    fn case_insensitive() {
        assert_eq!(
            classify_win(700, "SVCHOST.EXE", false, None, Some(true)),
            ProcCategory::System
        );
        assert_eq!(
            classify_win(700, "Svchost.Exe", false, None, Some(false)),
            ProcCategory::Background
        );
    }

    #[test]
    fn core_image_set_matches_the_classifier() {
        assert!(is_core_os_image("SERVICES.EXE"));
        assert!(is_core_os_image("conhost.exe"));
        assert!(is_core_os_image("Memory Compression"));
        assert!(!is_core_os_image("fontdrvhost.exe"));
        assert!(!is_core_os_image("WmiPrvSE.exe"));
        assert!(!is_core_os_image("explorer.exe"));
    }
}
