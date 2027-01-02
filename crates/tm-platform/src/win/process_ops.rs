//! Per-process control operations: kill, suspend, priority, affinity,
//! efficiency mode, elevation, launching.

use crate::actions::{MODULE_UNLOAD_SINGLE_RELEASE_MARKER, ModuleUnloadOutcome, ProcessModule};
use tm_core::error::{Result, TmError};
use tm_core::model::PriorityClass;
use tm_core::settings::CoreTypePreference;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE};
use windows::Win32::System::Threading as th;
use windows::Win32::UI::Shell::ShellExecuteExW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use super::win32::api::{self, GetCurrentProcess, WaitForSingleObject};
use super::win32::module::Library;
use super::win32::scm::Manager;
use super::win32::security::{self, Sid};
use super::win32::{OwnedHandle, RawWin32, from_wide, handle, info, wide};

fn open_process(pid: u32, access: th::PROCESS_ACCESS_RIGHTS) -> Result<OwnedHandle> {
    handle::open_process(access, pid).map_err(|e| {
        // windows-rs reports the Win32 error as an HRESULT (0x80070057),
        // never as the bare 87 a raw comparison would expect.
        if e.code() == ERROR_INVALID_PARAMETER.to_hresult() {
            TmError::ProcessNotFound { pid }
        } else {
            TmError::platform("OpenProcess", e.to_string())
        }
    })
}

/// Raw 100 ns creation timestamp of the process object a HANDLE refers to.
fn creation_filetime_from_handle(h: HANDLE) -> Option<u64> {
    let mut create = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    api::GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user).ok()?;
    Some((u64::from(create.dwHighDateTime) << 32) | u64::from(create.dwLowDateTime))
}

/// Creation time in 100-ns Unix ticks for matching sampler identities. It is
/// read through an already-open handle, so PID recycling cannot change it.
pub(crate) fn creation_epoch_from_handle(h: HANDLE) -> Option<i64> {
    filetime_to_epoch(creation_filetime_from_handle(h)?)
}

/// Best-effort creation time in 100-ns Unix ticks for a PID. Used only when
/// populating sampled process metadata outside destructive action paths.
pub(crate) fn creation_epoch_of_pid(pid: u32) -> Option<i64> {
    if pid <= 4 {
        return None;
    }
    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    creation_epoch_from_handle(process.raw())
}

/// Raw FILETIME -> 100-ns ticks since the Unix epoch.
pub(crate) fn filetime_to_epoch(raw: u64) -> Option<i64> {
    raw.checked_sub(116_444_736_000_000_000)
        .and_then(|ticks| i64::try_from(ticks).ok())
}

fn creation_matches(expected: i64, actual: Option<i64>) -> bool {
    match actual {
        // Both sampler (SystemProcessInformation CreateTime) and this
        // handle-bound path (GetProcessTimes) yield exact 100-ns FILETIME
        // ticks since the Unix epoch, eliminating sub-second PID-reuse windows.
        // Low-resolution timestamps still fall back cleanly to second equality.
        Some(actual) => tm_core::model::creation_timestamps_match(expected, actual),
        // Cannot verify the identity of a destructive operation → fail
        // closed. GetProcessTimes only fails on handles that cannot
        // terminate anyway (protected processes).
        None => false,
    }
}

fn refuse_critical_handle(pid: u32, process: HANDLE) -> Result<()> {
    if pid <= 4 {
        return Err(TmError::platform(
            "process safety",
            "system process is protected",
        ));
    }
    let mut critical = windows::core::BOOL::default();
    api::IsProcessCritical(process, &mut critical)
        .map_err(|error| TmError::platform("IsProcessCritical", error.to_string()))?;
    if critical.as_bool() {
        return Err(TmError::platform(
            "process safety",
            "critical Windows process is protected",
        ));
    }
    Ok(())
}

/// Read-only `IsProcessCritical` for the classifier. `None` means the process
/// could not be opened or the query failed; unknown is never critical.
/// Protected processes refuse the open, but those are core OS images whose
/// names already classify them (and their handles could not be acted on).
pub fn is_critical(pid: u32) -> Option<bool> {
    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut critical = windows::core::BOOL::default();
    api::IsProcessCritical(process.raw(), &mut critical).ok()?;
    Some(critical.as_bool())
}

/// Refuse a scheduling or lifetime change aimed at TaskMan's own process.
///
/// Not paternalism about a user shooting their own foot: the blast radius is
/// the whole desktop. While TaskMan is the registered Task Manager
/// replacement it owns a `WH_KEYBOARD_LL` hook, and EVERY keystroke on the
/// machine is routed through the `tm-hotkey-hook` thread before it reaches the
/// application the user is typing into (see [`crate::win::hotkey_hook`]).
/// Suspending that process stops the hook thread outright, so every keystroke
/// stalls until Windows' `LowLevelHooksTimeout` gives up on it — and the UI
/// that would undo it is the one that was just suspended. Idle priority, a
/// single-processor affinity mask and EcoQoS do the same thing more quietly
/// and without ever stopping.
///
/// Enforced here rather than in the UI because this is the one place every
/// entry point passes through: the context menus, the batch paths, and the
/// saved per-image rules replayed at startup.
fn refuse_self(action: &'static str, pid: u32) -> Result<()> {
    if pid != std::process::id() {
        return Ok(());
    }
    Err(TmError::platform(
        action,
        "refusing to change TRusty Task Man's own scheduling: it would delay keyboard \
         input for every application on the desktop",
    ))
}

/// Open and identity-check the exact handle that will perform a destructive
/// action, then establish critical-process state on that same handle.
fn open_destructive_process_verified(
    pid: u32,
    access: th::PROCESS_ACCESS_RIGHTS,
    expected_start_epoch_s: Option<i64>,
) -> Result<OwnedHandle> {
    let _debug_priv = acquire_debug_privilege();
    let process = open_process_verified(
        pid,
        access | th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    )?;
    refuse_critical_handle(pid, process.raw())?;
    Ok(process)
}

/// Open `pid` for an operation and verify its identity first. When
/// `expected_start_epoch_s` is `Some`, the process creation time is read
/// through the freshly opened handle and compared BEFORE returning it; on a
/// mismatch (pid recycled between snapshot and action) the handle is closed
/// and an error is returned instead of acting on an unrelated process.
pub(crate) fn open_process_verified(
    pid: u32,
    access: th::PROCESS_ACCESS_RIGHTS,
    expected_start_epoch_s: Option<i64>,
) -> Result<OwnedHandle> {
    // Query access is needed for the creation-time check; it is grantable
    // wherever the destructive rights below are.
    let h = open_process(pid, access | th::PROCESS_QUERY_LIMITED_INFORMATION)?;
    if let Some(expected) = expected_start_epoch_s {
        let actual = creation_epoch_from_handle(h.raw());
        if !creation_matches(expected, actual) {
            return Err(TmError::ProcessNotFound { pid });
        }
    }
    Ok(h)
}

/// Windows process protection level reported by GetProcessInformation.
/// Kept as a small platform-neutral enum at the public Windows boundary so the
/// GUI does not need its own dependency on Win32 SDK constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProcessProtectionLevel {
    None,
    Authenticode,
    CodeGenLight,
    AntimalwareLight,
    LsaLight,
    WindowsLight,
    Windows,
    WinTcbLight,
    WinTcb,
    PplApp,
    Unknown(u32),
}

/// Effective executable machine for the live process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProcessMachineType {
    X86,
    X64,
    Arm32,
    Arm64,
    Unknown(u16),
}

/// Security-hardening state fetched lazily by Process Properties. None means
/// Windows did not expose that individual policy for this process/OS, never
/// "disabled". Keeping this out of Snapshot avoids dozens of extra syscalls on
/// every sampling tick for data that is only useful while the dialog is open.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessSecurityInfo {
    pub protection: Option<ProcessProtectionLevel>,
    pub machine: Option<ProcessMachineType>,
    pub critical: Option<bool>,
    pub dep: Option<u32>,
    pub dep_permanent: Option<bool>,
    pub aslr: Option<u32>,
    pub dynamic_code: Option<u32>,
    pub strict_handle: Option<u32>,
    pub system_call: Option<u32>,
    pub extension_point: Option<u32>,
    pub control_flow_guard: Option<u32>,
    pub signature: Option<u32>,
    pub font: Option<u32>,
    pub image_load: Option<u32>,
    pub child_process: Option<u32>,
    pub user_shadow_stack: Option<u32>,
    pub sehop: Option<u32>,
    pub side_channel: Option<u32>,
    pub payload_restriction: Option<u32>,
    pub parent: Option<ProcessParentInfo>,
}

/// Parent process metadata resolved by Process Properties (or the elevation service).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessParentInfo {
    pub pid: u32,
    pub name: Option<String>,
    pub display: Option<String>,
    pub path: Option<String>,
    pub alive: bool,
}

fn process_protection_level(process: HANDLE) -> Option<ProcessProtectionLevel> {
    let level = info::process_information(
        process,
        th::ProcessProtectionLevelInfo,
        th::PROCESS_PROTECTION_LEVEL_INFORMATION::default(),
    )
    .ok()?
    .ProtectionLevel;
    Some(if level == th::PROTECTION_LEVEL_NONE {
        ProcessProtectionLevel::None
    } else if level == th::PROTECTION_LEVEL_AUTHENTICODE {
        ProcessProtectionLevel::Authenticode
    } else if level == th::PROTECTION_LEVEL_CODEGEN_LIGHT {
        ProcessProtectionLevel::CodeGenLight
    } else if level == th::PROTECTION_LEVEL_ANTIMALWARE_LIGHT {
        ProcessProtectionLevel::AntimalwareLight
    } else if level == th::PROTECTION_LEVEL_LSA_LIGHT {
        ProcessProtectionLevel::LsaLight
    } else if level == th::PROTECTION_LEVEL_WINDOWS_LIGHT {
        ProcessProtectionLevel::WindowsLight
    } else if level == th::PROTECTION_LEVEL_WINDOWS {
        ProcessProtectionLevel::Windows
    } else if level == th::PROTECTION_LEVEL_WINTCB_LIGHT {
        ProcessProtectionLevel::WinTcbLight
    } else if level == th::PROTECTION_LEVEL_WINTCB {
        ProcessProtectionLevel::WinTcb
    } else if level == th::PROTECTION_LEVEL_PPL_APP {
        ProcessProtectionLevel::PplApp
    } else {
        ProcessProtectionLevel::Unknown(level.0)
    })
}

fn process_machine_type(process: HANDLE) -> Option<ProcessMachineType> {
    process_machine(process).ok().map(|machine| match machine {
        0x014c => ProcessMachineType::X86,
        0x8664 => ProcessMachineType::X64,
        0x01c4 => ProcessMachineType::Arm32,
        0xaa64 => ProcessMachineType::Arm64,
        other => ProcessMachineType::Unknown(other),
    })
}

fn mitigation_flags(process: HANDLE, policy: th::PROCESS_MITIGATION_POLICY) -> Option<u32> {
    info::mitigation_policy(process, policy).ok()
}

pub(crate) fn is_protected_level(level: Option<ProcessProtectionLevel>) -> bool {
    matches!(level, Some(l) if l != ProcessProtectionLevel::None)
}

/// Check whether `pid` (proven by `expected_start_epoch_s`) is a Windows
/// Protected Process / PPL using only `PROCESS_QUERY_LIMITED_INFORMATION` and
/// without enabling `SeDebugPrivilege`.
///
/// Returns `Ok(true)` when the kernel reports a non-`None` protection level,
/// `Ok(false)` when unprotected or when `OpenProcess` itself was denied
/// (caller may still attempt its normal fallback), and `Err(ProcessNotFound)`
/// when the process exited or its creation time mismatched.
pub(crate) fn check_protected_process(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<bool> {
    match open_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    ) {
        Ok(process) => Ok(is_protected_level(process_protection_level(process.raw()))),
        Err(TmError::ProcessNotFound { pid }) => Err(TmError::ProcessNotFound { pid }),
        Err(_) => Ok(false),
    }
}

/// Fail closed before enabling `SeDebugPrivilege` or requesting intrusive
/// process rights (`PROCESS_CREATE_THREAD`, `PROCESS_VM_READ`,
/// `PROCESS_VM_WRITE`, `PROCESS_DUP_HANDLE`) against a Protected Process / PPL.
///
/// The kernel refuses those rights against PPL targets anyway; checking with
/// `PROCESS_QUERY_LIMITED_INFORMATION` first avoids triggering anti-cheat /
/// EDR handle-creation alerts on protected targets.
pub(crate) fn refuse_protected_process_for_invasive_op(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    operation: &'static str,
) -> Result<()> {
    if check_protected_process(pid, expected_start_epoch_s)? {
        return Err(TmError::platform(
            operation,
            "target is a protected process (PPL)",
        ));
    }
    Ok(())
}

/// Read the exact live process's hardening state. The identity check happens
/// on the SAME handle that is queried, so a recycled PID can never hand the
/// dialog security data for another process. SeDebugPrivilege is enabled on a
/// best-effort, scoped basis to make elevated diagnostics as useful as System
/// Informer, but the query remains read-only and honestly leaves inaccessible
/// individual policies as None.
pub fn process_security_info(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<ProcessSecurityInfo> {
    let _debug_priv = acquire_debug_privilege();
    // Full query access unlocks GetProcessMitigationPolicy for normal
    // services when the LocalSystem broker performs the query. Protected
    // targets may grant only LIMITED_INFORMATION, so degrade to that handle
    // and leave unsupported individual fields as None instead of failing the
    // entire dialog.
    let target = open_process_verified(pid, th::PROCESS_QUERY_INFORMATION, expected_start_epoch_s)
        .or_else(|_| {
            open_process_verified(
                pid,
                th::PROCESS_QUERY_LIMITED_INFORMATION,
                expected_start_epoch_s,
            )
        })?;
    let process = target.raw();
    {
        let protection = process_protection_level(process);
        let machine = process_machine_type(process);

        let mut critical = windows::core::BOOL::default();
        let critical = api::IsProcessCritical(process, &mut critical)
            .ok()
            .map(|()| critical.as_bool());

        let mut dep_flags = 0u32;
        let mut dep_permanent = windows::core::BOOL::default();
        let dep_ok = api::GetProcessDEPPolicy(process, &mut dep_flags, &mut dep_permanent).is_ok();

        Ok(ProcessSecurityInfo {
            protection,
            machine,
            critical,
            dep: dep_ok.then_some(dep_flags),
            dep_permanent: dep_ok.then_some(dep_permanent.as_bool()),
            aslr: mitigation_flags(process, th::ProcessASLRPolicy),
            dynamic_code: mitigation_flags(process, th::ProcessDynamicCodePolicy),
            strict_handle: mitigation_flags(process, th::ProcessStrictHandleCheckPolicy),
            system_call: mitigation_flags(process, th::ProcessSystemCallDisablePolicy),
            extension_point: mitigation_flags(process, th::ProcessExtensionPointDisablePolicy),
            control_flow_guard: mitigation_flags(process, th::ProcessControlFlowGuardPolicy),
            signature: mitigation_flags(process, th::ProcessSignaturePolicy),
            font: mitigation_flags(process, th::ProcessFontDisablePolicy),
            image_load: mitigation_flags(process, th::ProcessImageLoadPolicy),
            child_process: mitigation_flags(process, th::ProcessChildProcessPolicy),
            user_shadow_stack: mitigation_flags(process, th::ProcessUserShadowStackPolicy),
            sehop: mitigation_flags(process, th::ProcessSEHOPPolicy),
            side_channel: mitigation_flags(process, th::ProcessSideChannelIsolationPolicy),
            payload_restriction: mitigation_flags(process, th::ProcessPayloadRestrictionPolicy),
            parent: query_process_parent_info(process),
        })
    }
}

/// Resolve parent process metadata (executable name, version description, path,
/// and live status) for `parent_pid`. Works without elevation through NT query fallback,
/// and when called by the LocalSystem broker has full access to query elevated and service processes.
///
/// `child_start` is the child's creation time. The process that holds
/// `parent_pid` now can have received a PID the real parent gave up; it then
/// started after the child, and the parent is reported as gone.
pub fn resolve_parent_process_info(parent_pid: u32, child_start: Option<i64>) -> ProcessParentInfo {
    let gone = || ProcessParentInfo {
        pid: parent_pid,
        name: None,
        display: None,
        path: None,
        alive: false,
    };
    if parent_pid == 0 {
        return gone();
    }

    // Try opening parent process with PROCESS_QUERY_LIMITED_INFORMATION
    let parent_handle = open_process(parent_pid, th::PROCESS_QUERY_LIMITED_INFORMATION);
    if let Ok(parent) = parent_handle {
        let ph = parent.raw();
        if !tm_core::model::parent_start_is_plausible(creation_epoch_from_handle(ph), child_start) {
            return gone();
        }
        const STILL_ACTIVE: u32 = 259;
        let mut exit_code = 0u32;
        let alive =
            api::GetExitCodeProcess(ph, &mut exit_code).is_ok() && exit_code == STILL_ACTIVE;

        // For a terminated process the Win32 form fails with 0x8007001F
        // (device not connected), but the native form still works on the
        // lingering process object.
        let image = |format| {
            handle::process_image_path(ph, format)
                .ok()
                .filter(|path| !path.is_empty())
        };
        let path_str = image(th::PROCESS_NAME_WIN32).or_else(|| {
            image(th::PROCESS_NAME_NATIVE).map(|path| super::image_path::etw_dos_path(&path))
        });
        drop(parent);
        if let Some(path_str) = path_str {
            let p = std::path::Path::new(&path_str);
            let name = p.file_name().map(|f| f.to_string_lossy().into_owned());
            let ver = super::version::query(&path_str);
            let display = if !ver[0].is_empty() {
                Some(ver[0].clone())
            } else {
                None
            };
            return ProcessParentInfo {
                pid: parent_pid,
                name,
                display,
                path: Some(path_str),
                alive,
            };
        }
        return ProcessParentInfo {
            pid: parent_pid,
            name: None,
            display: None,
            path: None,
            alive,
        };
    }

    // Handle could not be opened (e.g. elevated/SYSTEM process when caller is unelevated).
    // NtQuerySystemInformation(SystemProcessIdInformation) queries the image without a handle.
    if let Some(path) = super::image_path::of_pid(parent_pid)
        && tm_core::model::parent_start_is_plausible(
            super::cpu_load::current_creation_epoch(parent_pid),
            child_start,
        )
    {
        let path_str = path.to_string_lossy().into_owned();
        let p = std::path::Path::new(&path_str);
        let name = p.file_name().map(|f| f.to_string_lossy().into_owned());
        let ver = super::version::query(&path_str);
        let display = if !ver[0].is_empty() {
            Some(ver[0].clone())
        } else {
            None
        };
        return ProcessParentInfo {
            pid: parent_pid,
            name,
            display,
            path: Some(path_str),
            alive: true,
        };
    }

    // Process is no longer running (terminated / non-existent)
    gone()
}

/// Query parent PID from an open process handle via `NtQueryInformationProcess(ProcessBasicInformation)`
/// and resolve its parent process metadata.
pub(crate) fn query_process_parent_info(process: HANDLE) -> Option<ProcessParentInfo> {
    let basic: th::PROCESS_BASIC_INFORMATION = info::nt_process(
        process,
        windows::Wdk::System::Threading::ProcessBasicInformation,
    )?;
    let parent_pid = basic.InheritedFromUniqueProcessId as u32;
    if parent_pid == 0 {
        return None;
    }

    Some(resolve_parent_process_info(
        parent_pid,
        creation_epoch_from_handle(process),
    ))
}

/// Refuse operations that can destabilize the entire machine. The service
/// broker calls this for every target, and local elevated actions use the same
/// guard for every destructive process action. Failure to establish critical
/// state is itself a refusal: a LocalSystem caller must never treat missing
/// safety telemetry as permission.
pub(crate) fn refuse_critical_process(pid: u32) -> Result<()> {
    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION)?;
    refuse_critical_handle(pid, process.raw())
}

