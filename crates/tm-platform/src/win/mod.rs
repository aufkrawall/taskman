//! Windows backend.

pub mod authenticode;
pub mod autoruns;
mod autoruns_places;
pub mod autoruns_switch;
mod autostart;
mod broker_caller;
pub mod core_service;
mod cpu_info;
pub(crate) mod cpu_load;
mod disk_etw;
mod drivers;
mod etw;
mod explorer_restart;
mod file_etw;
mod gpu;
pub(crate) mod hotkey_hook;
pub mod icons;
mod image_path;
pub mod influence_probes;
/// Cross-process coordination between the instances of one session.
pub mod instance;
pub mod locale;
pub mod mapped_file;
pub mod memory_info;
mod module_etw;
mod net_etw;
mod net_info;
mod package;
mod storage_temp;

/// Test-only handles into the ETW network trace, so integration tests can
/// tell "no events" apart from "pruned away" without exposing the module.
#[doc(hidden)]
pub fn net_etw_test_start() -> Option<net_etw::NetworkUsage> {
    net_etw::NetworkUsage::start(net_etw::TraceRole::App)
}

/// Test-only handle into the ETW disk trace, so an integration test can prove
/// the payload offsets against real kernel events rather than only synthetic
/// ones.
#[doc(hidden)]
pub fn disk_etw_test_start() -> Option<disk_etw::DiskUsage> {
    disk_etw::DiskUsage::start(etw::TraceRole::App)
}

/// Test-only handle into the ETW per-file trace: which of its ordered attempts
/// actually started, or why none did.
///
/// The order is the design (a private system logger first, the global NT
/// Kernel Logger second, a refusal third), and only a live range can say which
/// of the three a given machine lands in. Returning the refusal
/// is what lets an elevated diagnostic report the third case instead of
/// silently passing.
#[doc(hidden)]
pub fn file_etw_test_start()
-> std::result::Result<(file_etw::FileEtw, &'static str), file_etw::FileTraceRefusal> {
    let trace = file_etw::FileEtw::try_start(etw::TraceRole::App)?;
    let session = trace.source().name;
    Ok((trace, session))
}

/// The per-file trace's sample, nameable from the integration tests.
#[doc(hidden)]
pub type FileIoSampleForTest = file_etw::FileIoSample;

/// This process's creation identity, as the per-file trace's callers verify
/// it: a sample bound to 0 could not name a handle from the handle table.
#[doc(hidden)]
pub fn own_start_epoch_for_test() -> i64 {
    process_ops::creation_epoch_from_handle(win32::api::GetCurrentProcess()).unwrap_or(0)
}

/// Another process's creation identity, as a broker request would carry it,
/// or 0 when it cannot be read.
#[doc(hidden)]
pub fn process_start_epoch_for_test(pid: u32) -> i64 {
    let Ok(handle) = process_ops::open_process_verified(
        pid,
        windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION,
        None,
    ) else {
        return 0;
    };
    process_ops::creation_epoch_from_handle(win32::RawWin32::raw(&handle)).unwrap_or(0)
}

/// The handle-table naming the per-file trace uses, for a live diagnostic.
#[doc(hidden)]
pub fn name_file_objects_for_test(pid: u32, start_epoch: i64) -> Vec<(u64, String)> {
    process_file_io::name_file_objects(pid, start_epoch, None)
}

#[doc(hidden)]
pub fn live_pids_for_test() -> std::collections::HashSet<u32> {
    core_service::live_pids_for_test()
}

/// Stop every ETW session this process owns. Panic cleanup and the normal GUI
/// and service shutdown paths call this because ETW sessions are kernel
/// objects and process termination does not run static destructors.
#[doc(hidden)]
pub fn stop_live_etw_sessions() {
    etw::stop_live_sessions();
}

#[doc(hidden)]
pub fn module_etw_test_running() -> bool {
    module_etw::trace_is_running()
}
mod perfcounters;
/// Keeps the window off the compositor until it holds a real frame — see
/// `present_gate`.
pub mod present_gate;
mod process_connections;
pub(crate) mod process_file_io;
pub mod process_influences;
mod process_ops;
mod process_threads;
mod profile_etw;
pub use process_ops::{
    ProcessMachineType, ProcessParentInfo, ProcessProtectionLevel, ProcessSecurityInfo,
    acquire_debug_privilege, command_line_of, resolve_parent_process_info,
};
mod sampler;
mod scheduled_tasks;
mod services;
mod startup;
pub use startup::command_target as startup_command_target;
pub mod taskbar_monitor;
mod taskmgr_replacement;
/// Sub-pixel (ClearType) text-rendering parameters and their validity gates.
pub mod text_rendering;
mod threads_map;
pub mod titlebar;
pub(crate) mod users;
mod version;
/// The reviewed boundary to Win32: safe wrappers and owned handles.
pub mod win32;
/// Native caption appearance (DWM attributes) — see `window_chrome`.
pub mod window_chrome;
mod windows_enum;