// ------------------------------------------------------------------ modules

/// Snapshot all executable modules mapped into `pid`. Tool Help can briefly
/// report ERROR_BAD_LENGTH while the loader list changes, so retry that one
/// documented transient error without adding timing sleeps.
fn module_snapshot(pid: u32) -> Result<Vec<ProcessModule>> {
    use windows::Win32::Foundation::ERROR_BAD_LENGTH;

    const OPERATION: &str = "CreateToolhelp32Snapshot(modules)";
    let snapshot = {
        let mut attempt = handle::ModuleSnapshot::of(pid);
        for _ in 1..8 {
            match &attempt {
                Err(error) if error.code() == ERROR_BAD_LENGTH.to_hresult() => {
                    attempt = handle::ModuleSnapshot::of(pid);
                }
                _ => break,
            }
        }
        attempt.map_err(|error| TmError::platform(OPERATION, error.to_string()))?
    };
    let modules = snapshot
        .modules()
        .map_err(|error| TmError::platform("Module32NextW", error.to_string()))?;
    Ok(modules
        .iter()
        .map(|entry| ProcessModule {
            name: from_wide(&entry.szModule),
            path: from_wide(&entry.szExePath),
            base_address: entry.modBaseAddr as usize as u64,
            size_bytes: entry.modBaseSize.into(),
        })
        .collect())
}

pub fn list_process_modules(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<Vec<ProcessModule>> {
    // ToolHelp module snapshots of SYSTEM/service processes may require the
    // caller's SeDebugPrivilege to be enabled even when the token owns it.
    // This is best-effort and scoped to this call so SeDebugPrivilege is never
    // held while idle.
    let _debug_priv = acquire_debug_privilege();
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    )?;
    let opened_creation = creation_filetime_from_handle(process.raw());
    let modules = module_snapshot(pid)?;
    verify_pid_still_refers_to(pid, opened_creation)?;
    Ok(modules)
}

/// Tool Help enumerates by PID rather than by our already-open handle. Check
/// once more after enumeration so a target that exited and had its PID reused
/// cannot make the inspector display an unrelated process's module list.
fn verify_pid_still_refers_to(pid: u32, opened_creation: Option<u64>) -> Result<()> {
    let current = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION)?;
    let current_creation = creation_filetime_from_handle(current.raw());
    let Some(opened_creation) = opened_creation else {
        return Err(TmError::ProcessNotFound { pid });
    };
    if current_creation == Some(opened_creation) {
        Ok(())
    } else {
        Err(TmError::ProcessNotFound { pid })
    }
}

/// Windows module paths are case-insensitive for the normal loader case, but
/// paths can contain non-ASCII user/profile components. `eq_ignore_ascii_case`
/// therefore is not strong enough for action-time identity revalidation.
fn module_path_eq(left: &str, right: &str) -> bool {
    left == right || left.to_lowercase() == right.to_lowercase()
}

type IsWow64Process2Fn =
    unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> windows::core::BOOL;

/// Return the effective PE machine for one live process. `IsWow64Process`
/// only returns a boolean and is ambiguous on ARM64 (for example x86 and x64
/// emulation can both be "WOW64"). Module-unload code injection needs an
/// exact architecture match, so resolve `IsWow64Process2` dynamically and
/// fail closed if Windows cannot establish it.
fn process_machine(process: HANDLE) -> Result<u16> {
    let kernel32 = Library::loaded("kernel32.dll")
        .map_err(|error| TmError::platform("GetModuleHandleW", error.to_string()))?;
    // SAFETY: the type is the documented signature of this export.
    let query = unsafe { kernel32.export::<IsWow64Process2Fn>(c"IsWow64Process2") }.ok_or(
        TmError::Unsupported("module unload requires IsWow64Process2"),
    )?;
    let mut process_machine = 0u16;
    let mut native_machine = 0u16;
    // SAFETY: both outputs are live; the kernel validates the handle.
    let ok = unsafe { query(process, &mut process_machine, &mut native_machine) };
    if !ok.as_bool() {
        return Err(TmError::platform(
            "IsWow64Process2",
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let effective = if process_machine == 0 {
        native_machine
    } else {
        process_machine
    };
    if effective == 0 {
        Err(TmError::platform(
            "IsWow64Process2",
            "Windows returned an unknown process architecture",
        ))
    } else {
        Ok(effective)
    }
}

/// Ask the target to release exactly one loader reference for an exact mapped
/// image. One user confirmation maps to one `FreeLibrary` call: TaskMan did
/// not acquire the target's loader references, so blindly draining an unknown
/// reference count can over-release a live dependency or race a same-path
/// module that is unloaded/reloaded at the same base between iterations.
///
/// The operation fails closed on missing process identity and architecture,
/// revalidates the exact module base/path immediately before the remote call,
/// and re-enumerates afterwards. A successful `FreeLibrary` with an
/// unavailable post-action inventory is reported as an unverified outcome,
/// never fabricated as either success or failure.
pub fn unload_process_module(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    base_address: u64,
    expected_path: &str,
) -> Result<ModuleUnloadOutcome> {
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};

    // New GUIs append a capability marker so an older v2 service cannot
    // accidentally execute its former multi-release implementation. Current
    // code accepts both marked (new GUI) and unmarked (old GUI/local tests)
    // requests, but validates only the real path below.
    let expected_path = expected_path
        .strip_suffix(MODULE_UNLOAD_SINGLE_RELEASE_MARKER)
        .unwrap_or(expected_path);
    let expected_start_epoch_s = expected_start_epoch_s
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            TmError::platform(
                "unload module",
                "a valid sampled process creation time is required",
            )
        })?;
    if base_address == 0 || expected_path.is_empty() {
        return Err(TmError::platform(
            "unload module",
            "invalid module identity",
        ));
    }
    if pid == std::process::id() {
        return Err(TmError::platform(
            "unload module",
            "refusing to unload modules from TRusty Task Man itself",
        ));
    }

    // Check protection level with minimal rights before enabling
    // SeDebugPrivilege or requesting PROCESS_CREATE_THREAD / PROCESS_VM_*.
    refuse_protected_process_for_invasive_op(pid, Some(expected_start_epoch_s), "unload module")?;

    // Best effort only: this cannot grant a token a privilege it does not
    // already hold, and the guard drops it immediately once the handle is
    // opened / used.
    let _debug_priv = acquire_debug_privilege();
    let target = open_destructive_process_verified(
        pid,
        th::PROCESS_CREATE_THREAD
            | th::PROCESS_QUERY_INFORMATION
            | th::PROCESS_VM_OPERATION
            | th::PROCESS_VM_WRITE
            | th::PROCESS_VM_READ,
        Some(expected_start_epoch_s),
    )?;
    let process = target.raw();
    {
        let opened_creation = creation_filetime_from_handle(process);
        let target_machine = process_machine(process)?;
        let own_machine = process_machine(GetCurrentProcess())?;
        if own_machine != target_machine {
            return Err(TmError::Unsupported(
                "cross-architecture module unload is not supported",
            ));
        }

        let modules = module_snapshot(pid)?;
        verify_pid_still_refers_to(pid, opened_creation)?;
        // Which module to unload is the user's call; the technical action-time
        // requirement is only that the exact image selected in the dialog is
        // still mapped at the same base in the same process generation.
        let is_selected = |candidate: &ProcessModule| {
            candidate.base_address == base_address && module_path_eq(&candidate.path, expected_path)
        };
        if !modules.iter().any(is_selected) {
            return Err(TmError::platform(
                "unload module",
                "module is no longer loaded",
            ));
        }

        let local_proc = Library::loaded("kernel32.dll")
            .map_err(|error| TmError::platform("GetModuleHandleW", error.to_string()))?
            .address_of(c"FreeLibrary")
            .ok_or_else(|| TmError::platform("GetProcAddress", "FreeLibrary was not found"))?;

        // Kernel32 exports can be forwarded into KernelBase. Locate the image
        // that ACTUALLY owns the local address, then require the target to
        // carry the same image (name, path and image size) before applying the
        // relative offset. Matching only a basename can point at unrelated
        // code if a target shadows a loader-runtime DLL name.
        let local_modules = module_snapshot(std::process::id())?;
        let local_owner = local_modules
            .iter()
            .find(|module| {
                let start = module.base_address as usize;
                let end = start.saturating_add(module.size_bytes as usize);
                (start..end).contains(&local_proc)
            })
            .ok_or_else(|| TmError::platform("unload module", "FreeLibrary owner was not found"))?;
        let remote_owner = modules
            .iter()
            .find(|module| {
                module.name.eq_ignore_ascii_case(&local_owner.name)
                    && module.size_bytes == local_owner.size_bytes
                    && module_path_eq(&module.path, &local_owner.path)
            })
            .ok_or_else(|| {
                TmError::platform(
                    "unload module",
                    "the target loader runtime does not match the caller",
                )
            })?;
        let local_base = local_owner.base_address as usize;
        let offset = local_proc
            .checked_sub(local_base)
            .ok_or_else(|| TmError::platform("unload module", "invalid FreeLibrary address"))?;
        if offset >= remote_owner.size_bytes as usize {
            return Err(TmError::platform(
                "unload module",
                "the target loader runtime does not match the caller",
            ));
        }
        let remote_proc = usize::try_from(remote_owner.base_address)
            .ok()
            .and_then(|base| base.checked_add(offset))
            .ok_or_else(|| TmError::platform("unload module", "remote address overflow"))?;
        // SAFETY: `remote_proc` is remote_base + (local_FreeLibrary −
        // local_base), where both images were proven to be the SAME
        // loader runtime (name, path AND size) and the offset was bounds-
        // checked against the remote image above — so the address lands on
        // the target's FreeLibrary entry point, which has exactly this
        // system-call signature (`LPTHREAD_START_ROUTINE`). The address is
        // only ever passed to `CreateRemoteThread` as a start routine; it
        // is never called locally.
        let start: th::LPTHREAD_START_ROUTINE = Some(unsafe {
            std::mem::transmute::<usize, unsafe extern "system" fn(*mut core::ffi::c_void) -> u32>(
                remote_proc,
            )
        });
        let remote_module = usize::try_from(base_address)
            .map_err(|_| TmError::platform("unload module", "module address is out of range"))?;

        // SAFETY: `start` is the target's own FreeLibrary (see above) and its
        // argument a module that was just seen mapped there. Nothing in this
        // process is touched, and success returns a new handle.
        let thread = unsafe {
            th::CreateRemoteThread(
                process,
                None,
                0,
                start,
                Some(remote_module as *const core::ffi::c_void),
                0,
                None,
            )
            .map(|thread| handle::own(thread))
        }
        .map_err(|error| TmError::platform("CreateRemoteThread", error.to_string()))?;
        {
            let wait = WaitForSingleObject(thread.raw(), 15_000);
            if wait == WAIT_TIMEOUT {
                return Err(TmError::platform(
                    "unload module",
                    "timed out; the remote FreeLibrary call may still be running, so refresh the module list before retrying",
                ));
            }
            if wait != WAIT_OBJECT_0 {
                return Err(TmError::platform(
                    "WaitForSingleObject(module unload)",
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let mut exit_code = 0u32;
            api::GetExitCodeThread(thread.raw(), &mut exit_code)
                .map_err(|error| TmError::platform("GetExitCodeThread", error.to_string()))?;
            if exit_code == 0 {
                return Err(TmError::platform(
                    "FreeLibrary",
                    "target rejected the unload request",
                ));
            }
        }

        // FreeLibrary returning TRUE means the release request completed; it
        // does NOT mean the image left. Re-enumerate and report only what can
        // actually be observed. If Tool Help is unavailable at this instant,
        // preserve the successful request as an explicitly unknown outcome.
        let still_mapped = match module_snapshot(pid) {
            Ok(modules) => {
                verify_pid_still_refers_to(pid, opened_creation)?;
                Some(modules.iter().any(is_selected))
            }
            Err(error) => {
                tracing::warn!(
                    pid,
                    expected_path,
                    %error,
                    "module unload completed but post-action verification failed"
                );
                None
            }
        };
        Ok(ModuleUnloadOutcome { still_mapped })
    }
}

// ------------------------------------------------------------------ status queries

pub fn session_id_of(pid: u32) -> Option<u32> {
    let mut sid: u32 = 0;
    api::ProcessIdToSessionId(pid, &mut sid).ok()?;
    Some(sid)
}

pub fn handle_count(pid: u32) -> Option<u32> {
    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut count: u32 = 0;
    api::GetProcessHandleCount(process.raw(), &mut count).ok()?;
    Some(count)
}

pub fn is_wow64(pid: u32) -> Option<bool> {
    if pid == 0 || pid == 4 {
        return Some(false);
    }
    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut wow = windows::core::BOOL::default();
    api::IsWow64Process(process.raw(), &mut wow).ok()?;
    Some(wow.as_bool())
}

/// Bounded process-wide cache for [`pe_is_wow64`]. An executable's PE Machine
/// header (`x86` vs `x64`/`ARM64`) does not change while a process runs, so
/// caching by path avoids ~100+ synchronous disk opens per sampler tick for
/// protected/SYSTEM processes whose handle cannot be opened — critical when
/// RAM testers evict the Windows standby file cache.
const PE_WOW64_CACHE_CAP: usize = 2048;

static PE_WOW64_CACHE: std::sync::Mutex<
    Option<std::collections::HashMap<std::path::PathBuf, Option<bool>>>,
> = std::sync::Mutex::new(None);

fn pe_is_wow64_uncached(path: &std::path::Path) -> Option<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos).ok()?;
    if dos[0] != b'M' || dos[1] != b'Z' {
        return None;
    }
    let lfanew = u32::from_le_bytes(dos[0x3C..0x40].try_into().ok()?) as u64;
    file.seek(SeekFrom::Start(lfanew)).ok()?;
    let mut pe = [0u8; 6];
    file.read_exact(&mut pe).ok()?;
    if &pe[0..4] != b"PE\0\0" {
        return None;
    }
    let machine = u16::from_le_bytes(pe[4..6].try_into().ok()?);
    match machine {
        0x014c | 0x01c0 | 0x01c4 => Some(true), // 32-bit (x86, ARM)
        0x8664 | 0xaa64 => Some(false),         // 64-bit (x64, ARM64)
        _ => None,
    }
}

/// Determine whether an executable on disk is a 32-bit (WOW64) binary
/// by inspecting its PE Machine header without launching or attaching to it.
/// Results (including unreadable misses) are cached by path.
pub fn pe_is_wow64(path: &std::path::Path) -> Option<bool> {
    {
        let guard = tm_core::sync::lock(&PE_WOW64_CACHE);
        if let Some(map) = guard.as_ref()
            && let Some(&cached) = map.get(path)
        {
            return cached;
        }
    }
    let answer = pe_is_wow64_uncached(path);
    let mut guard = tm_core::sync::lock(&PE_WOW64_CACHE);
    let map = guard.get_or_insert_with(std::collections::HashMap::new);
    if map.len() >= PE_WOW64_CACHE_CAP {
        map.clear();
    }
    map.insert(path.to_path_buf(), answer);
    answer
}

/// Helper to extract executable path from service binary command line
pub fn extract_executable_path(cmd: &str) -> Option<std::path::PathBuf> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw = if let Some(stripped) = trimmed.strip_prefix('"') {
        stripped.split('"').next().unwrap_or(trimmed)
    } else if let Some(idx) = trimmed.to_ascii_lowercase().find(".exe") {
        &trimmed[..idx + 4]
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    };
    let clean = raw.strip_prefix(r"\??\").unwrap_or(raw);
    let p = std::path::PathBuf::from(clean);
    if p.is_file() { Some(p) } else { None }
}

#[derive(Debug, Clone, Default)]
pub struct ServiceCatalog {
    pub paths_by_pid: std::collections::HashMap<u32, std::path::PathBuf>,
    /// Display name(s) of the service(s) hosted by a PID — Task Manager's
    /// "Service Host: Windows Update". Empty for a process without services.
    pub names_by_pid: std::collections::HashMap<u32, Vec<String>>,
    /// Configured service account per PID. This is the only account source
    /// that works for the session-0 hosts an unelevated session cannot open
    /// a token for, and it is keyed by PID (an image-name lookup would
    /// collapse every `svchost.exe` account into one arbitrary account).
    pub accounts_by_pid: std::collections::HashMap<u32, String>,
    /// Configured service command line per PID. For session-0 service hosts
    /// (e.g. `svchost.exe -k ...`), an unelevated caller cannot open the
    /// process with PROCESS_QUERY_LIMITED_INFORMATION, so NtQueryInformationProcess
    /// fails. SCM records the exact command line arguments used to launch the
    /// host process.
    pub command_lines_by_pid: std::collections::HashMap<u32, String>,
}

pub fn normalize_service_account(raw: &str) -> String {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("LocalSystem") {
        return "SYSTEM".to_string();
    }
    if let Some((dom, user)) = s.split_once('\\')
        && (is_authority_domain(dom) || dom == ".")
    {
        return normalize_service_account(user);
    }
    if s.eq_ignore_ascii_case("SYSTEM") {
        "SYSTEM".to_string()
    } else if s.eq_ignore_ascii_case("LocalService") {
        "LOCAL SERVICE".to_string()
    } else if s.eq_ignore_ascii_case("NetworkService") {
        "NETWORK SERVICE".to_string()
    } else {
        s.to_string()
    }
}

/// A service's configured image and account. Static for the life of the
/// service registration, unlike the PID it runs under.
#[derive(Clone, Default)]
struct ServiceConfig {
    path: Option<std::path::PathBuf>,
    account: Option<String>,
    command_line: Option<String>,
}

/// Normalize a service binary command line string from SCM.
fn normalize_service_command_line(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = trimmed.strip_prefix(r"\??\").unwrap_or(trimmed);
    Some(clean.to_string())
}

/// How long a cached service configuration is trusted. A reconfigured
/// service (new binary path or account) is picked up within this window.
const SERVICE_CONFIG_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Minimum interval between asynchronous SCM service-catalog refreshes for
/// the hot sampling loop.
const SERVICE_CATALOG_REFRESH_TTL: std::time::Duration = std::time::Duration::from_secs(2);
/// One-time bounded wait on the very first catalog read so startup snapshots
/// carry complete service names and `svchost` command lines on a healthy
/// machine (~35 ms) without stalling if `services.exe` is wedged under load.
const SERVICE_CATALOG_INITIAL_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Staggered per-service TTL around [`SERVICE_CONFIG_TTL`] so ~100 service
/// configs never expire on the exact same refresh and trigger a synchronized
/// RPC storm against `services.exe`.
fn staggered_service_config_ttl(name: &str) -> std::time::Duration {
    let hash = name.bytes().fold(0u64, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(u64::from(b))
    });
    SERVICE_CONFIG_TTL + std::time::Duration::from_secs(hash % 30)
}

#[derive(Clone)]
struct CachedServiceConfig {
    config: ServiceConfig,
    fetched_at: std::time::Instant,
}

static SERVICE_CONFIGS: std::sync::Mutex<
    Option<std::collections::HashMap<String, CachedServiceConfig>>,
> = std::sync::Mutex::new(None);

struct AsyncServiceCatalogState {
    latest: std::sync::Arc<ServiceCatalog>,
    refreshed_at: Option<std::time::Instant>,
    initial_deadline: Option<std::time::Instant>,
    refresh_requested: bool,
    refresh_in_flight: bool,
}

struct AsyncServiceCatalog {
    state: std::sync::Arc<(
        std::sync::Mutex<AsyncServiceCatalogState>,
        std::sync::Condvar,
    )>,
}

impl AsyncServiceCatalog {
    fn start() -> Self {
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(AsyncServiceCatalogState {
                latest: std::sync::Arc::new(ServiceCatalog::default()),
                refreshed_at: None,
                initial_deadline: None,
                refresh_requested: false,
                refresh_in_flight: false,
            }),
            std::sync::Condvar::new(),
        ));
        let worker_state = std::sync::Arc::clone(&state);
        if let Err(error) = std::thread::Builder::new()
            .name("tm-scm".into())
            .spawn(move || {
                let (lock, condvar) = &*worker_state;
                loop {
                    {
                        let mut guard = tm_core::sync::lock(lock);
                        while !guard.refresh_requested {
                            guard = condvar
                                .wait(guard)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                        guard.refresh_requested = false;
                        guard.refresh_in_flight = true;
                    }
                    let fresh = std::sync::Arc::new(service_catalog());
                    let mut guard = tm_core::sync::lock(lock);
                    guard.latest = fresh;
                    guard.refreshed_at = Some(std::time::Instant::now());
                    guard.refresh_in_flight = false;
                    drop(guard);
                    condvar.notify_all();
                }
            })
        {
            tracing::warn!(%error, "could not start async SCM service-catalog thread");
        }
        Self { state }
    }

    /// Ask the worker for a new catalog if the last one is due. Never waits.
    fn trigger_refresh(&self) {
        let (lock, condvar) = &*self.state;
        let mut guard = tm_core::sync::lock(lock);
        let due = guard
            .refreshed_at
            .is_none_or(|at| at.elapsed() >= SERVICE_CATALOG_REFRESH_TTL);
        if due && !guard.refresh_in_flight && !guard.refresh_requested {
            guard.refresh_requested = true;
            drop(guard);
            condvar.notify_all();
        }
    }

    fn get_or_trigger_refresh(&self) -> std::sync::Arc<ServiceCatalog> {
        self.trigger_refresh();
        let (lock, condvar) = &*self.state;
        let mut guard = tm_core::sync::lock(lock);
        let initial_deadline =
            if guard.refreshed_at.is_none() {
                Some(*guard.initial_deadline.get_or_insert_with(|| {
                    std::time::Instant::now() + SERVICE_CATALOG_INITIAL_WAIT
                }))
            } else {
                None
            };
        if let Some(deadline) = initial_deadline {
            while guard.refreshed_at.is_none() {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (next, _) = condvar
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next;
            }
        }
        std::sync::Arc::clone(&guard.latest)
    }
}