use crate::actions::*;
use tm_core::engine::SystemCollector;
use tm_core::error::Result;
use tm_core::model::*;
use tm_core::settings::CoreTypePreference;

/// Whether an own registration names an executable that is no longer there.
/// The hotkey then opens nothing at all, because Windows cannot launch the
/// debugger command it was told to run in place of taskmgr.exe.
pub fn replacement_target_missing(value: &str) -> bool {
    taskmgr_replacement::target_missing(value)
}

pub fn last_bios_time_ms() -> Option<u64> {
    win32::registry::dword(
        win32::registry::LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Power",
        "FwPOSTTime",
    )
    .filter(|milliseconds| *milliseconds != 0)
    .map(u64::from)
}

pub fn display_refresh_hz() -> Option<f32> {
    let frequency = win32::api::current_display_settings(None)?.dmDisplayFrequency;
    (frequency >= 20).then_some(frequency as f32)
}

/// The argument the IFEO registration puts on the command line, so a launch
/// through the Windows Task Manager hotkey can be told apart from any other.
pub use taskmgr_replacement::OWNER_MARKER as REPLACEMENT_LAUNCH_ARG;

/// Entry point used only by the short-lived elevated helper process.
pub fn set_task_manager_replacement_direct(enabled: bool) -> Result<()> {
    taskmgr_replacement::set_direct(enabled)
}

/// Elevated full-uninstall cleanup; service-only removal keeps replacement.
pub fn remove_task_manager_replacement_for_deleted_exe(exe: &std::path::Path) -> Result<bool> {
    taskmgr_replacement::remove_for_deleted_exe(exe)
}

/// Uninstall cleanup of the per-user registry values that name `exe`, in the
/// hive of the user `sid`. Returns how many were removed.
pub fn remove_user_registration_for_deleted_exe(sid: &str, exe: &std::path::Path) -> Result<usize> {
    autostart::remove_for_deleted_exe(sid, exe)
}

/// Entry point used only by the short-lived elevated helper that opens the
/// built-in Task Manager while preserving TaskMan's IFEO replacement.
pub fn launch_native_task_manager_direct() -> Result<()> {
    taskmgr_replacement::launch_native_task_manager_direct()
}

pub(crate) fn task_manager_replacement_state_for(
    exe: &std::path::Path,
) -> TaskManagerReplacementState {
    match taskmgr_replacement::state_for_exe(exe) {
        taskmgr_replacement::State::Disabled => TaskManagerReplacementState::Disabled,
        taskmgr_replacement::State::Enabled => TaskManagerReplacementState::Enabled,
        taskmgr_replacement::State::Stale(value) => TaskManagerReplacementState::Stale(value),
        taskmgr_replacement::State::Conflict(value) => TaskManagerReplacementState::Conflict(value),
    }
}

pub(crate) fn set_task_manager_replacement_direct_for(
    enabled: bool,
    exe: &std::path::Path,
) -> Result<()> {
    taskmgr_replacement::set_direct_for_exe(enabled, exe)
}

/// Whether THIS process runs with an elevated (admin) token.
pub fn is_elevated() -> bool {
    process_ops::is_elevated()
}

/// Current-process elevation, or `None` when the token query failed.
pub fn elevation_status() -> Option<bool> {
    process_ops::elevation_status()
}

/// Lazily inspect one live process's Windows protection and mitigation state.
pub fn process_security_info(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<ProcessSecurityInfo> {
    process_ops::process_security_info(pid, expected_start_epoch_s)
}

/// Return the PID that owns the current session's shell window, if any.
pub fn shell_window_owner_pid() -> Option<u32> {
    explorer_restart::shell_window_owner_pid()
}

/// Restart one exact Windows Explorer shell generation in the interactive
/// user's session. This deliberately never crosses the LocalSystem broker.
pub fn restart_explorer(pid: u32, expected_start_epoch_s: Option<i64>) -> Result<()> {
    explorer_restart::restart(pid, expected_start_epoch_s)
}

/// Keep the UI/service control plane responsive when ordinary workloads
/// saturate the machine. Above-normal is intentional: HIGH/REALTIME can starve
/// input and disk-flush threads and would make a Task Manager replacement less
/// reliable rather than more reliable.
///
/// We also explicitly opt the process and its control/sampling/taskbar threads
/// out of Windows 11 Power Throttling (EcoQoS): Windows throttles tray and
/// background-hosted utilities even when they run in `ABOVE_NORMAL_PRIORITY_CLASS`,
/// which starves the UI and taskbar monitor under heavy memory/CPU saturation.
///
/// When NO surface (neither main window nor taskbar monitor) is visible, the
/// sampling thread lowers its own CPU priority to `THREAD_PRIORITY_LOWEST`
/// (base priority 8, equal to ordinary `NORMAL_PRIORITY_CLASS` workloads)
/// instead of using `THREAD_MODE_BACKGROUND_BEGIN`: background mode forces
/// `MEMORY_PRIORITY_VERY_LOW`, which causes Windows to aggressively evict the
/// sampler's pages under RAM testers and traps an in-flight tick on restore.
pub fn prioritize_control_plane() {
    use crate::win::win32::api::{GetCurrentProcess, SetPriorityClass};
    use windows::Win32::System::Threading::ABOVE_NORMAL_PRIORITY_CLASS;
    if let Err(error) = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) {
        tracing::debug!(%error, "could not raise TaskMan process priority");
    }
    opt_out_of_process_power_throttling();
    prioritize_current_thread();
}

/// Make the service refuse to follow links that somebody other than an
/// administrator created, wherever it opens a path. Windows versions without
/// this setting are left as they are.
pub fn distrust_user_links() {
    use windows::Win32::System::SystemServices::PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY;
    use windows::Win32::System::Threading::{
        ProcessRedirectionTrustPolicy, SetProcessMitigationPolicy,
    };
    let mut policy = PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY::default();
    // Bit 0 is `EnforceRedirectionTrust`.
    policy.Anonymous.Flags = 1;
    // SAFETY: the pointer and the size describe `policy`, which is only read.
    let result = unsafe {
        SetProcessMitigationPolicy(
            ProcessRedirectionTrustPolicy,
            (&raw const policy).cast(),
            size_of_val(&policy),
        )
    };
    if let Err(error) = result {
        tracing::warn!(%error, "links created by ordinary users are still followed");
    }
}

/// Disable Windows 11 EcoQoS / execution-speed power throttling for the
/// current process so background/tray hosting never pins TaskMan to E-cores or
/// throttled clock states under heavy system load.
fn opt_out_of_process_power_throttling() {
    use crate::win::win32::api::GetCurrentProcess;
    use windows::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    if let Err(error) =
        win32::info::set_process_information(GetCurrentProcess(), ProcessPowerThrottling, &state)
    {
        tracing::debug!(%error, "could not disable process power throttling");
    }
}

/// Set Windows 11 thread-level EcoQoS / execution-speed power throttling on
/// `thread`. `enable == false` explicitly opts the thread out of EcoQoS.
fn set_thread_power_throttling(thread: windows::Win32::Foundation::HANDLE, enable: bool) {
    use windows::Win32::System::Threading::{
        THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
    };
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable {
            THREAD_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    let _ = win32::info::set_thread_information(thread, ThreadPowerThrottling, &state);
}

/// Raise the calling thread to `THREAD_PRIORITY_ABOVE_NORMAL` and opt it out
/// of Windows 11 EcoQoS. Used for the UI thread, sampling engine thread,
/// taskbar monitor thread, and core-service broker workers.
pub(crate) fn prioritize_current_thread() {
    use crate::win::win32::api::{GetCurrentThread, SetThreadPriority};
    use windows::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL;
    let thread = GetCurrentThread();
    if let Err(error) = SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL) {
        tracing::debug!(%error, "could not raise TaskMan control-thread priority");
    }
    set_thread_power_throttling(thread, false);
}

/// Keep background ETW consumer and maintenance threads at normal OS priority
/// (base priority 8 inside an `ABOVE_NORMAL_PRIORITY_CLASS` process) rather
/// than inheriting the control plane's elevated priority.
///
/// Deliberately uses `THREAD_PRIORITY_LOWEST` instead of
/// `THREAD_MODE_BACKGROUND_BEGIN`: background mode lowers memory priority to
/// `MEMORY_PRIORITY_VERY_LOW` and evicts pages under memory pressure, whereas
/// base priority 8 simply ensures background telemetry never preempts normal
/// boot, update, or desktop threads on low-core-count CPUs.
pub(crate) fn set_background_telemetry_thread_priority() {
    use crate::win::win32::api::{GetCurrentThread, SetThreadPriority};
    use windows::Win32::System::Threading::THREAD_PRIORITY_LOWEST;
    let thread = GetCurrentThread();
    if let Err(error) = SetThreadPriority(thread, THREAD_PRIORITY_LOWEST) {
        tracing::debug!(%error, "could not lower background telemetry thread priority");
    }
}