/// Non-blocking cached service catalog for the sampling engine.
///
/// Triggers an asynchronous refresh on a dedicated worker thread whenever the
/// snapshot is older than [`SERVICE_CATALOG_REFRESH_TTL`], so a stalled
/// `services.exe` RPC under heavy RAM pressure can never block `tm-engine`.
pub fn service_catalog_cached() -> std::sync::Arc<ServiceCatalog> {
    async_service_catalog().get_or_trigger_refresh()
}

/// Start reading the catalog, so that the first [`service_catalog_cached`] finds it
/// ready or waits less for it.
pub fn warm_service_catalog() {
    async_service_catalog().trigger_refresh();
}

fn async_service_catalog() -> &'static AsyncServiceCatalog {
    static ASYNC_CATALOG: std::sync::OnceLock<AsyncServiceCatalog> = std::sync::OnceLock::new();
    ASYNC_CATALOG.get_or_init(AsyncServiceCatalog::start)
}

/// Read one service's configuration through an open SCM handle. Failures
/// leave the fields `None` (and are cached as such until the TTL expires).
fn query_service_config(manager: &Manager, name: &str) -> ServiceConfig {
    let mut config = ServiceConfig::default();
    let Some(found) = manager
        .open(name, windows::Win32::System::Services::SERVICE_QUERY_CONFIG)
        .ok()
        .and_then(|service| service.config())
    else {
        return config;
    };
    let raw = found.text(found.get().lpBinaryPathName);
    config.command_line = normalize_service_command_line(&raw);
    config.path = extract_executable_path(&raw);
    let account = found.text(found.get().lpServiceStartName);
    if !account.is_empty() {
        config.account = Some(normalize_service_account(&account));
    }
    config
}

/// Catalog running Windows services: their executable paths and service accounts.
pub fn service_catalog() -> ServiceCatalog {
    use windows::Win32::System::Services as scm;
    let mut catalog = ServiceCatalog::default();
    let now = std::time::Instant::now();
    let mut cache = tm_core::sync::lock(&SERVICE_CONFIGS);
    let configs = cache.get_or_insert_with(std::collections::HashMap::new);
    let Ok(manager) = Manager::connect(scm::SC_MANAGER_ENUMERATE_SERVICE | scm::SC_MANAGER_CONNECT)
    else {
        return catalog;
    };
    {
        // A failed enumeration leaves the catalog empty for this tick (rows
        // fall back to their own evidence); it is no longer a silent result
        // of a service registered mid-call (see `Manager::services`).
        if let Ok(listed) = manager.services(scm::SERVICE_WIN32, scm::SERVICE_ACTIVE) {
            for entry in listed.iter() {
                let pid = entry.status.dwProcessId;
                // Record the service identity even when the config query
                // below fails: the name is what lets a user tell two
                // service hosts apart in the Processes list.
                let short = entry.name;
                let label = if entry.display_name.is_empty() {
                    short.clone()
                } else {
                    entry.display_name
                };
                if pid != 0 && !label.is_empty() {
                    let names = catalog.names_by_pid.entry(pid).or_default();
                    if !names.iter().any(|name| name.eq_ignore_ascii_case(&label)) {
                        names.push(label);
                    }
                }
                if pid == 0 {
                    continue;
                }
                let ttl = staggered_service_config_ttl(&short);
                let needs_query = configs
                    .get(&short)
                    .is_none_or(|entry| now.saturating_duration_since(entry.fetched_at) >= ttl);
                if needs_query {
                    let config = query_service_config(&manager, &short);
                    configs.insert(
                        short.clone(),
                        CachedServiceConfig {
                            config,
                            fetched_at: now,
                        },
                    );
                }
                let Some(config) = configs.get(&short).map(|entry| &entry.config) else {
                    continue;
                };
                if let Some(account) = &config.account {
                    catalog
                        .accounts_by_pid
                        .entry(pid)
                        .or_insert_with(|| account.clone());
                }
                if let Some(path) = &config.path {
                    catalog
                        .paths_by_pid
                        .entry(pid)
                        .or_insert_with(|| path.clone());
                }
                if let Some(cmd) = &config.command_line {
                    catalog
                        .command_lines_by_pid
                        .entry(pid)
                        .and_modify(|existing| {
                            if !existing.contains(' ') && cmd.contains(' ') {
                                *existing = cmd.clone();
                            }
                        })
                        .or_insert_with(|| cmd.clone());
                }
            }
        }
    }
    catalog
}

/// Map running Windows service PIDs to their executable paths.
#[allow(dead_code)]
pub fn service_exe_paths() -> std::collections::HashMap<u32, std::path::PathBuf> {
    service_catalog().paths_by_pid
}

pub fn priority_class_of(pid: u32) -> PriorityClass {
    match open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION) {
        Ok(process) => map_priority(api::GetPriorityClass(process.raw())),
        Err(_) => PriorityClass::Unknown,
    }
}

/// Derive the priority class from the process BASE PRIORITY the kernel
/// reports in `SystemProcessInformation`.
///
/// This is the fallback for every process that refuses `OpenProcess` —
/// System, Registry, Secure System, csrss, smss and every protected
/// (PPL/anti-malware) service. `GetPriorityClass` cannot see those at all, so
/// without this their priority stayed permanently "Unknown": the Details
/// column showed "—" and the context menu ticked nothing. System Informer
/// resolves them exactly this way.
///
/// The comparisons are RANGES, not equalities: the class base priorities are
/// 4/6/8/10/13/24, but a process whose threads were individually adjusted can
/// report an intermediate value (a foreground normal process commonly reads
/// 9), and that must still resolve to the enclosing class.
pub fn priority_class_from_base(base_priority: i32) -> PriorityClass {
    match base_priority {
        b if b <= 0 => PriorityClass::Unknown,
        b if b >= 24 => PriorityClass::Realtime,
        b if b >= 13 => PriorityClass::High,
        b if b >= 10 => PriorityClass::AboveNormal,
        b if b >= 8 => PriorityClass::Normal,
        b if b >= 6 => PriorityClass::BelowNormal,
        _ => PriorityClass::Low,
    }
}

/// Query the command line from an open process handle via ntdll!NtQueryInformationProcess
/// with ProcessCommandLineInformation (windows-rs PROCESSINFOCLASS = 60, verified
/// against this machine's ntdll — older references claiming class 92 do not
/// match current Windows builds). Works with only
/// PROCESS_QUERY_LIMITED_INFORMATION because the kernel serves the string
/// from its cached process parameters; elevated/protected processes fail to open
/// without SeDebugPrivilege and yield None.
pub fn command_line_from_handle(pid: u32) -> Option<String> {
    use super::win32::AlignedBuf;
    use windows::Wdk::System::Threading::ProcessCommandLineInformation;
    use windows::Win32::Foundation::{STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING};

    /// Command lines are bounded by the NT RTL (UNICODE_STRING max is 64 KiB);
    /// anything claiming more is a bogus ReturnLength.
    const MAX_QUERY_BYTES: usize = 64 * 1024;

    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let query =
        |buf: &mut _| info::nt_process_bytes(process.raw(), ProcessCommandLineInformation, buf);
    // Size probe, then an exact-sized buffer (standard NT pattern).
    let (status, needed) = query(&mut AlignedBuf::zeroed(0));
    if status != STATUS_INFO_LENGTH_MISMATCH || needed == 0 {
        return None;
    }
    let mut buf = AlignedBuf::zeroed(needed.min(MAX_QUERY_BYTES));
    let (status, _) = query(&mut buf);
    if status.0 != 0 {
        return None;
    }
    // The kernel writes a UNICODE_STRING whose Buffer points into our buffer.
    let text: &UNICODE_STRING = buf.record(0)?;
    let text = buf.text_of(text.Buffer, usize::from(text.Length))?;
    let text = text.trim_end_matches('\0');
    (!text.is_empty()).then(|| text.to_string())
}

/// Full command line for a process. Tries NtQueryInformationProcess with
/// ProcessCommandLineInformation first (works for processes in the same session,
/// or all processes when elevated with SeDebugPrivilege). If that fails (e.g. for
/// session-0 Windows services like svchost.exe when running unelevated), falls
/// back to the Service Control Manager catalog which records the exact command line
/// arguments configured for the service host.
pub fn command_line_of(pid: u32) -> Option<String> {
    command_line_from_handle(pid)
        .or_else(|| {
            let _debug_priv = acquire_debug_privilege();
            command_line_from_handle(pid)
        })
        .or_else(|| service_command_line_of(pid))
}

/// Command line of a running Windows service from the SCM catalog.
#[allow(dead_code)]
pub fn service_command_line_of(pid: u32) -> Option<String> {
    service_catalog().command_lines_by_pid.get(&pid).cloned()
}

fn map_priority(class: u32) -> PriorityClass {
    if class == th::REALTIME_PRIORITY_CLASS.0 {
        PriorityClass::Realtime
    } else if class == th::HIGH_PRIORITY_CLASS.0 {
        PriorityClass::High
    } else if class == th::ABOVE_NORMAL_PRIORITY_CLASS.0 {
        PriorityClass::AboveNormal
    } else if class == th::BELOW_NORMAL_PRIORITY_CLASS.0 {
        PriorityClass::BelowNormal
    } else if class == th::IDLE_PRIORITY_CLASS.0 {
        PriorityClass::Low
    } else if class == th::NORMAL_PRIORITY_CLASS.0 {
        PriorityClass::Normal
    } else {
        PriorityClass::Unknown
    }
}

pub fn unmap_priority(p: PriorityClass) -> th::PROCESS_CREATION_FLAGS {
    match p {
        PriorityClass::Realtime => th::REALTIME_PRIORITY_CLASS,
        PriorityClass::High => th::HIGH_PRIORITY_CLASS,
        PriorityClass::AboveNormal => th::ABOVE_NORMAL_PRIORITY_CLASS,
        PriorityClass::BelowNormal => th::BELOW_NORMAL_PRIORITY_CLASS,
        PriorityClass::Low | PriorityClass::Unknown => th::IDLE_PRIORITY_CLASS,
        PriorityClass::Normal => th::NORMAL_PRIORITY_CLASS,
    }
}

// ------------------------------------------------------------------ termination

/// Terminate without an identity check (`expected_start_epoch_s = None`).
/// Kept for callers that hold no snapshot identity (tests, trait default).
pub fn kill_single(pid: u32) -> Result<()> {
    terminate_verified(pid, None)
}

/// Terminate `pid` after verifying, THROUGH the terminate handle, that its
/// creation time still matches `expected_start_epoch_s` (see
/// [`open_process_verified`]). A recycled pid is refused instead of killing
/// an unrelated process.
pub fn terminate_verified(pid: u32, expected_start_epoch_s: Option<i64>) -> Result<()> {
    let process =
        open_destructive_process_verified(pid, th::PROCESS_TERMINATE, expected_start_epoch_s)?;
    terminate_handle(process.raw())
}

fn terminate_handle(process: HANDLE) -> Result<()> {
    // Exit code 1 mirrors Task Manager behavior.
    if let Err(error) = api::TerminateProcess(process, 1) {
        // If the process has already exited or is in the final stages of exiting,
        // TerminateProcess can fail with ERROR_ACCESS_DENIED (0x80070005) because
        // the kernel returns STATUS_PROCESS_IS_TERMINATING (0xC000010A), which maps
        // to Win32 error 5. If GetExitCodeProcess indicates the process is no longer
        // active, the termination goal is already fulfilled.
        let mut exit_code = 0u32;
        const STILL_ACTIVE: u32 = 259;
        if api::GetExitCodeProcess(process, &mut exit_code).is_ok() && exit_code != STILL_ACTIVE {
            return Ok(());
        }

        let raw_error = error.to_string();
        let message = if error.code() == ERROR_ACCESS_DENIED.to_hresult() {
            format!(
                "{raw_error} (process may be a zombie stuck in kernel/driver teardown, \
                 contains protected driver threads, or is blocked by security software; \
                 unkillable from user mode even as SYSTEM)"
            )
        } else {
            raw_error
        };
        return Err(TmError::platform("TerminateProcess", message));
    }
    Ok(())
}

/// Terminate `pid` (and, with `tree`, all descendants). When
/// `expected_start_epoch_s` is `Some`, every targeted process must still
/// have the expected creation time at the moment its terminate handle is
/// opened — the same identity discipline the UI applies, moved down to the
/// one place where it can be enforced race-free.
pub fn kill_process(pid: u32, expected_start_epoch_s: Option<i64>, tree: bool) -> Result<()> {
    kill_process_excluding(pid, expected_start_epoch_s, tree, None)
}

pub(crate) fn kill_process_excluding(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    tree: bool,
    protected_pid: Option<u32>,
) -> Result<()> {
    if !tree {
        return terminate_verified(pid, expected_start_epoch_s);
    }
    // Validate and pin the root before enumerating descendants. The previous
    // order could terminate descendants first and discover only afterwards
    // that the selected root PID had been recycled.
    let root =
        open_destructive_process_verified(pid, th::PROCESS_TERMINATE, expected_start_epoch_s)?;
    let root_creation = creation_filetime_from_handle(root.raw());
    // Descendants, with creation times from the same kernel snapshot as their
    // parent links; terminate_verified re-checks each through its handle.
    let children = root_creation.and_then(|birth| collect_children_with_births(pid, birth));
    verify_pid_still_refers_to(pid, root_creation)?;
    let Some(children) = children else {
        return Err(TmError::platform(
            "terminate process tree",
            "could not enumerate the process tree",
        ));
    };
    // Kill descendants depth-first (deepest last in BFS order → reverse).
    let mut err: Option<TmError> = None;
    for (c, birth) in children.iter().rev() {
        if *c == std::process::id() || protected_pid == Some(*c) {
            continue;
        }
        let result = match birth {
            Some(birth) => terminate_verified(*c, Some(*birth)),
            None => Err(TmError::platform(
                "terminate process tree",
                format!("could not establish the creation time of child process {c}"),
            )),
        };
        match result {
            // A child that exited on its own since the snapshot (or whose PID
            // already belongs to someone else) is gone — the goal of the
            // action, not a failure of it.
            Ok(()) | Err(TmError::ProcessNotFound { .. }) => {}
            Err(e) => {
                tracing::debug!(child = c, error = %e, "tree-kill child failed");
                err.get_or_insert(e);
            }
        }
    }
    let root_result = terminate_handle(root.raw());
    // The root is what the user selected: its own failure is the headline.
    root_result.and(err.map_or(Ok(()), Err))
}

/// Whether a process, and everything below it if `tree` is set, belongs to
/// `sid` and has no higher integrity level than `integrity`.
pub(crate) fn runs_as(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    tree: bool,
    sid: &super::win32::security::Sid,
    integrity: u32,
) -> Result<bool> {
    use super::win32::security;
    let owned = |pid: u32, created: Option<i64>| -> Result<bool> {
        let created = created.ok_or(TmError::ProcessNotFound { pid })?;
        let process =
            open_process_verified(pid, th::PROCESS_QUERY_LIMITED_INFORMATION, Some(created))?;
        let read = |error: windows::core::Error| {
            TmError::platform("read process owner", error.to_string())
        };
        let token =
            handle::open_process_token(process.raw(), windows::Win32::Security::TOKEN_QUERY)
                .map_err(read)?;
        Ok(security::token_user(token.raw()).map_err(read)? == *sid
            && security::token_integrity(token.raw()).map_err(read)? <= integrity)
    };
    if !owned(pid, expected_start_epoch_s)? {
        return Ok(false);
    }
    if !tree {
        return Ok(true);
    }
    let root = open_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    )?;
    let children = creation_filetime_from_handle(root.raw())
        .and_then(|birth| collect_children_with_births(pid, birth))
        .ok_or_else(|| {
            TmError::platform("read process owner", "could not enumerate the process tree")
        })?;
    for (child, created) in children {
        match owned(child, created) {
            Ok(true) => {}
            // Gone, so the action will not reach it either.
            Err(TmError::ProcessNotFound { .. }) if created.is_some() => {}
            Ok(false) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Every descendant of `root` (created at FILETIME `root_birth`) with its
/// creation time in Unix seconds, in BFS order. `None` when the kernel
/// process table could not be read — the caller must not guess a tree.
///
/// PIDs, parent links and creation times all come from ONE kernel snapshot.
/// The previous Toolhelp walk matched on recorded parent PID alone and read
/// each creation time afterwards through a fresh handle, so it took two
/// kinds of strangers for children: a process whose long-dead parent's PID
/// the root had since inherited (explorer.exe's recorded parent is userinit,
/// which exits at logon), and a process that recycled a child's PID between
/// the walk and the handle open.
fn collect_children_with_births(root: u32, root_birth: u64) -> Option<Vec<(u32, Option<i64>)>> {
    let table = super::cpu_load::process_tree_snapshot()?;
    Some(
        descendants(root, root_birth, &table)
            .into_iter()
            .map(|link| (link.pid, filetime_to_epoch(link.create_time)))
            .collect(),
    )
}

/// BFS over `table` from `root`. A process is only a child of its recorded
/// parent when it was created no earlier than that parent: an older "child"
/// names a parent PID that has since been recycled.
fn descendants(
    root: u32,
    root_birth: u64,
    table: &[super::cpu_load::TreeLink],
) -> Vec<super::cpu_load::TreeLink> {
    let mut children_of: std::collections::HashMap<u32, Vec<&super::cpu_load::TreeLink>> =
        Default::default();
    for link in table {
        // Idle (PID 0) names itself as its parent.
        if link.pid != link.parent_pid {
            children_of.entry(link.parent_pid).or_default().push(link);
        }
    }
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([(root, root_birth)]);
    let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::from([root]);
    while let Some((parent, parent_birth)) = queue.pop_front() {
        for link in children_of.get(&parent).into_iter().flatten() {
            if link.create_time < parent_birth || !seen.insert(link.pid) {
                continue;
            }
            out.push(**link);
            queue.push_back((link.pid, link.create_time));
        }
    }
    out
}

// ------------------------------------------------------------------ suspend / resume

type NtSuspendFn = unsafe extern "system" fn(HANDLE) -> i32;

fn ntdll_fn(name: &std::ffi::CStr) -> Option<NtSuspendFn> {
    // SAFETY: both functions this is called for take one process handle and
    // return an NTSTATUS.
    unsafe { Library::loaded("ntdll.dll").ok()?.export(name) }
}

pub fn suspend_process(pid: u32, suspend: bool) -> Result<()> {
    suspend_process_checked(pid, None, suspend)
}

pub fn suspend_process_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    suspend: bool,
) -> Result<()> {
    if suspend {
        // Only the suspend direction: resuming is the repair, and refusing it
        // would be refusing to undo somebody else's mistake.
        refuse_self("suspend", pid)?;
    }
    let f = ntdll_fn(if suspend {
        c"NtSuspendProcess"
    } else {
        c"NtResumeProcess"
    })
    .ok_or(TmError::Unsupported("ntdll suspend/resume"))?;
    let process =
        open_destructive_process_verified(pid, th::PROCESS_SUSPEND_RESUME, expected_start_epoch_s)?;
    // SAFETY: `f` takes a process handle, which is open.
    let rc = unsafe { f(process.raw()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(TmError::platform(
            "suspend/resume",
            format!("NTSTATUS {rc:#x}"),
        ))
    }
}

// -------------------------------------------------- attribute-cache invalidation

/// PIDs whose slow-changing attributes we have just changed ourselves.
///
/// [`crate::win::sampler`] caches priority, EcoQoS and UAC virtualization per
/// PID behind a multi-second TTL, so without this a control action stayed
/// invisible for the rest of that TTL: the context menu the user had just
/// used kept ticking the OLD priority, and an out-of-band refresh re-read the
/// cache instead of the process. Recording the PID here makes the very next
/// sample query it natively again.
static CHANGED_ATTRS: ChangedAttrs = ChangedAttrs::new();

struct ChangedAttrs {
    pids: std::sync::Mutex<Vec<u32>>,
    /// Lock-free fast path: the sampler asks once per tick and almost always
    /// finds nothing.
    any: std::sync::atomic::AtomicBool,
}

impl ChangedAttrs {
    const fn new() -> Self {
        Self {
            pids: std::sync::Mutex::new(Vec::new()),
            any: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn note(&self, pid: u32) {
        if let Ok(mut pending) = self.pids.lock() {
            if !pending.contains(&pid) {
                pending.push(pid);
            }
            self.any.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    fn take(&self) -> Vec<u32> {
        if !self.any.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return Vec::new();
        }
        match self.pids.lock() {
            Ok(mut pending) => std::mem::take(&mut *pending),
            Err(_) => Vec::new(),
        }
    }
}

/// Record that `pid`'s cached attributes are stale. Cheap and infallible;
/// a poisoned lock only means one refresh is skipped, never a failed action.
pub fn note_attrs_changed(pid: u32) {
    CHANGED_ATTRS.note(pid);
}

/// Take every PID recorded since the last call.
pub fn take_changed_attrs() -> Vec<u32> {
    CHANGED_ATTRS.take()
}

// ------------------------------------------------------------------ priority / affinity

pub fn set_priority(pid: u32, priority: PriorityClass) -> Result<()> {
    set_priority_checked(pid, None, priority)
}

pub fn set_priority_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    priority: PriorityClass,
) -> Result<()> {
    refuse_self("SetPriorityClass", pid)?;
    if priority == PriorityClass::Unknown {
        return Err(TmError::platform(
            "SetPriorityClass",
            "an explicit priority class is required",
        ));
    }
    let process = open_destructive_process_verified(
        pid,
        th::PROCESS_SET_INFORMATION,
        expected_start_epoch_s,
    )?;
    // Realtime needs a privilege of its own. Without it Windows sets High
    // and still reports success, so the result is read back.
    {
        let _realtime = (priority == PriorityClass::Realtime).then(acquire_base_priority_privilege);
        api::SetPriorityClass(process.raw(), unmap_priority(priority))
    }
    .map_err(|e| TmError::platform("SetPriorityClass", e.to_string()))?;
    let actual = map_priority(api::GetPriorityClass(process.raw()));
    note_attrs_changed(pid);
    confirm_priority(priority, actual)
}

/// Fail when Windows granted a lower priority class than was asked for. An
/// `Unknown` class is one that could not be read, not a difference.
fn confirm_priority(requested: PriorityClass, actual: PriorityClass) -> Result<()> {
    if requested == PriorityClass::Realtime
        && !matches!(actual, PriorityClass::Realtime | PriorityClass::Unknown)
    {
        return Err(TmError::platform(
            "SetPriorityClass",
            format!("Windows set {actual:?} instead of Realtime, which needs administrator rights"),
        ));
    }
    Ok(())
}

pub fn get_affinity(pid: u32) -> Result<u64> {
    get_affinity_checked(pid, None)
}

pub fn get_affinity_checked(pid: u32, expected_start_epoch_s: Option<i64>) -> Result<u64> {
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    )?;
    let mut process_mask: usize = 0;
    let mut system_mask: usize = 0;
    api::GetProcessAffinityMask(process.raw(), &mut process_mask, &mut system_mask)
        .map_err(|e| TmError::platform("GetProcessAffinityMask", e.to_string()))?;
    Ok(process_mask as u64)
}

pub fn system_affinity() -> Result<u64> {
    let mut process_mask: usize = 0;
    let mut system_mask: usize = 0;
    api::GetProcessAffinityMask(GetCurrentProcess(), &mut process_mask, &mut system_mask)
        .map_err(|error| TmError::platform("GetProcessAffinityMask(system)", error.to_string()))?;
    Ok(system_mask as u64)
}

pub fn set_affinity(pid: u32, mask: u64) -> Result<()> {
    set_affinity_checked(pid, None, mask)
}

pub fn set_affinity_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    mask: u64,
) -> Result<()> {
    refuse_self("SetProcessAffinityMask", pid)?;
    let native_mask = usize::try_from(mask)
        .map_err(|_| TmError::platform("SetProcessAffinityMask", "mask is out of range"))?;
    if native_mask == 0 {
        return Err(TmError::platform(
            "SetProcessAffinityMask",
            "mask cannot be zero",
        ));
    }
    let process = open_destructive_process_verified(
        pid,
        th::PROCESS_SET_INFORMATION,
        expected_start_epoch_s,
    )?;
    api::SetProcessAffinityMask(process.raw(), native_mask)
        .map_err(|e| TmError::platform("SetProcessAffinityMask", e.to_string()))
}

// ------------------------------------------------------------------ efficiency mode (EcoQoS)

pub fn set_efficiency_mode(pid: u32, on: bool) -> Result<()> {
    set_efficiency_mode_checked(pid, None, on)
}

pub fn set_efficiency_mode_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    on: bool,
) -> Result<()> {
    if on {
        // Only the enabling direction, for the same reason as suspend: turning
        // it back off is the repair.
        refuse_self("SetProcessInformation(EcoQoS)", pid)?;
    }
    use windows::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
    };
    {
        let process = open_destructive_process_verified(
            pid,
            th::PROCESS_SET_INFORMATION,
            expected_start_epoch_s,
        )?;
        // Enabling opts into EcoQoS. Disabling releases explicit control and
        // restores Windows' system-managed QoS behavior.
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: if on {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
            StateMask: if on {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
        };
        info::set_process_information(process.raw(), ProcessPowerThrottling, &state)
            .map_err(|e| TmError::platform("SetProcessInformation(EcoQoS)", e.to_string()))?;
        note_attrs_changed(pid);
        Ok(())
    }
}

/// Query the current EcoQoS / power-throttling state of `pid` so externally
/// applied efficiency states are reflected correctly (implement.md §11.6).
///
/// `Version` is an INPUT field for the query too: `GetProcessInformation`
/// rejects a zeroed struct with `ERROR_INVALID_PARAMETER` (87), which made
/// every process report "unknown" and hid the efficiency-mode leaf for the
/// browsers that actually use EcoQoS.
pub fn efficiency_mode_state(pid: u32) -> Option<bool> {
    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let state = info::process_information(
        process.raw(),
        th::ProcessPowerThrottling,
        th::PROCESS_POWER_THROTTLING_STATE {
            Version: th::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ..Default::default()
        },
    )
    .ok()?;
    Some(power_throttling_enabled(
        state.ControlMask,
        state.StateMask,
        th::PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    ))
}

fn power_throttling_enabled(control_mask: u32, state_mask: u32, flag: u32) -> bool {
    control_mask & flag != 0 && state_mask & flag != 0
}

// ------------------------------------------------------------------ core type (hybrid P/E cores)

/// Apply a core-type preference to `pid`: run its threads on the Performance
/// cores, the Efficiency cores, or anywhere (the default).
///
/// Preferred mechanism: `SetProcessDefaultCpuSets` with the CPU Set IDs
/// enumerated from the machine's EfficiencyClass topology — soft scheduler
/// hints that cooperate with Windows 11 Thread Director and keep working past
/// 64 logical processors. Fallback: a hard `SetProcessAffinityMask`, only
/// when the tier's mask covers every one of its logical processors (group 0,
/// at most 64). The mechanism is a per-machine constant (which enumeration
/// succeeded), so one process never mixes the two.
pub fn set_core_type_preference(pid: u32, preference: CoreTypePreference) -> Result<()> {
    set_core_type_preference_checked(pid, None, preference)
}

pub fn set_core_type_preference_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    preference: CoreTypePreference,
) -> Result<()> {
    // E-cores-only would throttle the keyboard hook thread exactly like Idle
    // priority or a single-processor affinity mask does.
    refuse_self("SetProcessDefaultCpuSets", pid)?;
    // SetProcessDefaultCpuSets needs PROCESS_SET_LIMITED_INFORMATION;
    // the SetProcessAffinityMask fallback needs PROCESS_SET_INFORMATION.
    // Which path runs depends on the machine's topology, known only at
    // runtime, so request both.
    let process = open_destructive_process_verified(
        pid,
        th::PROCESS_SET_LIMITED_INFORMATION | th::PROCESS_SET_INFORMATION,
        expected_start_epoch_s,
    )?;
    match preference {
        CoreTypePreference::Both => {
            // An empty list clears the defaults: the scheduler chooses freely.
            info::set_process_default_cpu_sets(process.raw(), &[])
                .map_err(|e| TmError::platform("SetProcessDefaultCpuSets", e.to_string()))?;
            // If a previous application used the affinity-mask fallback,
            // clearing the CPU sets does not undo it. Restore the full
            // system mask as well so Both truly means "anywhere".
            let system_mask = system_affinity()?;
            let native = usize::try_from(system_mask).map_err(|_| {
                TmError::platform("SetProcessAffinityMask", "system mask is out of range")
            })?;
            api::SetProcessAffinityMask(process.raw(), native)
                .map_err(|e| TmError::platform("SetProcessAffinityMask", e.to_string()))?;
            // Release a previous ForceAll EcoQoS opt-out so the OS manages
            // execution-speed throttling again. Query first and only reset
            // when the control is explicitly claimed and cleared (opted
            // out); an active Efficiency Mode (StateMask bit set) is left
            // untouched, as is a process that never touched EcoQoS.
            let flag = th::PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
            if let Ok(current) = info::process_information(
                process.raw(),
                th::ProcessPowerThrottling,
                th::PROCESS_POWER_THROTTLING_STATE {
                    Version: th::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                    ..Default::default()
                },
            ) && current.ControlMask & flag != 0
                && current.StateMask & flag == 0
            {
                let reset = th::PROCESS_POWER_THROTTLING_STATE {
                    Version: th::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: 0,
                    StateMask: 0,
                };
                info::set_process_information(process.raw(), th::ProcessPowerThrottling, &reset)
                    .map_err(|e| {
                        TmError::platform("SetProcessInformation(EcoQoS)", e.to_string())
                    })?;
            }
        }
        CoreTypePreference::Performance | CoreTypePreference::Efficiency => {
            let performance = preference == CoreTypePreference::Performance;
            let Some(groups) = super::cpu_info::hybrid_core_groups() else {
                return Err(TmError::platform(
                    "SetProcessDefaultCpuSets",
                    "this CPU is not hybrid; it has no separate core types",
                ));
            };
            let (sets, mask, count) = if performance {
                (
                    &groups.p_core_cpu_sets,
                    groups.p_core_mask,
                    groups.p_core_count,
                )
            } else {
                (
                    &groups.e_core_cpu_sets,
                    groups.e_core_mask,
                    groups.e_core_count,
                )
            };
            if !sets.is_empty() {
                info::set_process_default_cpu_sets(process.raw(), sets)
                    .map_err(|e| TmError::platform("SetProcessDefaultCpuSets", e.to_string()))?;
            } else if count > 0 && mask.count_ones() as usize == count {
                // Fallback for a topology without CPU Set IDs: a hard
                // affinity mask, only when it covers the whole tier.
                let native = usize::try_from(mask).map_err(|_| {
                    TmError::platform("SetProcessAffinityMask", "mask is out of range")
                })?;
                api::SetProcessAffinityMask(process.raw(), native)
                    .map_err(|e| TmError::platform("SetProcessAffinityMask", e.to_string()))?;
            } else {
                return Err(TmError::platform(
                    "core type",
                    "this core type's processors fit neither the CPU sets nor a complete \
                     affinity mask",
                ));
            }
        }
        CoreTypePreference::ForceAll => {
            // CPU sets alone do NOT stop Windows 11 Thread Director from
            // relegating a minimized/occluded process to the E-cores; the
            // EcoQoS opt-out below is what actually prevents that.
            let Some(groups) = super::cpu_info::hybrid_core_groups() else {
                return Err(TmError::platform(
                    "SetProcessDefaultCpuSets",
                    "this CPU is not hybrid; it has no separate core types",
                ));
            };
            let mut all_sets = groups.p_core_cpu_sets.clone();
            all_sets.extend_from_slice(&groups.e_core_cpu_sets);
            if !all_sets.is_empty() {
                info::set_process_default_cpu_sets(process.raw(), &all_sets)
                    .map_err(|e| TmError::platform("SetProcessDefaultCpuSets", e.to_string()))?;
            }
            // Restore the full system affinity mask in case an earlier
            // application restricted it through the fallback path. The
            // handle carries query access for exactly this comparison.
            // On >64-LP systems a multi-group process reports a process
            // mask of 0; that already means "runs anywhere", so only
            // restore when the mask is non-zero and actually restricted.
            let mut process_mask: usize = 0;
            let mut system_mask: usize = 0;
            api::GetProcessAffinityMask(process.raw(), &mut process_mask, &mut system_mask)
                .map_err(|e| TmError::platform("GetProcessAffinityMask", e.to_string()))?;
            if process_mask != 0 && process_mask != system_mask {
                api::SetProcessAffinityMask(process.raw(), system_mask)
                    .map_err(|e| TmError::platform("SetProcessAffinityMask", e.to_string()))?;
            }
            // Opt out of EcoQoS execution-speed throttling: ControlMask
            // claims the control, StateMask 0 clears it.
            use windows::Win32::System::Threading::{
                PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
            };
            let state = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                StateMask: 0,
            };
            info::set_process_information(process.raw(), ProcessPowerThrottling, &state)
                .map_err(|e| TmError::platform("SetProcessInformation(EcoQoS)", e.to_string()))?;
        }
    }
    note_attrs_changed(pid);
    Ok(())
}

/// Query the core-type preference currently applied to `pid`.
///
/// `Ok(None)` means the question cannot be answered honestly: the process
/// carries a custom restriction (own CPU set list or affinity mask) that
/// matches neither core tier.
pub fn get_core_type_preference(pid: u32) -> Result<Option<CoreTypePreference>> {
    get_core_type_preference_checked(pid, None)
}

pub fn get_core_type_preference_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<Option<CoreTypePreference>> {
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    )?;
    let ids = info::process_default_cpu_sets(process.raw())
        .map_err(|e| TmError::platform("GetProcessDefaultCpuSets", e.to_string()))?;
    let groups = super::cpu_info::hybrid_core_groups();
    // ForceAll pins every core's CPU set explicitly, restores the full
    // affinity mask and opts out of EcoQoS. The full CPU set list alone
    // would classify as a custom restriction, so detect the combination
    // first. The extra queries are best-effort: a failure must not break
    // the plain tier classification below.
    if !ids.is_empty()
        && let Ok(state) = info::process_information(
            process.raw(),
            th::ProcessPowerThrottling,
            th::PROCESS_POWER_THROTTLING_STATE {
                Version: th::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ..Default::default()
            },
        )
    {
        let mut process_mask: usize = 0;
        let mut system_mask: usize = 0;
        if api::GetProcessAffinityMask(process.raw(), &mut process_mask, &mut system_mask).is_ok()
            && is_force_all_state(
                &ids,
                process_mask as u64,
                system_mask as u64,
                groups,
                state.ControlMask,
                state.StateMask,
            )
        {
            return Ok(Some(CoreTypePreference::ForceAll));
        }
    }
    // The affinity mask matters only when no CPU set defaults exist: the
    // fallback path restricts through it instead.
    let (affinity_mask, system_mask) = if ids.is_empty() {
        let mut process_mask: usize = 0;
        let mut system_mask: usize = 0;
        api::GetProcessAffinityMask(process.raw(), &mut process_mask, &mut system_mask)
            .map_err(|e| TmError::platform("GetProcessAffinityMask", e.to_string()))?;
        (process_mask as u64, system_mask as u64)
    } else {
        (0, 0)
    };
    Ok(classify_core_type(&ids, affinity_mask, system_mask, groups))
}

/// Map a process's current restriction back to a core-type preference: its
/// default CPU set IDs first, then its affinity mask (the fallback path).
/// Pure so the mapping is unit-testable against simulated topologies.
pub(crate) fn classify_core_type(
    cpu_set_ids: &[u32],
    affinity_mask: u64,
    system_mask: u64,
    groups: Option<&super::cpu_info::HybridCoreGroups>,
) -> Option<CoreTypePreference> {
    let Some(groups) = groups else {
        // No hybrid topology known: only "no restriction at all" is
        // classifiable; anything else might be a custom setting.
        return (cpu_set_ids.is_empty() && affinity_mask == system_mask)
            .then_some(CoreTypePreference::Both);
    };
    if !cpu_set_ids.is_empty() {
        let mut sorted = cpu_set_ids.to_vec();
        sorted.sort_unstable();
        let mut p_sets = groups.p_core_cpu_sets.clone();
        p_sets.sort_unstable();
        let mut e_sets = groups.e_core_cpu_sets.clone();
        e_sets.sort_unstable();
        if sorted == p_sets {
            return Some(CoreTypePreference::Performance);
        }
        if sorted == e_sets {
            return Some(CoreTypePreference::Efficiency);
        }
        // A custom CPU set list matches no tier.
        return None;
    }
    // No CPU set defaults: unrestricted, or restricted through the
    // affinity-mask fallback.
    if affinity_mask == system_mask {
        return Some(CoreTypePreference::Both);
    }
    if groups.p_core_count > 0
        && groups.p_core_mask.count_ones() as usize == groups.p_core_count
        && affinity_mask == groups.p_core_mask
    {
        return Some(CoreTypePreference::Performance);
    }
    if groups.e_core_count > 0
        && groups.e_core_mask.count_ones() as usize == groups.e_core_count
        && affinity_mask == groups.e_core_mask
    {
        return Some(CoreTypePreference::Efficiency);
    }
    None
}