/// Spawn a new elevated instance of the current exe (runas verb → UAC
/// consent), passing `args` through, and return once it is spawning.
/// Backs the "always start elevated" setting at startup; the interactive
/// settings-dialog restart uses the no-args `relaunch_elevated` action
/// instead.
/// Quote one argument per the MSVCRT/CommandLineToArgvW rules. The elevated
/// relaunch crosses a privilege boundary (the UAC-approved process parses
/// this command line itself), so the quoting must be correct by
/// construction: embedded quotes must not be able to terminate an argument
/// and splice in extra ones, and trailing backslashes must not escape the
/// closing quote. Arguments without spaces, tabs or quotes pass through
/// unchanged, so plain flags look exactly as before.
fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 3);
    out.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                out.push('\\');
            }
            '"' => {
                // Every pending backslash now precedes a quote and must be
                // doubled; the quote itself becomes an escaped literal.
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push_str("\\\"");
            }
            _ => {
                backslashes = 0;
                out.push(c);
            }
        }
    }
    // Backslashes directly before the closing quote double up too.
    for _ in 0..backslashes {
        out.push('\\');
    }
    out.push('"');
    out
}

pub fn relaunch_elevated_with_args(args: &[String]) -> Result<()> {
    let exe = std::env::current_exe()
        .map_err(|e| tm_core::TmError::platform("current_exe", e.to_string()))?;
    let mut cmdline = format!("\"{}\"", exe.to_string_lossy());
    for a in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_win_arg(a));
    }
    process_ops::run_new_task(&cmdline, true)
}

pub struct WinCollector {
    inner: sampler::Sampler,
    thread_registered: bool,
}

impl Drop for WinCollector {
    fn drop(&mut self) {
        if self.thread_registered {
            clear_sampler_thread_handle();
        }
    }
}

impl SystemCollector for WinCollector {
    fn sample(&mut self, now: std::time::Instant) -> Result<Snapshot> {
        if !self.thread_registered {
            register_sampler_thread_handle();
            self.thread_registered = true;
            if !SAMPLER_IN_BACKGROUND.load(std::sync::atomic::Ordering::Acquire) {
                prioritize_current_thread();
            }
        }
        self.inner.sample(now)
    }

    fn backend_name(&self) -> &'static str {
        "windows/sysinfo+pdh+nt-cpu"
    }

    fn set_demand(&mut self, demand: tm_core::demand::TelemetryDemand) {
        self.inner.set_demand(demand);
    }

    fn set_background(&mut self, background: bool) {
        if !self.thread_registered {
            register_sampler_thread_handle();
            self.thread_registered = true;
        }
        set_sampler_background(background);
    }
}

/// Whether the sampling thread is currently lowered for hidden-surface mode.
static SAMPLER_IN_BACKGROUND: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Duplicated `THREAD_SET_LIMITED_INFORMATION` handle of the live sampling
/// engine thread, allowing the UI thread to restore the engine's priority
/// immediately on window/taskbar reveal even while a sampling tick is in flight.
static SAMPLER_THREAD_HANDLE: std::sync::Mutex<Option<win32::OwnedHandle>> =
    std::sync::Mutex::new(None);

fn register_sampler_thread_handle() {
    use crate::win::win32::api::{GetCurrentProcess, GetCurrentThread};
    use windows::Win32::System::Threading::THREAD_SET_LIMITED_INFORMATION;

    if let Ok(thread) = win32::handle::duplicate_here(
        GetCurrentProcess(),
        GetCurrentThread(),
        THREAD_SET_LIMITED_INFORMATION.0,
        Default::default(),
    ) {
        *tm_core::sync::lock(&SAMPLER_THREAD_HANDLE) = Some(thread);
    }
}

fn clear_sampler_thread_handle() {
    *tm_core::sync::lock(&SAMPLER_THREAD_HANDLE) = None;
}

fn apply_sampler_priority(thread: windows::Win32::Foundation::HANDLE, background: bool) {
    use crate::win::win32::api::SetThreadPriority;
    use windows::Win32::System::Threading::{THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_LOWEST};
    // Avoid `THREAD_MODE_BACKGROUND_BEGIN`: it drops the thread to
    // `MEMORY_PRIORITY_VERY_LOW` and `IoPriorityVeryLow`, which causes Windows
    // to evict the sampler's pages under heavy RAM testing and can trap an
    // in-flight tick until the workload exits. `THREAD_PRIORITY_LOWEST` in
    // `ABOVE_NORMAL_PRIORITY_CLASS` has base priority 8 (equal to ordinary
    // normal-priority workloads) while keeping normal memory priority.
    let priority = if background {
        THREAD_PRIORITY_LOWEST
    } else {
        THREAD_PRIORITY_ABOVE_NORMAL
    };
    if let Err(error) = SetThreadPriority(thread, priority) {
        tracing::debug!(%error, background, "sampler thread priority change refused");
    }
    set_thread_power_throttling(thread, background);
}