/// Detect the `ForceAll` state: every hybrid core's CPU set pinned
/// explicitly, the full system affinity mask, and EcoQoS execution-speed
/// throttling explicitly opted out. Pure so the mapping is unit-testable
/// against simulated topologies.
pub(crate) fn is_force_all_state(
    cpu_set_ids: &[u32],
    affinity_mask: u64,
    system_mask: u64,
    groups: Option<&super::cpu_info::HybridCoreGroups>,
    control_mask: u32,
    state_mask: u32,
) -> bool {
    let Some(groups) = groups else {
        return false;
    };
    // A zero affinity mask means a multi-group process on a >64-LP system;
    // GetProcessAffinityMask cannot report its real mask, so the mask check
    // is skipped rather than treated as a restriction.
    if affinity_mask != 0 && affinity_mask != system_mask {
        return false;
    }
    let flag = th::PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    // Opted out means the execution-speed control is claimed (ControlMask)
    // and cleared (StateMask). A process that never touched EcoQoS has a
    // zero ControlMask and must not classify as ForceAll.
    if control_mask & flag == 0 || state_mask & flag != 0 {
        return false;
    }
    let mut all_sets = groups.p_core_cpu_sets.clone();
    all_sets.extend_from_slice(&groups.e_core_cpu_sets);
    if all_sets.is_empty() {
        // This topology enumerated no CPU Set IDs, so the pin left no CPU
        // set evidence; mask + EcoQoS opt-out alone is indistinguishable
        // from a plain EcoQoS opt-out and stays unclassified.
        return false;
    }
    let mut sorted = cpu_set_ids.to_vec();
    sorted.sort_unstable();
    all_sets.sort_unstable();
    sorted == all_sets
}

/// Per-process token security facts (implement.md §12.2/§12.3):
/// real `TokenElevation` plus UAC virtualization state from
/// `TokenVirtualizationAllowed`/`TokenVirtualizationEnabled`. Access-denied
/// yields `None` fields — never fabricated values.
pub struct TokenSecurity {
    pub elevated: Option<bool>,
    pub virtualization: Option<tm_core::model::UacVirtualization>,
}

pub fn token_security(pid: u32) -> TokenSecurity {
    open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION)
        .ok()
        .and_then(|process| open_query_token(process.raw()))
        .map_or(
            TokenSecurity {
                elevated: None,
                virtualization: None,
            },
            |token| token_security_of(token.raw()),
        )
}

/// Open the token of an already-open process handle for a plain query.
/// `TOKEN_QUERY` is all an identity/elevation read needs, and the process
/// handle must carry `PROCESS_QUERY_LIMITED_INFORMATION`.
fn open_query_token(process: HANDLE) -> Option<OwnedHandle> {
    handle::open_process_token(process, windows::Win32::Security::TOKEN_QUERY).ok()
}

/// [`token_security`] for a token that is already open.
fn token_security_of(token: HANDLE) -> TokenSecurity {
    use windows::Win32::Security::{
        TOKEN_ELEVATION, TokenElevation, TokenVirtualizationAllowed, TokenVirtualizationEnabled,
    };

    let elevated = security::token_information::<TOKEN_ELEVATION>(token, TokenElevation)
        .ok()
        .map(|elevation| elevation.TokenIsElevated != 0);
    let allowed = security::token_information::<u32>(token, TokenVirtualizationAllowed).ok();
    let enabled = security::token_information::<u32>(token, TokenVirtualizationEnabled).ok();
    let virtualization = match (allowed, enabled) {
        (Some(a), Some(e)) => Some(if a == 0 {
            tm_core::model::UacVirtualization::NotAllowed
        } else if e != 0 {
            tm_core::model::UacVirtualization::Enabled
        } else {
            tm_core::model::UacVirtualization::Disabled
        }),
        _ => None,
    };
    TokenSecurity {
        elevated,
        virtualization,
    }
}

/// Token user of a process: the display name plus the string form of the
/// SID. The SID is what actually distinguishes SYSTEM (S-1-5-18) from
/// LOCAL SERVICE (S-1-5-19), NETWORK SERVICE (S-1-5-20) and per-service
/// accounts (S-1-5-80-...), which a bare account name cannot always do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenIdentity {
    pub name: String,
    pub sid: Option<String>,
}

/// Account name that owns `pid`, formatted like Task Manager's User column
/// ("DOMAIN\user", or a bare well-known name such as "SYSTEM").
///
/// sysinfo answers this from its own token query and returns nothing for
/// roughly half the process list, because it asks for more access than a
/// bare identity read needs. `PROCESS_QUERY_LIMITED_INFORMATION` is granted
/// for almost every process — protected ones included — and is enough to
/// open the token for `TOKEN_QUERY`, which is why this covers the session-0
/// service hosts whose User column used to read "—".
///
/// Returns `None` when the owner genuinely cannot be determined; callers must
/// never substitute a guessed account for it.
pub fn token_identity(pid: u32) -> Option<TokenIdentity> {
    let process = open_process(pid, th::PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    token_user_of(open_query_token(process.raw())?.raw())
}

/// [`token_identity`] for a token that is already open.
fn token_user_of(token: HANDLE) -> Option<TokenIdentity> {
    let sid = security::token_user(token).ok()?;
    Some(TokenIdentity {
        name: account_name_of_sid(&sid)?,
        sid: sid.to_text().ok(),
    })
}

/// Token identity of one process as the LocalSystem broker answers it: the
/// account name and SID plus the elevation and UAC-virtualization facts, all
/// read from ONE open token. A bounded, read-only payload — this exists so
/// the User/Elevated columns of SYSTEM and service processes do not stay
/// blank in an unelevated GUI, not as a generic token query interface.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessTokenIdentity {
    pub name: String,
    pub sid: Option<String>,
    pub elevated: Option<bool>,
    pub virtualization: Option<tm_core::model::UacVirtualization>,
}

/// Token identity of the EXACT live process `expected_start_epoch_s` names.
/// The identity check happens on the same handle the token is read from, so a
/// recycled PID can never hand over another process's account.
///
/// Opens with `PROCESS_QUERY_LIMITED_INFORMATION` without enabling
/// `SeDebugPrivilege` first; `SeDebugPrivilege` is only acquired briefly as a
/// fallback for non-PPL targets whose DACL denies ordinary access. Protected
/// (PPL) targets are never escalated against.
pub fn process_identity_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<ProcessTokenIdentity> {
    let read_token = |process: HANDLE| -> Result<ProcessTokenIdentity> {
        let token = open_query_token(process).ok_or_else(|| {
            TmError::platform("OpenProcessToken", "the process token cannot be queried")
        })?;
        let identity = token_user_of(token.raw()).ok_or_else(|| {
            TmError::platform("GetTokenInformation", "the token user cannot be read")
        })?;
        let security = token_security_of(token.raw());
        Ok(ProcessTokenIdentity {
            name: identity.name,
            sid: identity.sid,
            elevated: security.elevated,
            virtualization: security.virtualization,
        })
    };

    match open_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    ) {
        Ok(process) => {
            let first = read_token(process.raw());
            if first.is_ok() {
                return first;
            }
            // PPL processes refuse token queries even with SeDebugPrivilege;
            // do not escalate against them.
            if is_protected_level(process_protection_level(process.raw())) {
                return Err(TmError::platform(
                    "OpenProcessToken",
                    "protected process token cannot be queried",
                ));
            }
            let _debug_priv = acquire_debug_privilege();
            read_token(process.raw())
        }
        Err(TmError::ProcessNotFound { pid }) => Err(TmError::ProcessNotFound { pid }),
        Err(_) => {
            let _debug_priv = acquire_debug_privilege();
            let process = open_process_verified(
                pid,
                th::PROCESS_QUERY_LIMITED_INFORMATION,
                expected_start_epoch_s,
            )?;
            read_token(process.raw())
        }
    }
}

/// Memo for SID → account name. `LookupAccountSidW` can reach out to a domain
/// controller, and a domain-joined machine runs hundreds of processes under a
/// handful of accounts, so the answer is resolved once per distinct SID for
/// the life of the process. Account names do not change under a live SID.
static SID_NAMES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Option<String>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Canonical English name for a well-known SID. Windows localizes these
/// accounts ("Lokaler Dienst" on German systems); the User column and the
/// service catalog must agree on one spelling.
pub fn well_known_sid_name(sid: &str) -> Option<&'static str> {
    match sid {
        "S-1-5-18" => Some("SYSTEM"),
        "S-1-5-19" => Some("LOCAL SERVICE"),
        "S-1-5-20" => Some("NETWORK SERVICE"),
        "S-1-5-6" => Some("SERVICE"),
        _ => None,
    }
}

/// SID behind a canonical well-known account name. Used when the process
/// token cannot be opened but the service catalog knows the account; these
/// three SIDs are fixed by Windows, so this is identity, not a guess.
pub fn well_known_sid_for_account(account: &str) -> Option<&'static str> {
    let normalized = account.trim().to_ascii_uppercase();
    match normalized.as_str() {
        "SYSTEM" | "NT AUTHORITY\\SYSTEM" | "LOCAL SYSTEM" => Some("S-1-5-18"),
        "LOCAL SERVICE" | "NT AUTHORITY\\LOCAL SERVICE" => Some("S-1-5-19"),
        "NETWORK SERVICE" | "NT AUTHORITY\\NETWORK SERVICE" => Some("S-1-5-20"),
        "SERVICE" | "NT AUTHORITY\\SERVICE" => Some("S-1-5-6"),
        _ => None,
    }
}

/// Resolve a SID string ("S-1-5-18") to a canonical account name.
#[cfg(test)]
pub fn account_name_of_sid_string(sid_str: &str) -> Option<String> {
    if let Some(name) = well_known_sid_name(sid_str) {
        return Some(name.to_string());
    }
    account_name_of_sid(&Sid::parse(sid_str)?)
}

/// Resolve a SID to "DOMAIN\name", dropping the domain for the well-known
/// local accounts Task Manager shows bare ("SYSTEM", "LOCAL SERVICE",
/// "NETWORK SERVICE" all live in the pseudo-domain "NT-AUTORITÄT"/"NT
/// AUTHORITY", which only adds noise to a narrow column).
fn account_name_of_sid(sid: &Sid) -> Option<String> {
    // The memo key.
    let key = sid.to_text().ok();
    // Well-known accounts get one canonical, locale-independent spelling so
    // a German system does not show "Lokaler Dienst" next to the service
    // catalog's "LOCAL SERVICE".
    if let Some(name) = key.as_deref().and_then(well_known_sid_name) {
        return Some(name.to_string());
    }
    if let Some(key) = key.as_ref()
        && let Ok(cache) = SID_NAMES.lock()
        && let Some(hit) = cache.get(key)
    {
        return hit.clone();
    }
    let resolved = lookup_account_name(sid);
    if let Some(key) = key
        && let Ok(mut cache) = SID_NAMES.lock()
    {
        cache.insert(key, resolved.clone());
    }
    resolved
}

/// The uncached `LookupAccountSidW` round trip behind [`account_name_of_sid`].
fn lookup_account_name(sid: &Sid) -> Option<String> {
    let security::Account { name, domain, .. } = sid.account().ok()?;
    if name.is_empty() {
        return None;
    }
    Some(if domain.is_empty() || is_authority_domain(&domain) {
        name
    } else {
        format!("{domain}\\{name}")
    })
}

/// The NT AUTHORITY pseudo-domain under every locale name it is known by.
/// Localized Windows returns the translated string, so an English-only
/// comparison would leave "NT-AUTORITÄT\\SYSTEM" in the column on a German
/// system where Task Manager shows "SYSTEM".
fn is_authority_domain(domain: &str) -> bool {
    let normalized: String = domain
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_uppercase();
    normalized.starts_with("NTAUTHORIT") || normalized.starts_with("NTAUTORIT")
}

/// Enable or disable token virtualization for an exact live process. This is
/// the narrow equivalent of Task Manager's Details context-menu action: the
/// process handle is identity/critical checked first, the token must report
/// that virtualization is allowed, and only the virtualization DWORD is set.
pub fn set_uac_virtualization_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    enabled: bool,
) -> Result<()> {
    use windows::Win32::Security::{
        TOKEN_ADJUST_DEFAULT, TOKEN_QUERY, TokenVirtualizationAllowed, TokenVirtualizationEnabled,
    };

    let process = open_destructive_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    )?;
    let token = handle::open_process_token(process.raw(), TOKEN_QUERY | TOKEN_ADJUST_DEFAULT)
        .map_err(|error| TmError::platform("OpenProcessToken", error.to_string()))?;
    let allowed: u32 = security::token_information(token.raw(), TokenVirtualizationAllowed)
        .map_err(|error| {
            TmError::platform("GetTokenInformation(virtualization)", error.to_string())
        })?;
    if allowed == 0 {
        return Err(TmError::platform(
            "UAC virtualization",
            "virtualization is not allowed for this process token",
        ));
    }
    security::set_token_value(token.raw(), TokenVirtualizationEnabled, enabled.into()).map_err(
        |error| TmError::platform("SetTokenInformation(virtualization)", error.to_string()),
    )?;
    note_attrs_changed(pid);
    Ok(())
}

// ------------------------------------------------------------------ elevation / launch

pub fn is_elevated() -> bool {
    token_security(std::process::id()).elevated.unwrap_or(false)
}

pub fn elevation_status() -> Option<bool> {
    token_security(std::process::id()).elevated
}

pub fn run_new_task(command_line: &str, elevate: bool) -> Result<()> {
    let (file, params) = split_command(command_line);
    if file.is_empty() {
        return Err(TmError::platform("run_new_task", "empty command"));
    }
    // Never wait on the caller's thread: ShellExecuteExW itself is quick,
    // but the old 500 ms failure-probe wait blocked UI-thread callers such
    // as "services.msc" / "ms-settings:" jumps for up to half a second
    // (implement.md §18.1). Failure probing is opt-in via
    // [`run_new_task_probe`] and belongs on worker threads only.
    shell_execute(&file, params.as_deref(), elevate)
}

/// Like [`run_new_task`], for callers that report the launch outcome (the
/// Run dialog, the native-Task-Manager escape hatch). Must be called off the
/// UI thread.
///
/// The outcome is `ShellExecuteExW`'s: by the time it returns the process
/// exists (or creation failed and is reported). This used to wait another
/// 500 ms on the new process and then ignore the result, which delayed every
/// report and kept Task Manager's IFEO interception lifted for half a second
/// longer without detecting anything. An early non-zero exit is not treated
/// as failure either: launchers such as `explorer.exe <folder>` hand off and
/// exit with 1 by design.
pub fn run_new_task_probe(command_line: &str, elevate: bool) -> Result<()> {
    run_new_task(command_line, elevate)
}

/// Launch a helper and wait off the UI thread for its real exit status.
/// Intended for explicit installer/uninstaller flows where "spawned" is not a
/// sufficient success condition.
pub(crate) fn run_new_task_wait(
    command_line: &str,
    elevate: bool,
    timeout: std::time::Duration,
) -> Result<()> {
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::UI::Shell::SEE_MASK_FLAG_NO_UI;

    let (file, params) = split_command(command_line);
    if file.is_empty() {
        return Err(TmError::platform("run_new_task", "empty command"));
    }
    let verb = elevate.then_some("runas");
    let process = shell_execute_ex(verb, &file, params.as_deref(), SEE_MASK_FLAG_NO_UI)
        .map_err(|error| {
            TmError::platform("ShellExecuteExW", format!("{error} (elevation denied?)"))
        })?
        .ok_or_else(|| {
            TmError::platform("elevated helper", "Windows did not return a process handle")
        })?;
    let timeout_ms = timeout.as_millis().min(u128::from(u32::MAX)) as u32;
    let wait = WaitForSingleObject(process.raw(), timeout_ms);
    if wait == WAIT_OBJECT_0 {
        let mut exit_code = 0u32;
        match api::GetExitCodeProcess(process.raw(), &mut exit_code) {
            Err(error) => Err(TmError::platform("elevated helper exit", error.to_string())),
            Ok(()) if exit_code == 0 => Ok(()),
            Ok(()) => Err(TmError::platform(
                "elevated helper",
                format!("helper exited with status {exit_code}"),
            )),
        }
    } else if wait == WAIT_TIMEOUT {
        Err(TmError::platform(
            "elevated helper",
            format!(
                "helper did not finish within {} seconds; its final state is unknown",
                timeout.as_secs()
            ),
        ))
    } else {
        Err(TmError::platform(
            "elevated helper wait",
            std::io::Error::last_os_error().to_string(),
        ))
    }
}

pub fn relaunch_elevated() -> Result<()> {
    let exe =
        std::env::current_exe().map_err(|e| TmError::platform("current_exe", e.to_string()))?;
    shell_execute(
        &exe.to_string_lossy(),
        Some("--single-instance-handoff"),
        true,
    )
}

// ------------------------------------------------------------------ shell helpers

/// Reveal `path` in Explorer with the file preselected.
pub fn open_file_location(path: &str) -> Result<()> {
    if path.is_empty() {
        return Err(TmError::platform("open_file_location", "no path"));
    }
    // The path is interpolated into `explorer.exe /select,"..."`. No valid
    // Windows path contains a double quote, but the value can originate in a
    // registry Run entry / desktop file (see `tabs::startup`), so reject the
    // one character that could terminate the quoted argument rather than
    // forwarding it to the shell.
    if path.contains('"') {
        return Err(TmError::platform(
            "open_file_location",
            "path contains a quote and cannot be passed to Explorer",
        ));
    }
    shell_execute("explorer.exe", Some(&format!("/select,\"{path}\"")), false)
}

/// Open the Explorer Properties dialog for `path` (SEE_MASK_INVOKEIDLIST
/// with the "properties" verb).
pub fn open_properties(path: &str) -> Result<()> {
    use windows::Win32::UI::Shell::SEE_MASK_INVOKEIDLIST;
    shell_execute_ex(Some("properties"), path, None, SEE_MASK_INVOKEIDLIST)
        .map_err(|e| TmError::platform("ShellExecuteExW(properties)", e.to_string()))?;
    Ok(())
}

/// Open a URL / document with the default handler.
pub fn open_url(url: &str) -> Result<()> {
    shell_execute(url, None, false)
}

/// Launch Registry Editor (`regedit.exe -m`) so it opens at `LastKey`.
/// `-m` forces a fresh instance even when Regedit is already running, so the
/// updated `LastKey` always takes effect.
pub fn open_regedit() -> Result<()> {
    shell_execute("regedit.exe", Some("-m"), false)
}

/// Launch the Windows Task Scheduler MMC snap-in (`taskschd.msc`).
pub fn open_task_scheduler() -> Result<()> {
    shell_execute("taskschd.msc", None, false)
}

/// Flags for `MINIDUMP_TYPE` matching the tiers offered by System Informer / Process Hacker:
///
/// * Minimal: thread information and data segments (smallest dump).
/// * Limited: full memory without handle data or IPT trace.
/// * Normal: full memory, handle data, unloaded modules, memory info, thread info.
///   This matches standard Task Manager dump output.
/// * Full: comprehensive dump with all segments, full memory, handles, unloaded modules,
///   indirect memory, thread data, private memory, memory info, code segs, auxiliary state,
///   token info, module headers, AVX context, IPT trace.
pub const DUMP_TYPE_MINIMAL: i32 = 0x0000_0001 // MiniDumpWithDataSegs
    | 0x0000_0020  // MiniDumpWithUnloadedModules
    | 0x0000_1000  // MiniDumpWithThreadInfo
    | 0x0002_0000; // MiniDumpIgnoreInaccessibleMemory

pub const DUMP_TYPE_LIMITED: i32 = 0x0000_0002 // MiniDumpWithFullMemory
    | 0x0000_0020  // MiniDumpWithUnloadedModules
    | 0x0000_0800  // MiniDumpWithFullMemoryInfo
    | 0x0000_1000  // MiniDumpWithThreadInfo
    | 0x0002_0000; // MiniDumpIgnoreInaccessibleMemory

pub const DUMP_TYPE_NORMAL: i32 = 0x0000_0002 // MiniDumpWithFullMemory
    | 0x0000_0004  // MiniDumpWithHandleData
    | 0x0000_0020  // MiniDumpWithUnloadedModules
    | 0x0000_0800  // MiniDumpWithFullMemoryInfo
    | 0x0000_1000  // MiniDumpWithThreadInfo
    | 0x0002_0000  // MiniDumpIgnoreInaccessibleMemory
    | 0x0040_0000; // MiniDumpWithIptTrace

pub const DUMP_TYPE_FULL: i32 = 0x0000_0001 // MiniDumpWithDataSegs
    | 0x0000_0002  // MiniDumpWithFullMemory
    | 0x0000_0004  // MiniDumpWithHandleData
    | 0x0000_0020  // MiniDumpWithUnloadedModules
    | 0x0000_0040  // MiniDumpWithIndirectlyReferencedMemory
    | 0x0000_0100  // MiniDumpWithProcessThreadData
    | 0x0000_0200  // MiniDumpWithPrivateReadWriteMemory
    | 0x0000_0800  // MiniDumpWithFullMemoryInfo
    | 0x0000_2000  // MiniDumpWithCodeSegs
    | 0x0000_8000  // MiniDumpWithFullAuxiliaryState
    | 0x0001_0000  // MiniDumpWithPrivateWriteCopyMemory
    | 0x0002_0000  // MiniDumpIgnoreInaccessibleMemory
    | 0x0004_0000  // MiniDumpWithTokenInformation
    | 0x0008_0000  // MiniDumpWithModuleHeaders
    | 0x0020_0000  // MiniDumpWithAvxXStateContext
    | 0x0040_0000; // MiniDumpWithIptTrace

/// Fallback for the rare process whose address space cannot be captured at
/// all (a target that is exiting, or one whose working set the kernel refuses
/// to walk). Keeps everything except full memory, so the result is still a
/// real crash dump rather than nothing.
pub const DUMP_TYPE_REDUCED: i32 = 0x0000_0001 // MiniDumpWithDataSegs
    | 0x0000_0004  // MiniDumpWithHandleData
    | 0x0000_0020  // MiniDumpWithUnloadedModules
    | 0x0000_0100  // MiniDumpWithIndirectlyReferencedMemory
    | 0x0000_0800  // MiniDumpWithFullMemoryInfo
    | 0x0000_1000  // MiniDumpWithThreadInfo
    | 0x0002_0000; // MiniDumpIgnoreInaccessibleMemory

/// Write a minidump of `pid` to `path` via dbghelp's MiniDumpWriteDump.
/// The creation time is verified through the dump handle before any output
/// file is created, so a recycled pid can never dump an unrelated process.
///
/// Supports the dump levels matching System Informer ([`DumpType`]).
/// A target whose address space cannot be captured in full is retried once at
/// [`DUMP_TYPE_REDUCED`] rather than failing outright (for types requesting full memory).
pub fn create_dump_file(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    path: &std::path::Path,
    dump_type: tm_core::model::DumpType,
) -> Result<()> {
    create_dump_file_with_progress(pid, expected_start_epoch_s, path, dump_type, None)
}

/// Write a minidump of `pid` to `path` with progress tracking and cooperative cancellation.
pub fn create_dump_file_with_progress(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    path: &std::path::Path,
    dump_type: tm_core::model::DumpType,
    progress: Option<std::sync::Arc<tm_core::model::DumpProgressTracker>>,
) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    use windows::Win32::System::Diagnostics::Debug::{
        CancelCallback, MINIDUMP_CALLBACK_INFORMATION, MINIDUMP_CALLBACK_INPUT,
        MINIDUMP_CALLBACK_OUTPUT, MINIDUMP_TYPE, MiniDumpWriteDump,
    };

    if progress.as_ref().is_some_and(|p| p.is_cancelled()) {
        return Err(TmError::Canceled);
    }

    // Fail closed against PPL targets before requesting PROCESS_VM_READ /
    // PROCESS_DUP_HANDLE or enabling SeDebugPrivilege.
    refuse_protected_process_for_invasive_op(pid, expected_start_epoch_s, "create dump")?;

    // A full-memory dump reads the target's whole address space, so
    // PROCESS_VM_READ is not optional and PROCESS_QUERY_INFORMATION (not the
    // LIMITED variant) is what dbghelp needs to enumerate it. Debug privilege
    // is enabled only for the duration of this operation.
    let _debug_priv = acquire_debug_privilege();
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_INFORMATION | th::PROCESS_VM_READ | th::PROCESS_DUP_HANDLE,
        expected_start_epoch_s,
    )?;
    // dbghelp is single-threaded: Windows documents every one of its functions
    // as unsafe to call from two threads at once. The GUI writes one dump at a
    // time, but that is not this function's to rely on. Taken after the target
    // is open, so a queued dump still refers to the process it was asked for.
    static DBGHELP: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _dbghelp = tm_core::sync::lock(&DBGHELP);
    if progress.as_ref().is_some_and(|p| p.is_cancelled()) {
        return Err(TmError::Canceled);
    }
    {
        // Truncates an existing dump, so a shorter one leaves no stale bytes.
        // Delete sharing stays off while dbghelp writes.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .open(path)
            .map_err(|e| TmError::platform("CreateFileW(dump)", e.to_string()))?;

        struct CallbackContext<'a> {
            file: &'a std::fs::File,
            progress: Option<std::sync::Arc<tm_core::model::DumpProgressTracker>>,
            counter: std::sync::atomic::AtomicU32,
        }

        let ctx = CallbackContext {
            file: &file,
            progress: progress.clone(),
            counter: std::sync::atomic::AtomicU32::new(0),
        };

        unsafe extern "system" fn dump_callback(
            callback_param: *mut core::ffi::c_void,
            callback_input: *const MINIDUMP_CALLBACK_INPUT,
            callback_output: *mut MINIDUMP_CALLBACK_OUTPUT,
        ) -> windows::core::BOOL {
            // SAFETY: dbghelp passes `CallbackParam`, which is the context that
            // outlives the call, and valid input and output structures. The
            // output is an integer union, so any member may be written.
            let (ctx, cb_type, cancel_state) = unsafe {
                (
                    &*callback_param.cast::<CallbackContext>(),
                    (*callback_input).CallbackType,
                    &mut (*callback_output).Anonymous.Anonymous2,
                )
            };
            if cb_type == CancelCallback.0 as u32 {
                #[cfg(test)]
                if CANCEL_FROM_DUMP_CALLBACK.get()
                    && let Some(tracker) = &ctx.progress
                {
                    tracker.request_cancel();
                }
                let cancelled = ctx.progress.as_ref().is_some_and(|p| p.is_cancelled());
                cancel_state.Cancel = cancelled.into();
                if !cancelled {
                    cancel_state.CheckCancel = true.into();
                    // Sample the file size every 32 callbacks to minimize
                    // syscall overhead while keeping UI progress updates
                    // responsive.
                    if let Some(tracker) = &ctx.progress
                        && ctx
                            .counter
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                            .is_multiple_of(32)
                        && let Ok(written) = ctx.file.metadata().map(|meta| meta.len())
                        && written > 0
                    {
                        tracker.set_bytes_written(written);
                    }
                }
            }
            windows::core::BOOL::from(true)
        }

        let cb_info = MINIDUMP_CALLBACK_INFORMATION {
            CallbackRoutine: Some(dump_callback),
            CallbackParam: &ctx as *const CallbackContext as *mut core::ffi::c_void,
        };

        let flags = match dump_type {
            tm_core::model::DumpType::Minimal => DUMP_TYPE_MINIMAL,
            tm_core::model::DumpType::Limited => DUMP_TYPE_LIMITED,
            tm_core::model::DumpType::Normal => DUMP_TYPE_NORMAL,
            tm_core::model::DumpType::Full => DUMP_TYPE_FULL,
        };
        let write = |flags| {
            // SAFETY: both handles are open for the whole call, `cb_info` and
            // the context it points to outlive it, and `DBGHELP` keeps every
            // other thread out of the library.
            unsafe {
                MiniDumpWriteDump(
                    process.raw(),
                    pid,
                    file.raw(),
                    MINIDUMP_TYPE(flags),
                    None,
                    None,
                    Some(&cb_info),
                )
            }
        };
        let mut dump_result = write(flags);

        let is_cancelled = progress.as_ref().is_some_and(|p| p.is_cancelled());

        if dump_result.is_err() && !is_cancelled && dump_type != tm_core::model::DumpType::Minimal {
            // Rewind: the failed attempt left a partial file behind, and
            // MiniDumpWriteDump writes from the current position.
            let _ = std::io::Seek::rewind(&mut &file);
            let _ = file.set_len(0);
            dump_result = write(DUMP_TYPE_REDUCED);
        }

        if let Ok(written) = file.metadata().map(|meta| meta.len())
            && let Some(ref tracker) = progress
            && written > 0
        {
            tracker.set_bytes_written(written);
        }

        drop(file);

        let was_cancelled = is_cancelled || progress.as_ref().is_some_and(|p| p.is_cancelled());
        if dump_result.is_err() || was_cancelled {
            let _ = std::fs::remove_file(path);
        }

        if was_cancelled {
            return Err(TmError::Canceled);
        }

        dump_result.map_err(|e| TmError::platform("MiniDumpWriteDump", e.to_string()))
    }
}

/// `SYSDBG_COMMAND::SysDbgGetLiveKernelDump` (37).
const SYSDBG_GET_LIVE_KERNEL_DUMP: i32 = 37;
/// `SYSDBG_LIVEDUMP_CONTROL_VERSION` (v1 layout supported by Windows 10 and 11).
const SYSDBG_LIVEDUMP_CONTROL_VERSION: u32 = 1;
/// `LIVE_SYSTEM_DUMP` pseudo-bugcheck code used by Windows Task Manager.
const LIVE_SYSTEM_DUMP_BUGCHECK: u32 = 0x0000_0161;

// `SYSDBG_LIVEDUMP_CONTROL_FLAGS` bit positions.
const LIVEDUMP_FLAG_COMPRESS_PAGES: u32 = 1 << 1;
const LIVEDUMP_FLAG_INCLUDE_USER_PAGES: u32 = 1 << 2;
const LIVEDUMP_FLAG_ABORT_IF_LOW_MEM: u32 = 1 << 3;

// `SYSDBG_LIVEDUMP_CONTROL_ADDPAGES` bit positions.
const LIVEDUMP_ADDPAGES_HYPERVISOR: u32 = 1 << 0;
const LIVEDUMP_ADDPAGES_NON_ESSENTIAL_HYPERVISOR: u32 = 1 << 1;

const STATUS_INSUFFICIENT_RESOURCES: i32 = 0xC000_009Au32 as i32;
const STATUS_NO_MEMORY: i32 = 0xC000_0017u32 as i32;
const STATUS_PRIVILEGE_NOT_HELD: i32 = 0xC000_0061u32 as i32;
const STATUS_CANCELLED: i32 = 0xC000_0120u32 as i32;

/// Native `SYSDBG_LIVEDUMP_CONTROL` (v1) passed to
/// `ntdll.dll::NtSystemDebugControl(SysDbgGetLiveKernelDump, ...)`.
#[repr(C)]
struct SysDbgLiveDumpControlV1 {
    version: u32,
    bug_check_code: u32,
    bug_check_param1: usize,
    bug_check_param2: usize,
    bug_check_param3: usize,
    bug_check_param4: usize,
    dump_file_handle: HANDLE,
    cancel_event_handle: HANDLE,
    flags: u32,
    add_pages_control: u32,
}

/// Map [`tm_core::model::LiveKernelDumpOptions`] to `(flags, add_pages_control)`
/// bitmasks for `SYSDBG_LIVEDUMP_CONTROL`.
fn live_kernel_dump_flags(options: tm_core::model::LiveKernelDumpOptions) -> (u32, u32) {
    let mut flags = LIVEDUMP_FLAG_COMPRESS_PAGES;
    if options.capture_user_pages {
        flags |= LIVEDUMP_FLAG_INCLUDE_USER_PAGES;
    }
    if options.abort_if_memory_insufficient {
        flags |= LIVEDUMP_FLAG_ABORT_IF_LOW_MEM;
    }
    let mut add_pages = 0u32;
    if options.capture_hypervisor_pages {
        add_pages |= LIVEDUMP_ADDPAGES_HYPERVISOR;
        if options.include_non_essential_pages {
            add_pages |= LIVEDUMP_ADDPAGES_NON_ESSENTIAL_HYPERVISOR;
        }
    }
    (flags, add_pages)
}