/// Immediately restore the sampling thread's active priority from the UI
/// thread without waiting for an in-flight `sample()` tick to return.
pub fn wake_sampler_priority() {
    use std::sync::atomic::Ordering;

    SAMPLER_IN_BACKGROUND.store(false, Ordering::Release);
    if let Some(thread) = &*tm_core::sync::lock(&SAMPLER_THREAD_HANDLE) {
        apply_sampler_priority(win32::RawWin32::raw(thread), false);
    }
}

/// Lower or raise the sampling thread's scheduling priority on the engine thread.
fn set_sampler_background(background: bool) {
    use crate::win::win32::api::GetCurrentThread;
    use std::sync::atomic::Ordering;

    let prev = SAMPLER_IN_BACKGROUND.swap(background, Ordering::AcqRel);
    apply_sampler_priority(GetCurrentThread(), background);
    if prev != background {
        tracing::debug!(background, "sampler thread background mode");
    }
}

#[derive(Default)]
pub struct WinActions;

/// Prefer the loader's direct module snapshot; when a protected process
/// refuses it, use the privileged kernel image rundown. The original access
/// error is returned until that rundown has a complete snapshot, never an
/// empty module list.
fn list_process_modules_with_fallback(
    role: etw::TraceRole,
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<Vec<ProcessModule>> {
    let original = process_ops::list_process_modules(pid, expected_start_epoch_s);
    match original {
        Ok(modules) => Ok(modules),
        Err(original_error) => {
            let Some(start_epoch_s) = expected_start_epoch_s.filter(|value| *value > 0) else {
                return Err(original_error);
            };
            match module_etw::protected_process_modules(role, pid, start_epoch_s) {
                Ok(module_etw::ModuleRundown::Ready(modules)) => Ok(modules),
                Ok(module_etw::ModuleRundown::Pending) => Err(tm_core::TmError::platform(
                    "process modules",
                    "direct access is protected; collecting a privileged loader rundown",
                )),
                Ok(module_etw::ModuleRundown::Unavailable) => Err(original_error),
                Err(identity_error) => Err(identity_error),
            }
        }
    }
}

impl PlatformActions for WinActions {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            services_list: true,
            services_control: true,
            open_services_app: true,
            startup_toggle: true,
            end_process_tree: true,
            users_sessions: true,
            user_disconnect: true,
            manage_user_accounts: true,
            end_process: true,
            // TerminateProcess has no graceful phase to skip.
            force_kill: false,
            switch_to_window: true,
            suspend_resume: true,
            set_priority: true,
            set_affinity: true,
            set_core_type: true,
            efficiency_mode: true,
            run_new_task: true,
            run_elevated: true,
            per_process_network: false,
            process_modules: true,
            process_threads: true,
            process_connections: true,
            process_file_io: true,
            code_samples: true,
            unload_module: true,
            start_with_system: true,
            elevation_status: true,
            relaunch_elevated: true,
            start_elevated: true,
        }
    }

    fn list_services(&self) -> Result<Vec<ServiceInfo>> {
        services::list_services()
    }
    fn control_service(&self, name: &str, action: ServiceAction) -> Result<()> {
        services::control_service(name, action)
    }
    fn open_services_app(&self) -> Result<()> {
        self.run_new_task("services.msc", false)
    }
    fn list_startup(&self) -> Result<Vec<StartupItem>> {
        Ok(startup::list_startup())
    }
    fn list_autoruns(
        &self,
        preview: &mut dyn FnMut(Vec<AutorunEntry>),
    ) -> Result<Vec<AutorunEntry>> {
        let tasks = scheduled_tasks::list().unwrap_or_else(|error| {
            tracing::warn!(%error, "the scheduled tasks cannot be listed");
            Vec::new()
        });
        Ok(autoruns::list_autoruns(&tasks, preview))
    }
    fn set_autorun_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        autoruns_switch::set_enabled(id, enabled)
    }
    fn delete_autorun(&self, id: &str) -> Result<()> {
        autoruns_switch::delete(id)
    }
    fn jump_to_autorun_entry(&self, id: &str, location: &str) -> Result<()> {
        autoruns_switch::jump_to_entry(id, location)
    }
    fn set_startup_enabled(&self, item_id: &str, location: &str, enabled: bool) -> Result<()> {
        startup::set_startup_enabled(item_id, location, enabled)
    }
    fn list_user_sessions(&self) -> Result<Vec<UserSession>> {
        users::list_sessions()
    }
    fn control_user_session(&self, session_id: u32, action: UserSessionAction) -> Result<()> {
        users::control_session(session_id, action)
    }
    fn manage_user_accounts(&self) -> Result<()> {
        self.run_new_task("ms-settings:otherusers", false)
    }
    fn kill_process(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        tree: bool,
    ) -> Result<()> {
        process_ops::kill_process(pid, expected_start_epoch_s, tree)
    }
    fn switch_to_window(&self, pid: u32, handle: u64) -> Result<()> {
        windows_enum::switch_to_window(pid, handle)
    }
    fn kill_single(&self, pid: u32) -> Result<()> {
        process_ops::kill_single(pid)
    }
    fn suspend_process(&self, pid: u32, suspend: bool) -> Result<()> {
        process_ops::suspend_process(pid, suspend)
    }
    fn suspend_process_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        suspend: bool,
    ) -> Result<()> {
        process_ops::suspend_process_checked(pid, expected_start_epoch_s, suspend)
    }
    fn set_priority(&self, pid: u32, priority: PriorityClass) -> Result<()> {
        process_ops::set_priority(pid, priority)
    }
    fn set_priority_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        priority: PriorityClass,
    ) -> Result<()> {
        process_ops::set_priority_checked(pid, expected_start_epoch_s, priority)
    }
    fn get_affinity_mask(&self, pid: u32) -> Result<u64> {
        process_ops::get_affinity(pid)
    }
    fn get_affinity_mask_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<u64> {
        process_ops::get_affinity_checked(pid, expected_start_epoch_s)
    }
    fn system_affinity_mask(&self) -> Result<u64> {
        process_ops::system_affinity()
    }
    fn set_affinity_mask(&self, pid: u32, mask: u64) -> Result<()> {
        process_ops::set_affinity(pid, mask)
    }
    fn set_affinity_mask_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        mask: u64,
    ) -> Result<()> {
        process_ops::set_affinity_checked(pid, expected_start_epoch_s, mask)
    }
    fn set_core_type(&self, pid: u32, preference: CoreTypePreference) -> Result<()> {
        process_ops::set_core_type_preference(pid, preference)
    }
    fn set_core_type_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        preference: CoreTypePreference,
    ) -> Result<()> {
        process_ops::set_core_type_preference_checked(pid, expected_start_epoch_s, preference)
    }
    fn get_core_type(&self, pid: u32) -> Result<Option<CoreTypePreference>> {
        process_ops::get_core_type_preference(pid)
    }
    fn get_core_type_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<Option<CoreTypePreference>> {
        process_ops::get_core_type_preference_checked(pid, expected_start_epoch_s)
    }
    fn set_efficiency_mode(&self, pid: u32, on: bool) -> Result<()> {
        process_ops::set_efficiency_mode(pid, on)
    }
    fn set_efficiency_mode_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        on: bool,
    ) -> Result<()> {
        process_ops::set_efficiency_mode_checked(pid, expected_start_epoch_s, on)
    }
    fn set_uac_virtualization_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        enabled: bool,
    ) -> Result<()> {
        process_ops::set_uac_virtualization_checked(pid, expected_start_epoch_s, enabled)
    }
    fn process_security_info_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<ProcessSecurityInfo> {
        process_ops::process_security_info(pid, expected_start_epoch_s)
    }
    fn process_influence(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        probe: influence_probes::InfluenceProbe,
    ) -> Result<influence_probes::InfluenceAnswer> {
        influence_probes::run_probe(etw::TraceRole::App, pid, expected_start_epoch_s, probe)
    }
    fn list_process_modules(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<Vec<ProcessModule>> {
        list_process_modules_with_fallback(etw::TraceRole::App, pid, expected_start_epoch_s)
    }
    fn process_module_code_samples(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<Option<ProcessModuleCodeWindow>> {
        let Some(start_epoch_s) = expected_start_epoch_s.filter(|value| *value > 0) else {
            return Err(tm_core::TmError::platform(
                "module code samples",
                "a valid sampled process creation time is required",
            ));
        };
        let modules =
            list_process_modules_with_fallback(etw::TraceRole::App, pid, Some(start_epoch_s))?;
        profile_etw::sample_process_module_code(etw::TraceRole::App, pid, start_epoch_s, &modules)
    }
    fn list_process_threads(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<ProcessThreads> {
        process_threads::list_process_threads(pid, expected_start_epoch_s)
    }
    fn list_process_connections(&self, pid: u32) -> Result<Vec<ProcessConnection>> {
        process_connections::list_process_connections(pid)
    }
    fn list_process_file_io(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<crate::actions::ProcessFileIoSnapshot> {
        let mut snapshot = process_file_io::list_process_file_io(pid, expected_start_epoch_s)?;
        // A request that did not get a served answer — no service installed, or
        // the broker unavailable — has the GUI host the per-file trace itself,
        // which an elevated token allows; the broker path attaches its own
        // session's sample the same way. An explicit broker rejection never
        // reaches this fallback: it would make the service declining into a
        // second machine-wide session started on our own token. Without a
        // verified identity there is nothing to bind the counters to, and
        // without elevation no session can start, so every row keeps saying
        // unavailable rather than zero.
        if let Some(start_epoch_s) = expected_start_epoch_s.filter(|value| *value > 0) {
            core_service::attach_app_file_io(&mut snapshot, pid, start_epoch_s);
        }
        Ok(snapshot)
    }
    fn unload_process_module(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        base_address: u64,
        expected_path: &str,
    ) -> Result<ModuleUnloadOutcome> {
        process_ops::unload_process_module(pid, expected_start_epoch_s, base_address, expected_path)
    }
    fn is_elevated(&self) -> bool {
        process_ops::is_elevated()
    }
    fn sync_file_io_tracking(&self, mode: tm_core::settings::FileIoTrackingMode) {
        core_service::sync_app_file_io_tracking(mode);
    }
    fn release_file_io_tracking_lease(&self) {
        core_service::release_app_file_io_tracking_lease();
    }
    fn elevation_status(&self) -> Option<bool> {
        process_ops::elevation_status()
    }
    fn run_new_task(&self, command_line: &str, elevate: bool) -> Result<()> {
        process_ops::run_new_task(command_line, elevate)
    }
    fn run_new_task_probe(&self, command_line: &str, elevate: bool) -> Result<()> {
        process_ops::run_new_task_probe(command_line, elevate)
    }
    fn relaunch_elevated(&self) -> Result<()> {
        process_ops::relaunch_elevated()
    }

    fn launch_native_task_manager(&self) -> Result<()> {
        taskmgr_replacement::launch_native_task_manager()
    }

    fn task_manager_replacement_state(&self) -> TaskManagerReplacementState {
        let Ok(exe) = std::env::current_exe() else {
            return TaskManagerReplacementState::Disabled;
        };
        task_manager_replacement_state_for(&exe)
    }

    fn set_task_manager_replacement(&self, enabled: bool) -> Result<()> {
        // HKLM writes need elevation. Keep the main GUI unelevated and launch
        // a short-lived helper through the existing ShellExecute("runas") path.
        if process_ops::is_elevated() {
            return taskmgr_replacement::set_direct(enabled);
        }
        let exe = std::env::current_exe()
            .map_err(|e| tm_core::TmError::platform("current_exe", e.to_string()))?;
        if enabled {
            // The helper would refuse too, but only after a UAC prompt, and
            // where nobody sees it.
            taskmgr_replacement::require_installed_copy(&exe)?;
        }
        let action = if enabled { "enable" } else { "disable" };
        process_ops::run_new_task(
            &format!(
                "\"{}\" --taskmgr-integration={action}",
                exe.to_string_lossy()
            ),
            true,
        )
    }

    fn repair_task_manager_replacement(&self) -> Result<bool> {
        // Without the service there is no unprompted path to HKLM, and a UAC
        // prompt nobody asked for is worse than a reported fault.
        if !process_ops::is_elevated() {
            return Ok(false);
        }
        let exe = std::env::current_exe()
            .map_err(|e| tm_core::TmError::platform("current_exe", e.to_string()))?;
        if taskmgr_replacement::require_installed_copy(&exe).is_err() {
            return Ok(false);
        }
        taskmgr_replacement::set_direct_for_exe(true, &exe)?;
        Ok(true)
    }

    fn set_start_with_system(&self, enabled: bool, start_minimized: bool) -> Result<()> {
        autostart::set_enabled(enabled, start_minimized)
    }

    fn create_dump_file(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        path: &std::path::Path,
        dump_type: tm_core::model::DumpType,
    ) -> Result<()> {
        process_ops::create_dump_file(pid, expected_start_epoch_s, path, dump_type)
    }
    fn create_dump_file_with_progress(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        path: &std::path::Path,
        dump_type: tm_core::model::DumpType,
        progress: Option<std::sync::Arc<tm_core::model::DumpProgressTracker>>,
    ) -> Result<()> {
        process_ops::create_dump_file_with_progress(
            pid,
            expected_start_epoch_s,
            path,
            dump_type,
            progress,
        )
    }
    fn create_live_kernel_dump(
        &self,
        path: &std::path::Path,
        options: tm_core::model::LiveKernelDumpOptions,
        progress: Option<std::sync::Arc<tm_core::model::DumpProgressTracker>>,
    ) -> Result<()> {
        process_ops::create_live_kernel_dump(path, options, progress)
    }
    fn open_file_location(&self, path: &str) -> Result<()> {
        process_ops::open_file_location(path)
    }
    fn open_properties(&self, path: &str) -> Result<()> {
        process_ops::open_properties(path)
    }
    fn open_url(&self, url: &str) -> Result<()> {
        process_ops::open_url(url)
    }
    fn last_bios_time_ms(&self) -> Option<u64> {
        last_bios_time_ms()
    }
    fn process_icon_rgba(&self, exe_path: &str) -> Option<(u32, u32, Vec<u8>)> {
        // A packaged app's logo (`ProcessEntry::package_logo`) is a PNG file
        // and is shown as itself; through the shell it would be the PNG
        // file type's icon.
        let path = std::path::Path::new(exe_path.trim());
        if path.is_absolute()
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
        {
            return crate::xdg_icons::decode_png_rgba(path);
        }
        icons::extract_icon_rgba(exe_path).map(|ic| (ic.width, ic.height, ic.rgba))
    }
    fn default_app_icon_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        icons::default_app_icon_rgba().map(|ic| (ic.width, ic.height, ic.rgba))
    }

    fn supports_kernel_drivers(&self) -> bool {
        true
    }
    fn list_kernel_drivers(&self) -> Result<crate::actions::KernelDriverList> {
        drivers::list_kernel_drivers()
    }

    fn backend_name(&self) -> &'static str {
        "win32"
    }
}

pub fn create_collector() -> WinCollector {
    WinCollector {
        inner: sampler::Sampler::new(),
        thread_registered: false,
    }
}

pub fn create_actions() -> core_service::BrokeredActions {
    core_service::BrokeredActions::default()
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn capabilities_match_windows_native_surfaces() {
        let capabilities = WinActions.capabilities();
        assert!(capabilities.open_services_app);
        assert!(capabilities.manage_user_accounts);
        assert!(capabilities.start_with_system);
        assert!(capabilities.elevation_status);
        assert!(capabilities.relaunch_elevated);
        assert!(capabilities.start_elevated);
        assert!(capabilities.supports_elevated_run());
        assert!(capabilities.end_process_tree);
        // The sampled-profile ETW surface is Windows-only.
        assert!(capabilities.code_samples);
    }

    /// Parse with the OS ground truth (CommandLineToArgvW — the same rules
    /// the elevated relaunch's target uses). The returned argv buffer is
    /// intentionally leaked: test-only, the process exits right after.
    fn parse_args(line: &str) -> Vec<String> {
        use windows::core::PCWSTR;
        let wide: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let mut argc = 0i32;
        // SAFETY: the line is NUL-terminated. On success `argv` points to
        // `argc` NUL-terminated strings.
        unsafe {
            let argv =
                windows::Win32::UI::Shell::CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut argc);
            assert!(!argv.is_null(), "CommandLineToArgvW failed");
            std::slice::from_raw_parts(argv, argc as usize)
                .iter()
                .map(|argument| argument.to_string().unwrap_or_default())
                .collect()
        }
    }

    /// The quoting must survive the OS parser exactly: embedded quotes may
    /// neither terminate an argument nor splice extra ones in.
    #[test]
    fn relaunch_arg_quoting_round_trips_through_command_line_parsing() {
        let cases: Vec<Vec<String>> = vec![
            vec![],
            vec!["--tab=processes".into()],
            vec!["--tab=pro cesses".into()],
            vec!["with\"quote".into()],
            vec!["ends-with\\".into()],
            vec!["bs\\before\"quote".into(), String::new()],
            vec!["-v".into(), "--size=800x600".into(), "ünïcode".into()],
        ];
        for args in cases {
            // argv[0] is parsed in a special mode, so a plain marker stands
            // in for the exe; the ARGS are what the elevated taskman parses
            // in standard mode.
            let mut line = String::from("taskman");
            for a in &args {
                line.push(' ');
                line.push_str(&quote_win_arg(a));
            }
            let parsed = parse_args(&line);
            assert_eq!(&parsed[1..], args.as_slice(), "cmdline: {line}");
        }
    }
}