/// Write a live kernel memory dump to `path` via
/// `ntdll.dll::NtSystemDebugControl(SysDbgGetLiveKernelDump)`.
///
/// Always executes under the GUI's own token so a user-chosen file path can
/// never become a LocalSystem write primitive; requires administrator rights
/// (`SeDebugPrivilege`).
pub fn create_live_kernel_dump(
    path: &std::path::Path,
    options: tm_core::model::LiveKernelDumpOptions,
    progress: Option<std::sync::Arc<tm_core::model::DumpProgressTracker>>,
) -> Result<()> {
    use crate::win::win32::module::Library;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};

    type NtSystemDebugControlFn = unsafe extern "system" fn(
        i32,
        *mut core::ffi::c_void,
        u32,
        *mut core::ffi::c_void,
        u32,
        *mut u32,
    ) -> i32;

    if progress.as_ref().is_some_and(|p| p.is_cancelled()) {
        return Err(TmError::Canceled);
    }

    let ntdll =
        Library::loaded("ntdll.dll").map_err(|e| TmError::platform("ntdll.dll", e.to_string()))?;
    // SAFETY: documented NT native signature of `NtSystemDebugControl`.
    let nt_system_debug_control =
        unsafe { ntdll.export::<NtSystemDebugControlFn>(c"NtSystemDebugControl") }.ok_or(
            TmError::Unsupported("NtSystemDebugControl is not available on this Windows version"),
        )?;

    let _priv_guard = acquire_debug_privilege();

    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| TmError::platform("create live kernel dump file", e.to_string()))?;

    // SAFETY: creating an unnamed manual-reset event requires no external pointers;
    // `handle::own` takes ownership of the freshly created Win32 handle.
    let cancel_event = unsafe { CreateEventW(None, true, false, None).map(|h| handle::own(h)) }
        .map_err(|e| TmError::platform("CreateEventW", e.to_string()))?;

    let done = Arc::new(AtomicBool::new(false));
    let watcher = progress.as_ref().map(|tracker| {
        let tracker = tracker.clone();
        let done = done.clone();
        let path_buf = path.to_path_buf();
        let raw_event = cancel_event.raw().0 as usize;
        std::thread::Builder::new()
            .name("tm-livedump-watch".into())
            .spawn(move || {
                let mut signaled = false;
                while !done.load(Ordering::Acquire) {
                    if !signaled && tracker.is_cancelled() {
                        // SAFETY: `cancel_event` outlives this thread because we
                        // join before dropping `cancel_event`.
                        let _ = unsafe { SetEvent(HANDLE(raw_event as *mut core::ffi::c_void)) };
                        signaled = true;
                    }
                    if let Ok(meta) = std::fs::metadata(&path_buf) {
                        tracker.set_bytes_written(meta.len());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            })
            .ok()
    });

    let (flags, add_pages_control) = live_kernel_dump_flags(options);
    let mut control = SysDbgLiveDumpControlV1 {
        version: SYSDBG_LIVEDUMP_CONTROL_VERSION,
        bug_check_code: LIVE_SYSTEM_DUMP_BUGCHECK,
        bug_check_param1: 0,
        bug_check_param2: 0,
        bug_check_param3: 0,
        bug_check_param4: 0,
        dump_file_handle: HANDLE(file.as_raw_handle()),
        cancel_event_handle: cancel_event.raw(),
        flags,
        add_pages_control,
    };

    // SAFETY: `control` is properly initialized, aligned, and its handles
    // remain open for the duration of the synchronous call.
    let status = unsafe {
        nt_system_debug_control(
            SYSDBG_GET_LIVE_KERNEL_DUMP,
            std::ptr::from_mut(&mut control).cast(),
            std::mem::size_of::<SysDbgLiveDumpControlV1>() as u32,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
        )
    };

    done.store(true, Ordering::Release);
    if let Some(Some(handle)) = watcher {
        let _ = handle.join();
    }
    if let Some(tracker) = &progress
        && let Ok(meta) = file.metadata()
    {
        tracker.set_bytes_written(meta.len());
    }
    drop(file);
    drop(cancel_event);

    let was_cancelled =
        status == STATUS_CANCELLED || progress.as_ref().is_some_and(|p| p.is_cancelled());
    if status < 0 || was_cancelled {
        let _ = std::fs::remove_file(path);
    }
    if was_cancelled {
        return Err(TmError::Canceled);
    }
    if status >= 0 {
        return Ok(());
    }
    match status {
        STATUS_PRIVILEGE_NOT_HELD => Err(TmError::platform(
            "NtSystemDebugControl",
            "live kernel memory dump requires administrator privileges (SeDebugPrivilege)",
        )),
        STATUS_INSUFFICIENT_RESOURCES | STATUS_NO_MEMORY => Err(TmError::platform(
            "NtSystemDebugControl",
            "aborted: insufficient available memory for live kernel dump",
        )),
        other => Err(TmError::platform(
            "NtSystemDebugControl",
            format!("live kernel dump failed (NTSTATUS 0x{:08X})", other as u32),
        )),
    }
}

// Lets a test cancel a dump that is certainly being written: dbghelp calls back
// on the thread that asked for the dump.
#[cfg(test)]
thread_local! {
    static CANCEL_FROM_DUMP_CALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct PrivilegeRefState {
    active: usize,
    enabled_by_us: bool,
}

impl PrivilegeRefState {
    const fn new() -> Self {
        Self {
            active: 0,
            enabled_by_us: false,
        }
    }
}

static DEBUG_PRIV_STATE: std::sync::Mutex<PrivilegeRefState> =
    std::sync::Mutex::new(PrivilegeRefState::new());
static SYSTEM_PROFILE_PRIV_STATE: std::sync::Mutex<PrivilegeRefState> =
    std::sync::Mutex::new(PrivilegeRefState::new());
static BASE_PRIORITY_PRIV_STATE: std::sync::Mutex<PrivilegeRefState> =
    std::sync::Mutex::new(PrivilegeRefState::new());

/// Ref-counted RAII guard for a Windows token privilege.
///
/// Enables the privilege on the process token when the active count moves from
/// `0 -> 1` and disables it again when the last concurrent guard drops
/// (`1 -> 0`) — only if this guard was the one that enabled it. Idle GUI and
/// LocalSystem service tokens therefore hold `SeDebugPrivilege` and
/// `SeSystemProfilePrivilege` disabled instead of permanently enabled.
pub struct ScopedPrivilege {
    state: &'static std::sync::Mutex<PrivilegeRefState>,
    name: &'static str,
}

impl Drop for ScopedPrivilege {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = state.active.saturating_sub(1);
        if state.active == 0 && state.enabled_by_us {
            security::set_own_privilege(self.name, false);
            state.enabled_by_us = false;
        }
    }
}

fn acquire_scoped_privilege(
    state: &'static std::sync::Mutex<PrivilegeRefState>,
    name: &'static str,
) -> ScopedPrivilege {
    let mut guard = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.active == 0 {
        guard.enabled_by_us = security::set_own_privilege(name, true);
    }
    guard.active = guard.active.saturating_add(1);
    drop(guard);
    ScopedPrivilege { state, name }
}

/// Best-effort scoped `SeDebugPrivilege` guard on the current process token.
///
/// Only an elevated or LocalSystem token holds the privilege at all; for
/// ordinary tokens this is a no-op. Overlapping guards keep the privilege
/// active until the last guard drops.
pub fn acquire_debug_privilege() -> ScopedPrivilege {
    acquire_scoped_privilege(&DEBUG_PRIV_STATE, "SeDebugPrivilege")
}

/// Best-effort scoped `SeSystemProfilePrivilege` guard on the current process
/// token (used only while starting/enabling an ETW profile session).
pub(crate) fn acquire_system_profile_privilege() -> ScopedPrivilege {
    acquire_scoped_privilege(&SYSTEM_PROFILE_PRIV_STATE, "SeSystemProfilePrivilege")
}

/// Best-effort scoped `SeIncreaseBasePriorityPrivilege` guard, needed to set
/// the realtime priority class.
fn acquire_base_priority_privilege() -> ScopedPrivilege {
    acquire_scoped_privilege(&BASE_PRIORITY_PRIV_STATE, "SeIncreaseBasePriorityPrivilege")
}

fn shell_execute(file: &str, params: Option<&str>, elevate: bool) -> Result<()> {
    use windows::Win32::UI::Shell::SEE_MASK_FLAG_NO_UI;
    shell_execute_ex(
        elevate.then_some("runas"),
        file,
        params,
        SEE_MASK_FLAG_NO_UI,
    )
    .map(drop)
    .map_err(|e| TmError::platform("ShellExecuteExW", format!("{e} (elevation denied?)")))
}

/// `ShellExecuteExW`, returning the launched process when Windows reports one.
///
/// `SEE_MASK_NOCLOSEPROCESS` makes the caller the owner of that handle. Leaking
/// it would keep the launched process's kernel object alive after it exits (an
/// unreapable entry whose pid cannot be reused) for as long as this
/// long-running app lives, once per "Run new task", "Open file location" and
/// opened URL.
fn shell_execute_ex(
    verb: Option<&str>,
    file: &str,
    params: Option<&str>,
    mask: u32,
) -> windows::core::Result<Option<OwnedHandle>> {
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

    let file = wide(file);
    let params = params.map(wide);
    let verb = verb.map(wide);
    let pointer = |text: &Option<Vec<u16>>| {
        text.as_ref()
            .map_or(PCWSTR::null(), |text| PCWSTR(text.as_ptr()))
    };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | mask,
        lpVerb: pointer(&verb),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: pointer(&params),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `cbSize` matches the structure, every string is NUL-terminated
    // and outlives the call, and with this mask a process handle in the result
    // belongs to the caller.
    unsafe {
        ShellExecuteExW(&mut info)?;
        Ok((!info.hProcess.is_invalid()).then(|| handle::own(info.hProcess)))
    }
}

/// Split "prog args..." respecting quotes into (file, params).
fn split_command(cmd: &str) -> (String, Option<String>) {
    let cmd = cmd.trim();
    if cmd.starts_with('"')
        && let Some(end) = cmd[1..].find('"')
    {
        let file = cmd[1..1 + end].to_string();
        let rest = cmd[2 + end..].trim();
        return (file, (!rest.is_empty()).then(|| rest.to_string()));
    }
    match cmd.split_once(' ') {
        Some((f, p)) => (f.to_string(), Some(p.trim().to_string())),
        None => (cmd.to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(pid: u32, parent_pid: u32, create_time: u64) -> super::super::cpu_load::TreeLink {
        super::super::cpu_load::TreeLink {
            pid,
            parent_pid,
            create_time,
        }
    }

    /// A recorded parent PID is only evidence of parenthood when the child is
    /// not older than the process now holding that PID. explorer.exe records
    /// userinit as its parent; once userinit has exited and a new process
    /// inherits the PID, ending that new process's tree must not take the
    /// shell down with it.
    #[test]
    fn tree_walk_rejects_children_older_than_a_recycled_parent_pid() {
        let table = [
            link(100, 4, 1_000),   // the selected root
            link(200, 100, 500),   // explorer: recorded parent 100, but older
            link(201, 200, 600),   // explorer's own child
            link(300, 100, 1_500), // a genuine child
            link(400, 300, 1_600), // a genuine grandchild
            link(500, 300, 1_200), // older than 300: 300's PID was recycled
            link(0, 0, 0),         // Idle names itself as its parent
        ];
        let pids: Vec<u32> = descendants(100, 1_000, &table)
            .iter()
            .map(|link| link.pid)
            .collect();
        assert_eq!(pids, [300, 400]);
    }

    /// A child created in the same 100 ns tick as its parent is still its
    /// child, and a parent-link cycle (two recycled PIDs naming each other)
    /// cannot loop the walk.
    #[test]
    fn tree_walk_accepts_simultaneous_births_and_survives_cycles() {
        let table = [link(10, 11, 50), link(11, 10, 50), link(12, 10, 50)];
        let mut pids: Vec<u32> = descendants(10, 50, &table)
            .iter()
            .map(|link| link.pid)
            .collect();
        pids.sort_unstable();
        assert_eq!(pids, [11, 12]);
    }

    /// Live: the kernel snapshot links this test process to its parent with
    /// a creation time identical to the one its own handle reports, which is
    /// what lets terminate_verified re-check each child exactly.
    #[test]
    fn kernel_tree_snapshot_matches_handle_creation_time() {
        let me = std::process::id();
        let table = super::super::cpu_load::process_tree_snapshot().expect("kernel process table");
        let own = table
            .iter()
            .find(|link| link.pid == me)
            .expect("own process is in the table");
        let handle = open_process(me, th::PROCESS_QUERY_LIMITED_INFORMATION).expect("open self");
        let birth = creation_filetime_from_handle(handle.raw());
        assert_eq!(Some(own.create_time), birth);
        assert_ne!(own.parent_pid, me);
    }

    /// A vanished PID must surface as "not found", the variant the tree kill
    /// treats as already done. windows-rs reports ERROR_INVALID_PARAMETER as
    /// an HRESULT, which a bare `== 87` never matched.
    #[test]
    fn opening_a_missing_pid_reports_process_not_found() {
        // PIDs are multiples of 4; this one can never be issued.
        let missing = 0xFFFF_FFF1;
        assert!(matches!(
            open_process(missing, th::PROCESS_QUERY_LIMITED_INFORMATION),
            Err(TmError::ProcessNotFound { pid }) if pid == missing
        ));
    }

    /// Every scheduling change that can stall the `WH_KEYBOARD_LL` hook
    /// thread must refuse this process, because the cost is paid by every
    /// application on the desktop and not by TaskMan. The repairing direction
    /// of the two reversible ones stays available.
    #[test]
    fn scheduling_changes_aimed_at_this_process_are_refused() {
        let me = std::process::id();

        assert!(suspend_process_checked(me, None, true).is_err(), "suspend");
        assert!(
            set_priority_checked(me, None, PriorityClass::Low).is_err(),
            "priority"
        );
        assert!(set_affinity_checked(me, None, 1).is_err(), "affinity");
        assert!(
            set_efficiency_mode_checked(me, None, true).is_err(),
            "efficiency mode"
        );

        // The way back out is not a scheduling change that can strand the
        // hook thread, so it is not refused. Both are no-ops on a process
        // that is neither suspended nor throttled.
        assert!(suspend_process_checked(me, None, false).is_ok(), "resume");
        assert!(
            set_efficiency_mode_checked(me, None, false).is_ok(),
            "efficiency mode off"
        );
    }

    /// The token path must resolve an ordinary user process. Windows can
    /// deny TOKEN_QUERY for every protected service host to an unelevated
    /// caller; the separate service-catalog test covers their account source.
    #[test]
    fn token_identity_resolves_the_owning_account() {
        let own = token_identity(std::process::id()).expect("own process has an owner");
        assert!(!own.name.is_empty());
        assert!(
            !own.name.contains('\u{0}'),
            "no embedded NULs: {}",
            own.name
        );
        assert!(
            own.sid.as_deref().is_some_and(|sid| sid.starts_with("S-")),
            "own SID must be a string SID: {own:?}"
        );
    }

    /// The brokered identity read answers the same account for the exact
    /// process the caller named, plus the elevation fact from the same token.
    /// A wrong creation time must refuse instead of handing over another
    /// process's identity.
    #[test]
    fn process_identity_checked_is_bound_to_the_exact_process() {
        let me = std::process::id();
        let identity = process_identity_checked(me, None).expect("own token identity");
        assert_eq!(identity.name, token_identity(me).expect("own owner").name);
        assert!(!identity.name.is_empty());
        assert_eq!(identity.elevated, Some(is_elevated()));

        // The identity binding is exactly what a borrowed pid needs to fail.
        let stale = process_identity_checked(me, Some(1));
        assert!(stale.is_err(), "a mismatched creation time must refuse");
    }

    /// The NT AUTHORITY pseudo-domain is localized, so recognizing only the
    /// English spelling would leave "NT-AUTORITÄT\\SYSTEM" in a column that
    /// is 120 px wide on a German system.
    #[test]
    fn the_authority_pseudo_domain_is_recognized_in_every_spelling() {
        assert!(is_authority_domain("NT AUTHORITY"));
        assert!(is_authority_domain("NT-AUTORITÄT"));
        assert!(is_authority_domain("nt authority"));
        assert!(!is_authority_domain("CONTOSO"));
        assert!(!is_authority_domain("DESKTOP-1234"));
    }

    /// A dump that a debugger cannot read is not a dump. Full memory and the
    /// inaccessible-region tolerance are the two flags whose absence made the
    /// old `MiniDumpNormal` output useless, so both are pinned here.
    #[test]
    fn the_dump_flags_describe_a_debuggable_full_dump() {
        const WITH_DATA_SEGS: i32 = 0x0000_0001;
        const WITH_FULL_MEMORY: i32 = 0x0000_0002;
        const WITH_HANDLE_DATA: i32 = 0x0000_0004;
        const WITH_UNLOADED_MODULES: i32 = 0x0000_0020;
        const WITH_THREAD_INFO: i32 = 0x0000_1000;
        const IGNORE_INACCESSIBLE: i32 = 0x0002_0000;
        const WITH_TOKEN_INFO: i32 = 0x0004_0000;

        // Minimal dump: thread info and data segments, no full memory.
        assert_ne!(DUMP_TYPE_MINIMAL & WITH_DATA_SEGS, 0);
        assert_ne!(DUMP_TYPE_MINIMAL & WITH_UNLOADED_MODULES, 0);
        assert_ne!(DUMP_TYPE_MINIMAL & WITH_THREAD_INFO, 0);
        assert_ne!(DUMP_TYPE_MINIMAL & IGNORE_INACCESSIBLE, 0);
        assert_eq!(DUMP_TYPE_MINIMAL & WITH_FULL_MEMORY, 0);

        // Limited dump: full memory without handle data.
        assert_ne!(DUMP_TYPE_LIMITED & WITH_FULL_MEMORY, 0);
        assert_eq!(DUMP_TYPE_LIMITED & WITH_HANDLE_DATA, 0);
        assert_ne!(DUMP_TYPE_LIMITED & IGNORE_INACCESSIBLE, 0);

        // Normal dump: full memory, handles, threads, unloaded modules.
        assert_ne!(DUMP_TYPE_NORMAL & WITH_FULL_MEMORY, 0);
        assert_ne!(DUMP_TYPE_NORMAL & WITH_HANDLE_DATA, 0);
        assert_ne!(DUMP_TYPE_NORMAL & IGNORE_INACCESSIBLE, 0);

        // Full dump: full memory, handles, data segs, token info, all extended state.
        assert_ne!(DUMP_TYPE_FULL & WITH_FULL_MEMORY, 0);
        assert_ne!(DUMP_TYPE_FULL & WITH_HANDLE_DATA, 0);
        assert_ne!(DUMP_TYPE_FULL & WITH_TOKEN_INFO, 0);
        assert_ne!(DUMP_TYPE_FULL & IGNORE_INACCESSIBLE, 0);

        // The fallback deliberately drops full memory and nothing else that
        // a debugger needs to resolve a stack.
        assert_eq!(DUMP_TYPE_REDUCED & WITH_FULL_MEMORY, 0);
        assert_ne!(DUMP_TYPE_REDUCED & IGNORE_INACCESSIBLE, 0);
    }

    #[test]
    fn process_creation_identity_matches_exactly_and_without_overflow() {
        assert!(creation_matches(100, Some(100)));
        assert!(!creation_matches(100, Some(99)));
        assert!(!creation_matches(100, Some(101)));
        assert!(!creation_matches(i64::MIN, Some(i64::MAX)));
        assert!(!creation_matches(100, None));
    }

    fn spawn_dump_target() -> (std::process::Child, u32) {
        use std::io::BufRead;
        // Not through `cmd`: killing that would leave the ping behind, and its
        // open output pipe keeps `cargo test` waiting.
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn dump target child");
        let pid = child.id();
        if let Some(stdout) = child.stdout.as_mut() {
            let mut reader = std::io::BufReader::new(stdout);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
        }
        (child, pid)
    }

    #[test]
    fn create_dump_file_with_progress_tracks_bytes_written() {
        let (mut child, target_pid) = spawn_dump_target();
        let temp_dir = std::env::temp_dir();
        let dump_path = temp_dir.join(format!("test_dump_progress_{target_pid}.dmp"));
        let tracker = std::sync::Arc::new(tm_core::model::DumpProgressTracker::new());

        let res = create_dump_file_with_progress(
            target_pid,
            None,
            &dump_path,
            tm_core::model::DumpType::Minimal,
            Some(tracker.clone()),
        );

        let _ = child.kill();
        let _ = child.wait();

        let exists = dump_path.exists();
        let _ = std::fs::remove_file(&dump_path);

        assert!(res.is_ok(), "dump creation should succeed: {res:?}");
        assert!(exists, "dump file must exist after successful creation");
        assert!(
            tracker.bytes_written() > 0,
            "tracker must record bytes written"
        );
    }

    #[test]
    fn create_dump_file_with_progress_cancels_before_start() {
        let (mut child, target_pid) = spawn_dump_target();
        let temp_dir = std::env::temp_dir();
        let dump_path = temp_dir.join(format!("test_dump_cancel_pre_{target_pid}.dmp"));
        let tracker = std::sync::Arc::new(tm_core::model::DumpProgressTracker::new());
        tracker.request_cancel();

        let res = create_dump_file_with_progress(
            target_pid,
            None,
            &dump_path,
            tm_core::model::DumpType::Minimal,
            Some(tracker),
        );

        let _ = child.kill();
        let _ = child.wait();

        assert!(
            matches!(res, Err(TmError::Canceled)),
            "must report Canceled"
        );
        assert!(
            !dump_path.exists(),
            "canceled dump must not leave a file behind"
        );
    }

    #[test]
    fn live_kernel_dump_control_layout_and_flags() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<SysDbgLiveDumpControlV1>(), 64);

        let defaults = tm_core::model::LiveKernelDumpOptions::default();
        assert_eq!(
            live_kernel_dump_flags(defaults),
            (
                LIVEDUMP_FLAG_COMPRESS_PAGES | LIVEDUMP_FLAG_ABORT_IF_LOW_MEM,
                0
            )
        );

        // Non-essential hypervisor pages must remain clear while hypervisor
        // pages themselves are disabled.
        let non_essential_only = tm_core::model::LiveKernelDumpOptions {
            abort_if_memory_insufficient: false,
            capture_hypervisor_pages: false,
            include_non_essential_pages: true,
            capture_user_pages: true,
        };
        assert_eq!(
            live_kernel_dump_flags(non_essential_only),
            (
                LIVEDUMP_FLAG_COMPRESS_PAGES | LIVEDUMP_FLAG_INCLUDE_USER_PAGES,
                0
            )
        );

        let all = tm_core::model::LiveKernelDumpOptions {
            abort_if_memory_insufficient: true,
            capture_hypervisor_pages: true,
            include_non_essential_pages: true,
            capture_user_pages: true,
        };
        assert_eq!(
            live_kernel_dump_flags(all),
            (
                LIVEDUMP_FLAG_COMPRESS_PAGES
                    | LIVEDUMP_FLAG_INCLUDE_USER_PAGES
                    | LIVEDUMP_FLAG_ABORT_IF_LOW_MEM,
                LIVEDUMP_ADDPAGES_HYPERVISOR | LIVEDUMP_ADDPAGES_NON_ESSENTIAL_HYPERVISOR
            )
        );
    }

    #[test]
    fn live_kernel_dump_cancels_before_start() {
        let path =
            std::env::temp_dir().join(format!("tm-livedump-cancel-{}.dmp", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let tracker = std::sync::Arc::new(tm_core::model::DumpProgressTracker::new());
        tracker.request_cancel();
        let res = create_live_kernel_dump(
            &path,
            tm_core::model::LiveKernelDumpOptions::default(),
            Some(tracker),
        );
        assert!(matches!(res, Err(TmError::Canceled)));
        assert!(
            !path.exists(),
            "pre-cancelled live dump must not create a file"
        );
    }

    #[test]
    fn create_dump_file_with_progress_cancels_while_writing() {
        let (mut child, target_pid) = spawn_dump_target();
        let temp_dir = std::env::temp_dir();
        let dump_path = temp_dir.join(format!("test_dump_cancel_mid_{target_pid}.dmp"));
        let tracker = std::sync::Arc::new(tm_core::model::DumpProgressTracker::new());

        CANCEL_FROM_DUMP_CALLBACK.set(true);
        let res = create_dump_file_with_progress(
            target_pid,
            None,
            &dump_path,
            tm_core::model::DumpType::Full,
            Some(tracker),
        );
        CANCEL_FROM_DUMP_CALLBACK.set(false);

        let _ = child.kill();
        let _ = child.wait();

        let exists = dump_path.exists();
        let _ = std::fs::remove_file(&dump_path);

        assert!(
            matches!(res, Err(TmError::Canceled)),
            "must return Canceled when aborted: {res:?}"
        );
        assert!(!exists, "canceled dump must remove partial file");
    }

    /// The sampler caches per-PID attributes behind a multi-second TTL, so a
    /// control action must be able to punch a hole in it. Draining is
    /// destructive (each recorded PID is reported exactly once) and the
    /// empty case must stay allocation-free — it runs on every sample tick.
    #[test]
    fn changed_attrs_are_recorded_once_and_drained_exactly_once() {
        // A list of its own: parallel tests change processes and sample them.
        let changed = ChangedAttrs::new();
        assert!(changed.take().is_empty(), "starts clean");
        changed.note(4242);
        changed.note(4242);
        changed.note(99);
        let mut taken = changed.take();
        taken.sort_unstable();
        assert_eq!(taken, [99, 4242], "each pid recorded once");
        assert!(
            changed.take().is_empty(),
            "a drained invalidation must not repeat"
        );
    }

    /// Every class base priority must map back to its own class, the
    /// in-between values must resolve to the enclosing class (a foreground
    /// normal process commonly reports 9), and a missing value must stay
    /// Unknown rather than being reported as Idle.
    #[test]
    fn base_priority_maps_to_the_enclosing_priority_class() {
        use PriorityClass::*;
        for (base, expected) in [
            (0, Unknown),
            (-1, Unknown),
            (4, Low),
            (5, Low),
            (6, BelowNormal),
            (7, BelowNormal),
            (8, Normal),
            (9, Normal),
            (10, AboveNormal),
            (12, AboveNormal),
            (13, High),
            (23, High),
            (24, Realtime),
            (31, Realtime),
        ] {
            assert_eq!(
                priority_class_from_base(base),
                expected,
                "base priority {base}"
            );
        }
    }

    #[test]
    fn power_throttling_requires_control_and_enabled_state_bits() {
        let flag = 0x1;
        assert!(power_throttling_enabled(flag, flag, flag));
        assert!(!power_throttling_enabled(flag, 0, flag));
        assert!(!power_throttling_enabled(0, flag, flag));
    }

    #[test]
    fn command_line_of_own_process_is_the_exe_path() {
        // The test binary itself is always queryable. Argument retrieval is
        // covered by the spawned-child test; here only plausibility matters,
        // because the harness invokes the binary with varying arguments.
        let cmdline = command_line_of(std::process::id()).expect("own command line");
        assert!(
            cmdline.to_ascii_lowercase().contains("tm_platform"),
            "unexpected: {cmdline}"
        );
    }

    /// `open_file_location` builds `explorer.exe /select,"<path>"`; a value
    /// that reaches it from a registry Run entry must not be able to close the
    /// quote and append switches.
    #[test]
    fn open_file_location_rejects_quoted_paths() {
        assert!(open_file_location("").is_err());
        assert!(open_file_location(r#"C:\dir\evil\" /e,C:\Windows"#).is_err());
    }

    #[test]
    fn pe_is_wow64_detects_host_binary() {
        let exe = std::env::current_exe().expect("current exe");
        let is_wow64_pe = pe_is_wow64(&exe);
        assert_eq!(is_wow64_pe, Some(false));
        assert_eq!(is_wow64(0), Some(false));
        assert_eq!(is_wow64(4), Some(false));
    }

    /// Poll `probe` until it answers or the deadline passes.
    ///
    /// A fixed sleep would be a bet on how fast the kernel publishes a new
    /// process's parameters, and that bet loses on a loaded machine — which is
    /// the machine a task manager's tests run on.
    fn poll_for<T>(
        mut probe: impl FnMut() -> Option<T>,
        timeout: std::time::Duration,
    ) -> Option<T> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(value) = probe() {
                return Some(value);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn command_line_of_spawned_child_contains_arguments() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn child");
        let pid = child.id();
        let cmdline = poll_for(|| command_line_of(pid), std::time::Duration::from_secs(10))
            .expect("command line retrievable");
        assert!(
            cmdline.to_ascii_lowercase().contains("-n 30 127.0.0.1"),
            "unexpected: {cmdline}"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn command_line_of_invalid_pid_is_none() {
        // PID reuse makes a fixed "unused" pid impossible, but a pid this
        // large cannot exist and OpenProcess must fail cleanly.
        assert_eq!(command_line_of(u32::MAX - 8), None);
    }

    #[test]
    fn normalize_service_account_formats_common_identities() {
        assert_eq!(normalize_service_account("LocalSystem"), "SYSTEM");
        assert_eq!(normalize_service_account(r"NT AUTHORITY\SYSTEM"), "SYSTEM");
        assert_eq!(normalize_service_account(r".\LocalSystem"), "SYSTEM");
        assert_eq!(
            normalize_service_account(r"NT AUTHORITY\LocalService"),
            "LOCAL SERVICE"
        );
        assert_eq!(normalize_service_account("LocalService"), "LOCAL SERVICE");
        assert_eq!(
            normalize_service_account(r"NT AUTHORITY\NetworkService"),
            "NETWORK SERVICE"
        );
        assert_eq!(normalize_service_account(r".\Julian"), "Julian");
    }

    #[test]
    fn service_catalog_discovers_active_services() {
        let catalog = service_catalog();
        assert!(
            !catalog.paths_by_pid.is_empty(),
            "Windows always has active services"
        );
        assert!(
            !catalog.names_by_pid.is_empty(),
            "service hosts must be named for the Processes page"
        );
        assert!(
            catalog
                .names_by_pid
                .values()
                .flatten()
                .any(|name| !name.is_empty()),
            "service display names must not be empty"
        );
        // Accounts are what tell a NETWORK SERVICE host apart from SYSTEM
        // when the process token cannot be opened.
        assert!(
            !catalog.accounts_by_pid.is_empty(),
            "service accounts must be catalogued per PID"
        );
        assert!(
            !catalog.command_lines_by_pid.is_empty(),
            "service command lines must be catalogued per PID"
        );
        let svchost_entries: Vec<_> = catalog
            .command_lines_by_pid
            .iter()
            .filter(|(_, cmd)| cmd.to_ascii_lowercase().contains("svchost.exe"))
            .collect();
        assert!(
            !svchost_entries.is_empty(),
            "svchost command lines must be discovered from services"
        );

        let normalize_cmd = |cmd: &str| -> String {
            let s = cmd.trim();
            if let Some(rest) = s.strip_prefix('"')
                && let Some(end) = rest.find('"')
            {
                let exe = &rest[..end];
                let tail = rest[end + 1..].trim_start();
                return if tail.is_empty() {
                    exe.to_string()
                } else {
                    format!("{exe} {tail}")
                };
            }
            s.to_string()
        };

        // When queried through the process handle (e.g. in elevated test runs),
        // the kernel serves the live command line from the PEB. For per-user
        // service hosts (e.g. UdkUserSvc, cbdhsvc), the OS appends `-s <service>`
        // at launch time which SCM's static ImagePath does not contain. The
        // resolved command line therefore either matches the SCM catalog exactly
        // or extends it with additional runtime arguments.
        let mut verified = 0;
        for (svchost_pid, cmdline) in &svchost_entries {
            assert!(
                service_command_line_of(**svchost_pid).is_some(),
                "service command line must be retrievable from SCM catalog"
            );
            if let Some(resolved) = command_line_of(**svchost_pid) {
                let norm_cmd = normalize_cmd(cmdline).to_ascii_lowercase();
                let norm_res = normalize_cmd(&resolved).to_ascii_lowercase();
                let matches_exact = norm_res == norm_cmd;
                let matches_prefix = norm_res.starts_with(&format!("{norm_cmd} "))
                    || norm_cmd.starts_with(&format!("{norm_res} "));
                assert!(
                    matches_exact || matches_prefix,
                    "command line must match or extend configured service command line: {resolved:?} vs {cmdline:?}"
                );
                verified += 1;
            }
        }
        assert!(
            verified > 0,
            "at least one svchost command line must be verified"
        );
    }

    #[test]
    fn terminate_handle_on_already_exited_process_succeeds() {
        use std::os::windows::io::AsRawHandle;
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .spawn()
            .expect("spawn child");
        let _ = child.wait();
        let handle = HANDLE(child.as_raw_handle() as _);
        // Process is already exited. terminate_handle must succeed cleanly rather
        // than reporting an error.
        assert!(terminate_handle(handle).is_ok());
    }

    #[test]
    fn well_known_sid_and_machine_account_resolution() {
        assert_eq!(
            account_name_of_sid_string("S-1-5-18").as_deref(),
            Some("SYSTEM")
        );
        assert_eq!(
            account_name_of_sid_string("S-1-5-19").as_deref(),
            Some("LOCAL SERVICE")
        );
        assert_eq!(
            account_name_of_sid_string("S-1-5-20").as_deref(),
            Some("NETWORK SERVICE")
        );
        assert_eq!(
            account_name_of_sid_string("S-1-5-6").as_deref(),
            Some("SERVICE")
        );
        // A trailing `$` says "machine or managed account", not "SYSTEM".
        assert_eq!(well_known_sid_for_account("runnervmuzpk7$"), None);
        assert_eq!(well_known_sid_for_account("SYSTEM"), Some("S-1-5-18"));
    }

    #[test]
    fn resolve_parent_process_info_for_current_and_invalid_pids() {
        // PID 0 is Idle / no parent
        let idle = resolve_parent_process_info(0, None);
        assert_eq!(idle.pid, 0);
        assert!(!idle.alive);

        // Invalid PID
        let invalid = resolve_parent_process_info(u32::MAX - 8, None);
        assert_eq!(invalid.pid, u32::MAX - 8);
        assert!(!invalid.alive);
        assert!(invalid.name.is_none());

        // Own process is live: resolving own PID must succeed and find its binary name
        let own = resolve_parent_process_info(std::process::id(), None);
        assert_eq!(own.pid, std::process::id());
        assert!(own.alive);
        assert!(own.name.is_some());
        let name = own.name.unwrap();
        assert!(name.ends_with(".exe") || !name.is_empty());

        // A child older than the process that now holds its parent's PID: the
        // PID was recycled, so this process must not be named as the parent.
        let started = creation_epoch_of_pid(std::process::id()).expect("own creation time");
        let same_instant = resolve_parent_process_info(std::process::id(), Some(started));
        assert!(same_instant.alive);
        let recycled = resolve_parent_process_info(std::process::id(), Some(started - 1));
        assert_eq!(recycled.pid, std::process::id());
        assert!(!recycled.alive);
        assert!(recycled.name.is_none() && recycled.path.is_none());
    }

    /// Windows answers "success" when it sets High instead of Realtime.
    #[test]
    fn realtime_priority_is_set_or_reported_as_refused() {
        assert!(confirm_priority(PriorityClass::Realtime, PriorityClass::High).is_err());
        assert!(confirm_priority(PriorityClass::Realtime, PriorityClass::Realtime).is_ok());
        assert!(confirm_priority(PriorityClass::Realtime, PriorityClass::Unknown).is_ok());
        assert!(confirm_priority(PriorityClass::High, PriorityClass::High).is_ok());

        let mut child = std::process::Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn child");
        let result = set_priority_checked(child.id(), None, PriorityClass::Realtime);
        let actual = open_process(child.id(), th::PROCESS_QUERY_LIMITED_INFORMATION)
            .map(|h| map_priority(api::GetPriorityClass(h.raw())));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            result.is_ok(),
            actual.expect("child priority") == PriorityClass::Realtime,
            "{result:?}"
        );
    }

    /// Dropping the last guard must restore the privilege's own state, so one
    /// that was enabled before stays enabled.
    #[test]
    fn enabling_an_enabled_privilege_is_not_a_change() {
        if crate::in_agent_sandbox() {
            eprintln!("skipping: requires registry/token access denied by agent sandbox");
            return;
        }
        // Every token holds this one enabled.
        assert!(!security::set_own_privilege(
            "SeChangeNotifyPrivilege",
            true
        ));
        // Every token holds this one, normally disabled.
        let name = "SeIncreaseWorkingSetPrivilege";
        security::set_own_privilege(name, false);
        assert!(security::set_own_privilege(name, true));
        assert!(!security::set_own_privilege(name, true));
        security::set_own_privilege(name, false);
    }

    #[test]
    fn query_process_parent_info_for_own_process() {
        let handle = open_process(std::process::id(), th::PROCESS_QUERY_LIMITED_INFORMATION)
            .expect("open own process");
        let parent = query_process_parent_info(handle.raw());
        assert!(parent.is_some(), "own process must report parent info");
        let parent = parent.unwrap();
        assert!(parent.pid > 0);
        // The process that spawned this test runner (cargo/runner/shell) is alive
        if parent.alive {
            assert!(
                parent.name.is_some(),
                "live parent must report a binary name"
            );
        }
    }

    #[test]
    fn same_second_filetimes_do_not_match_as_same_process() {
        // Two processes started 1 ms (10_000 * 100ns) apart in the same Unix second.
        let ft_a = 133_500_000_000_000_000u64;
        let ft_b = ft_a + 10_000;
        let ts_a = super::filetime_to_epoch(ft_a).expect("valid filetime A");
        let ts_b = super::filetime_to_epoch(ft_b).expect("valid filetime B");
        assert!(ts_a >= tm_core::model::HIGH_RES_EPOCH_THRESHOLD);
        assert!(super::creation_matches(ts_a, Some(ts_a)));
        assert!(
            !super::creation_matches(ts_a, Some(ts_b)),
            "same-second 100-ns timestamps 1 ms apart must not match"
        );
    }

    #[test]
    fn pe_is_wow64_caches_disk_reads_and_misses() {
        let dir =
            std::env::temp_dir().join(format!("tm_pe_wow64_cache_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let exe = dir.join("probe_x64.exe");
        let mut bytes = vec![0u8; 0x80];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
        bytes[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        std::fs::write(&exe, &bytes).expect("write fake PE");

        assert_eq!(pe_is_wow64(&exe), Some(false));
        // Removing the file must still hit the in-memory cache rather than
        // reopening the image on disk every sampler tick.
        std::fs::remove_file(&exe).expect("remove fake PE");
        assert_eq!(pe_is_wow64(&exe), Some(false));

        let missing = dir.join("does_not_exist.exe");
        assert_eq!(pe_is_wow64(&missing), None);
        // Writing a valid PE afterwards still returns the cached miss for that path.
        std::fs::write(&missing, &bytes).expect("write late PE");
        assert_eq!(pe_is_wow64(&missing), None);
        let _ = std::fs::remove_file(&missing);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn service_config_ttl_staggers_across_services() {
        let ttls: std::collections::HashSet<std::time::Duration> = [
            "EventLog",
            "Dnscache",
            "Dhcp",
            "W32Time",
            "Spooler",
            "Winmgmt",
            "Schedule",
            "LanmanWorkstation",
        ]
        .into_iter()
        .map(staggered_service_config_ttl)
        .collect();
        assert!(
            ttls.len() > 1,
            "service config TTLs must stagger to avoid synchronized SCM storms"
        );
        for ttl in ttls {
            assert!(ttl >= SERVICE_CONFIG_TTL);
            assert!(ttl < SERVICE_CONFIG_TTL + std::time::Duration::from_secs(30));
        }
    }

    #[test]
    fn protected_level_predicate_identifies_all_ppl_levels() {
        assert!(!is_protected_level(None));
        assert!(!is_protected_level(Some(ProcessProtectionLevel::None)));
        assert!(is_protected_level(Some(
            ProcessProtectionLevel::AntimalwareLight
        )));
        assert!(is_protected_level(Some(
            ProcessProtectionLevel::WinTcbLight
        )));
        assert!(is_protected_level(Some(ProcessProtectionLevel::PplApp)));
        assert!(is_protected_level(Some(ProcessProtectionLevel::Unknown(
            99
        ))));
    }

    #[test]
    fn check_protected_process_reports_own_process_unprotected() {
        let me = std::process::id();
        assert!(!check_protected_process(me, None).unwrap());
        assert!(
            check_protected_process(me, Some(1)).is_err(),
            "mismatched creation time must fail closed before invasive ops"
        );
    }

    #[test]
    fn scoped_privilege_refcount_balances_overlapping_guards() {
        static TEST_PRIV_STATE: std::sync::Mutex<PrivilegeRefState> =
            std::sync::Mutex::new(PrivilegeRefState::new());

        let g1 = acquire_scoped_privilege(&TEST_PRIV_STATE, "SeDebugPrivilege");
        assert_eq!(TEST_PRIV_STATE.lock().unwrap().active, 1);
        let g2 = acquire_scoped_privilege(&TEST_PRIV_STATE, "SeDebugPrivilege");
        assert_eq!(TEST_PRIV_STATE.lock().unwrap().active, 2);
        drop(g2);
        assert_eq!(TEST_PRIV_STATE.lock().unwrap().active, 1);
        drop(g1);
        let state = TEST_PRIV_STATE.lock().unwrap();
        assert_eq!(state.active, 0);
        assert!(!state.enabled_by_us);
    }

    // ----------------------------------------------------- core type mapping

    /// A simulated hybrid topology: 4 P-core LPs (CPU sets 10..14, mask
    /// 0b1111) and 2 E-core LPs (CPU sets 20..22, mask 0b110000).
    fn simulated_groups() -> super::super::cpu_info::HybridCoreGroups {
        super::super::cpu_info::HybridCoreGroups {
            is_hybrid: true,
            p_core_count: 4,
            e_core_count: 2,
            p_core_mask: 0b1111,
            e_core_mask: 0b11_0000,
            p_core_cpu_sets: vec![10, 11, 12, 13],
            e_core_cpu_sets: vec![20, 21],
        }
    }

    #[test]
    fn core_type_classification_maps_cpu_sets_to_tiers() {
        let groups = simulated_groups();
        let some = Some(&groups);
        // No restriction at all: empty CPU sets plus the full affinity mask.
        assert_eq!(
            classify_core_type(&[], 0xFF, 0xFF, some),
            Some(CoreTypePreference::Both)
        );
        // The exact tier lists classify, in any order.
        assert_eq!(
            classify_core_type(&[13, 10, 12, 11], 0xFF, 0xFF, some),
            Some(CoreTypePreference::Performance)
        );
        assert_eq!(
            classify_core_type(&[21, 20], 0xFF, 0xFF, some),
            Some(CoreTypePreference::Efficiency)
        );
        // A custom CPU set list matches no tier and stays unclassifiable.
        assert_eq!(classify_core_type(&[10, 20], 0xFF, 0xFF, some), None);
        assert_eq!(classify_core_type(&[99], 0xFF, 0xFF, some), None);
        // The full P+E list is no tier either; get_core_type_preference_checked
        // detects ForceAll (full list + full mask + EcoQoS opt-out) before
        // this classification runs.
        assert_eq!(
            classify_core_type(&[10, 11, 12, 13, 20, 21], 0xFF, 0xFF, some),
            None
        );
    }

    #[test]
    fn core_type_classification_maps_the_affinity_fallback() {
        let groups = simulated_groups();
        let some = Some(&groups);
        // No CPU set defaults: the affinity mask decides.
        assert_eq!(
            classify_core_type(&[], 0b1111, 0xFF, some),
            Some(CoreTypePreference::Performance)
        );
        assert_eq!(
            classify_core_type(&[], 0b11_0000, 0xFF, some),
            Some(CoreTypePreference::Efficiency)
        );
        // A custom affinity mask is not a core type.
        assert_eq!(classify_core_type(&[], 0b101, 0xFF, some), None);
    }

    #[test]
    fn core_type_classification_without_topology_is_honest() {
        // No hybrid topology known: only a completely unrestricted process
        // classifies as Both; anything else stays unknown.
        assert_eq!(
            classify_core_type(&[], 0xFF, 0xFF, None),
            Some(CoreTypePreference::Both)
        );
        assert_eq!(classify_core_type(&[], 0b1, 0xFF, None), None);
        assert_eq!(classify_core_type(&[1, 2], 0xFF, 0xFF, None), None);
    }

    /// An incomplete tier mask must never classify: a partial match would
    /// claim a core type the process does not actually have.
    #[test]
    fn core_type_classification_refuses_incomplete_masks() {
        let mut groups = simulated_groups();
        // P-core LPs outside group 0: the mask no longer covers the tier.
        groups.p_core_count = 6;
        let some = Some(&groups);
        assert_eq!(classify_core_type(&[], 0b1111, 0xFF, some), None);
        // The E-core tier is still complete and classifies.
        assert_eq!(
            classify_core_type(&[], 0b11_0000, 0xFF, some),
            Some(CoreTypePreference::Efficiency)
        );
    }

    #[test]
    fn force_all_state_requires_the_full_combination() {
        let groups = simulated_groups();
        let some = Some(&groups);
        let flag = th::PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
        // Every P+E CPU set, in any order.
        let all_sets = [13, 10, 20, 11, 21, 12];
        // All CPU sets + full mask + EcoQoS opted out: ForceAll.
        assert!(is_force_all_state(&all_sets, 0xFF, 0xFF, some, flag, 0));
        // No EcoQoS opt-out: a custom full-list restriction, not ForceAll.
        assert!(!is_force_all_state(&all_sets, 0xFF, 0xFF, some, 0, 0));
        // EcoQoS still enabled.
        assert!(!is_force_all_state(&all_sets, 0xFF, 0xFF, some, flag, flag));
        // Affinity mask still restricted.
        assert!(!is_force_all_state(&all_sets, 0b1111, 0xFF, some, flag, 0));
        // Incomplete CPU set list (P-cores only).
        assert!(!is_force_all_state(
            &[10, 11, 12, 13],
            0xFF,
            0xFF,
            some,
            flag,
            0
        ));
        // No hybrid topology known.
        assert!(!is_force_all_state(&all_sets, 0xFF, 0xFF, None, flag, 0));
        // A topology without CPU Set IDs leaves no evidence to detect.
        let mut no_sets = simulated_groups();
        no_sets.p_core_cpu_sets.clear();
        no_sets.e_core_cpu_sets.clear();
        assert!(!is_force_all_state(
            &all_sets,
            0xFF,
            0xFF,
            Some(&no_sets),
            flag,
            0
        ));
    }
}
