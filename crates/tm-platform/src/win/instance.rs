//! Coordination between the TaskMan instances of one logon session.
//!
//! Ctrl+Shift+Esc — and every other Task Manager entry the shell offers —
//! starts a NEW process each time. Exactly one of them may become the running
//! task manager; a later launch has to hand its "show yourself" request to
//! the instance that already exists. What makes this more than a named mutex
//! is the failure case: if the existing instance is wedged, gone, or was
//! never a TaskMan at all, the launch must still leave the user with a
//! working task manager. A task manager that cannot be opened while the
//! machine is unresponsive is useless exactly when it is needed.
//!
//! Session-local objects (`Local\`, so per logon session):
//!
//! | object | role |
//! | --- | --- |
//! | `TaskMan.Instance.v2` (mutex) | a primary instance exists |
//! | `TaskMan.Show.v2` (event) | "show your window" request |
//! | `TaskMan.Shown.v2` (event) | the primary's acknowledgement |
//! | `TaskMan.Primary.v2` (section) | the primary's process and window ids |
//!
//! All four carry a low integrity label: the hotkey launch runs at the
//! shell's medium integrity, while the instance it must reach may run
//! elevated ("always start with administrator privileges"). Without the
//! label, no-write-up would deny that launch every access to the objects and
//! the session would silently end up with two task managers. The DACL still
//! keeps them to this user, Administrators and SYSTEM.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_TIMEOUT, HWND, WAIT_ABANDONED,
    WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    INFINITE, PROCESS_ACCESS_RIGHTS, SYNCHRONIZATION_ACCESS_RIGHTS,
};
use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL};

use super::win32::api::{
    AllowSetForegroundWindow, GetLastError, IsWindow, ReleaseMutex, ResetEvent, SetEvent,
    WaitForSingleObject,
};
use super::win32::security::SecurityDescriptor;
use super::win32::window::send_with_timeout;
use super::win32::{OwnedHandle, RawWin32, handle};

/// SYNCHRONIZE, the one right needed to prove an object exists.
const SYNCHRONIZE_ONLY: u32 = 0x0010_0000;
/// Identifies a section this build wrote; anything else is treated as absent.
const INFO_MAGIC: u32 = 0x544D_5031;

/// How long a hotkey launch waits for the running instance to acknowledge
/// that it has processed the request.
///
/// The first stage is short because the common answer arrives in
/// milliseconds. It is only extended after the running instance has proven
/// it still pumps messages: an instance that is merely slow (a saturated
/// machine is the normal reason to reach for a task manager) must not be
/// duplicated, while a wedged one must not delay the user for long.
pub(crate) const FIRST_ACK_MS: u32 = 1_500;
pub(crate) const EXTENDED_ACK_MS: u32 = 4_000;
/// Deadline for the "does this window still pump messages" probe. This is the
/// same question the shell's "not responding" decoration answers.
const HUNG_PROBE_MS: u32 = 500;
/// Ownership handoff to an explicitly elevated replacement (see `acquire`).
const HANDOFF_MS: u32 = 15_000;

/// What a launch found when it asked the session's existing instance to show
/// itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Nothing holds the session's coordination objects.
    NoInstance,
    /// A live instance acknowledged the request and is showing its window.
    Activated,
    /// Something holds the objects but never answered: it is wedged, dying,
    /// or an unrelated process squats the name. The caller must start a real
    /// task manager anyway.
    Unresponsive,
}

/// The role this process takes in the session.
pub enum Role {
    /// This process is the session's instance; the guard must stay alive for
    /// as long as it runs.
    Primary(Primary),
    /// The running instance took the request over: exit quietly.
    Deferred,
    /// Coordination was impossible, so this process runs unregistered rather
    /// than leaving the user without a task manager.
    Uncoordinated,
}

/// Handles the primary instance owns for the lifetime of the process.
pub struct Primary {
    mutex: OwnedHandle,
    show: Arc<OwnedHandle>,
    listener: Option<std::thread::JoinHandle<()>>,
    _hotkey_hook: Option<super::hotkey_hook::HotkeyHook>,
    owns_mutex: bool,
}

/// The primary's acknowledgement event, so [`acknowledge_show`] can be called
/// from the UI thread without threading a handle through the app.
static ACK_EVENT: Mutex<Option<OwnedHandle>> = Mutex::new(None);
/// The published primary info, owned by the primary instance.
static INFO: Mutex<Option<InfoView>> = Mutex::new(None);
/// HWND of the published primary instance, stored locally for quick access.
static PUBLISHED_HWND: AtomicIsize = AtomicIsize::new(0);
/// The show event when no thread waits for it, see [`show_polling_armed`].
static SHOW_FALLBACK: Mutex<Option<Arc<OwnedHandle>>> = Mutex::new(None);
static LISTENER_STOP: AtomicBool = AtomicBool::new(false);
/// Set once a pre-elevation probe has established that the instance holding
/// the objects does not answer, so [`acquire`] does not wait a second time.
static PROBE_UNRESPONSIVE: AtomicBool = AtomicBool::new(false);

/// Command line flag forwarded during auto-elevation so the elevated child
/// does not repeat a 5-second probe against a known unresponsive instance.
pub const UNRESPONSIVE_ARG: &str = "--instance-unresponsive";

/// Mark that a previous probe against this session's instance timed out.
pub fn mark_unresponsive() {
    PROBE_UNRESPONSIVE.store(true, Ordering::Release);
}

/// Whether a probe has already determined the session's instance does not answer.
pub fn is_unresponsive_marked() -> bool {
    PROBE_UNRESPONSIVE.load(Ordering::Acquire)
}

/// Published position of the primary instance. Written by the primary,
/// read by every later launch; the magic word is stored last so a reader
/// either sees a complete record or none.
#[repr(C)]
struct SharedInfo {
    magic: AtomicU32,
    pid: AtomicU32,
    hwnd: AtomicU64,
}

#[derive(Debug, Clone, Copy)]
struct PrimaryInfo {
    pid: u32,
    hwnd: Option<isize>,
}

struct Names {
    mutex: String,
    show: String,
    ack: String,
    info: String,
}

fn names_for(scope: &str) -> Names {
    let object = |name: &str| format!(r"Local\TaskMan.{name}.v2{scope}");
    Names {
        mutex: object("Instance"),
        show: object("Show"),
        ack: object("Shown"),
        info: object("Primary"),
    }
}

fn names() -> Names {
    names_for("")
}

/// Own the objects as this user (at any integrity level), Administrators and
/// SYSTEM, and label them low so an unelevated hotkey launch can still reach
/// an elevated instance. Returns `None` when the descriptor cannot be built;
/// the caller then falls back to default security, which still works for the
/// common same-integrity case.
fn object_security() -> Option<SecurityDescriptor> {
    let sid = super::core_service::current_user_sid()
        .inspect_err(|error| tracing::debug!(%error, "no user SID for instance objects"))
        .ok()?;
    super::core_service::security_descriptor(&format!(
        "D:(A;;GA;;;{sid})(A;;GA;;;BA)(A;;GA;;;SY)S:(ML;;NW;;;LW)"
    ))
    .inspect_err(|error| tracing::debug!(%error, "instance object security unavailable"))
    .ok()
}

/// Wait for `handle`, treating an abandoned owner as success — a dead owner
/// is exactly the state the waiter wants to inherit.
fn wait(handle: &OwnedHandle, timeout_ms: u32) -> bool {
    let result = WaitForSingleObject(handle.raw(), timeout_ms);
    result == WAIT_OBJECT_0 || result == WAIT_ABANDONED
}

/// Whether a process id still names a live process. An id we cannot open is
/// reported as live: a refused answer must never be read as "gone".
fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let process = match handle::open_process(PROCESS_ACCESS_RIGHTS(SYNCHRONIZE_ONLY), pid) {
        Ok(process) => process,
        // Only "no such id" proves the process is gone; a refused open (a
        // protected or foreign-user process) means it is very much there.
        Err(error) => return error.code() != ERROR_INVALID_PARAMETER.to_hresult(),
    };
    // A process handle is signaled once the process has exited.
    WaitForSingleObject(process.raw(), 0) != WAIT_OBJECT_0
}

/// Whether the published window still pumps messages — the question the
/// shell answers with its "not responding" decoration, asked with the same
/// primitive.
///
/// `None` means the probe could not answer. That is the normal outcome when
/// an unelevated launch probes an elevated instance, because UIPI refuses
/// the message across integrity levels; only an explicit timeout proves a
/// wedged message loop, and only that may cost the instance its request.
pub(crate) fn window_responds(hwnd: isize) -> Option<bool> {
    let window = HWND(hwnd as *mut core::ffi::c_void);
    if !IsWindow(Some(window)).as_bool() {
        return None;
    }
    let flags = SMTO_ABORTIFHUNG | SMTO_BLOCK;
    if send_with_timeout(window, WM_NULL, flags, HUNG_PROBE_MS) {
        return Some(true);
    }
    (GetLastError() == ERROR_TIMEOUT).then_some(false)
}

/// The mapped record of the primary instance.
///
/// Another process of this user can change the record at any time, so it is
/// only ever accessed through its atomics.
struct InfoView {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    writable: bool,
    _section: OwnedHandle,
}

// SAFETY: the mapping belongs to the process rather than to a thread, and all
// access to it is atomic.
unsafe impl Send for InfoView {}

impl InfoView {
    /// Create the record (primary), or open the one that exists.
    fn create(names: &Names, security: Option<&SecurityDescriptor>) -> Option<Self> {
        let size = size_of::<SharedInfo>() as u32;
        Self::map(
            handle::named_section(&names.info, security, size).ok()?,
            true,
        )
    }

    /// Open the record read-only (later launches).
    fn open(names: &Names) -> Option<Self> {
        Self::map(
            handle::open_section(FILE_MAP_READ, &names.info).ok()?,
            false,
        )
    }

    fn map(section: OwnedHandle, writable: bool) -> Option<Self> {
        let access = if writable {
            FILE_MAP_READ | FILE_MAP_WRITE
        } else {
            FILE_MAP_READ
        };
        // SAFETY: a new mapping at an address the system chooses. It fails if
        // the section is smaller than the record.
        let view = unsafe { MapViewOfFile(section.raw(), access, 0, 0, size_of::<SharedInfo>()) };
        (!view.Value.is_null()).then_some(Self {
            view,
            writable,
            _section: section,
        })
    }

    fn shared(&self) -> &SharedInfo {
        // SAFETY: the view is page-aligned, covers the record, and stays
        // mapped while `self` lives. Every bit pattern is a valid record, and
        // its fields are atomics because other processes write to them.
        unsafe { &*self.view.Value.cast::<SharedInfo>() }
    }

    /// `None` for a section this build did not write, or that is not filled in
    /// yet.
    fn read(&self) -> Option<PrimaryInfo> {
        let shared = self.shared();
        (shared.magic.load(Ordering::Acquire) == INFO_MAGIC).then(|| PrimaryInfo {
            pid: shared.pid.load(Ordering::Relaxed),
            hwnd: match shared.hwnd.load(Ordering::Relaxed) {
                0 => None,
                handle => Some(handle as isize),
            },
        })
    }

    fn publish(&self, pid: u32, hwnd: u64) {
        if !self.writable {
            return;
        }
        let shared = self.shared();
        shared.pid.store(pid, Ordering::Relaxed);
        shared.hwnd.store(hwnd, Ordering::Relaxed);
        shared.magic.store(INFO_MAGIC, Ordering::Release);
    }
}

impl Drop for InfoView {
    fn drop(&mut self) {
        // SAFETY: `map` created the view, and `shared` ties every reference
        // into it to `self`.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
        }
    }
}

/// Read the published record. `None` means "no usable record".
fn read_primary_info(names: &Names) -> Option<PrimaryInfo> {
    InfoView::open(names)?.read()
}

/// Publish this process's window handle so later launches can tell a slow
/// instance from a wedged one. Called once, as soon as the handle exists.
/// It is also what arms the Ctrl+Shift+Esc hook: before this there is no UI
/// to answer the combo, so the hook lets it through to Explorer.
pub fn publish_window(hwnd: isize) {
    PUBLISHED_HWND.store(hwnd, Ordering::Release);
    super::hotkey_hook::set_target_window(hwnd);
    if let Some(info) = &*tm_core::sync::lock(&INFO) {
        info.publish(std::process::id(), hwnd as u64);
    }
}

/// Retrieve the published window handle for this session's primary instance.
pub fn published_window() -> isize {
    let hwnd = PUBLISHED_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        return hwnd;
    }
    tm_core::sync::lock(&INFO)
        .as_ref()
        .and_then(|info| info.read()?.hwnd)
        .unwrap_or(0)
}

/// Acknowledge a show request from the UI thread that actually processed it.
/// The acknowledgement therefore proves the UI is alive, which is what the
/// waiting launch — or the hotkey worker — needs to know.
pub fn acknowledge_show() {
    super::hotkey_hook::notify_shown();
    if let Some(ack) = &*tm_core::sync::lock(&ACK_EVENT) {
        let _ = SetEvent(ack.raw());
    }
}

/// Ask the instance that holds the objects to show itself, and find out
/// whether it actually did.
///
/// The foreground grant comes first and is the reason this handshake exists
/// at all: only the process the shell just launched holds the right to give
/// the foreground away, so the running instance can only raise its window if
/// this launch hands that right over before asking.
fn handshake(names: &Names, show: &OwnedHandle, ack: &OwnedHandle) -> Activation {
    let info = read_primary_info(names);
    if let Some(info) = info
        && !process_alive(info.pid)
    {
        // A record without its process: the instance died holding the name,
        // or something else squats it. Either way nobody will answer.
        return Activation::Unresponsive;
    }
    if let Some(info) = info {
        let _ = AllowSetForegroundWindow(info.pid);
    }
    // Clear an acknowledgement left over from an earlier launch that stopped
    // waiting, so a stale signal cannot be mistaken for this request being
    // handled.
    let _ = ResetEvent(ack.raw());
    if SetEvent(show.raw()).is_err() {
        return Activation::Unresponsive;
    }
    if wait(ack, FIRST_ACK_MS) {
        return Activation::Activated;
    }
    // Nothing yet. If the process died during the wait, do not keep waiting.
    let info = read_primary_info(names);
    if let Some(info) = info
        && !process_alive(info.pid)
    {
        tracing::warn!(
            "the running instance exited while waiting for acknowledgment; starting a new one"
        );
        return Activation::Unresponsive;
    }
    // A window that is provably stuck loses its request now; a window that is
    // provably responsive pumps messages, so bring it to the foreground and
    // treat the request as handled rather than creating a duplicate instance.
    if let Some(hwnd) = info.and_then(|info| info.hwnd) {
        match window_responds(hwnd) {
            Some(false) => {
                tracing::warn!("the running instance does not pump messages; starting a new one");
                return Activation::Unresponsive;
            }
            Some(true) => {
                // Deliberately the NON-attaching activation. This runs on a
                // launcher thread that has no message loop, against a window
                // owned by a foreign process that has just spent
                // `FIRST_ACK_MS` not answering — the two conditions that turn
                // an input-queue merge into a freeze of whatever application
                // the user is actually typing into. The foreground right was
                // already handed over with `AllowSetForegroundWindow` above,
                // so the plain activation is normally enough anyway.
                super::window_chrome::ensure_presentable(hwnd);
                super::window_chrome::force_foreground(hwnd);
                return Activation::Activated;
            }
            None => {
                // UIPI blocked SendMessage across integrity levels, or window handle is pending.
            }
        }
    }
    if wait(ack, EXTENDED_ACK_MS) {
        Activation::Activated
    } else {
        if let Some(info) = read_primary_info(names)
            && !process_alive(info.pid)
        {
            tracing::warn!("the running instance exited; starting a new one");
            return Activation::Unresponsive;
        }
        tracing::warn!("the running instance never acknowledged; starting a new one");
        Activation::Unresponsive
    }
}

/// Hand a launch to the instance this session already runs, without becoming
/// one. Used before the elevation policy re-execs: raising a window that is
/// already open must never cost the user a UAC prompt.
pub fn activate_existing() -> Activation {
    let activation = activate_in(&names());
    if activation == Activation::Unresponsive {
        PROBE_UNRESPONSIVE.store(true, Ordering::Release);
    }
    activation
}

/// The show and the acknowledgement event, created if they do not exist.
fn open_events(
    names: &Names,
    security: Option<&SecurityDescriptor>,
) -> windows::core::Result<(OwnedHandle, OwnedHandle)> {
    Ok((
        handle::named_event(&names.show, security)?,
        handle::named_event(&names.ack, security)?,
    ))
}

fn activate_in(names: &Names) -> Activation {
    match handle::open_mutex(
        SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZE_ONLY),
        &names.mutex,
    ) {
        Ok(mutex) => {
            drop(mutex);
            match open_events(names, object_security().as_ref()) {
                Ok((show, ack)) => handshake(names, &show, &ack),
                Err(error) => {
                    tracing::warn!(%error, "instance events unavailable");
                    Activation::Unresponsive
                }
            }
        }
        // Only "no such object" proves there is nothing to talk to. Anything
        // else (a denied open, an exhausted handle table) leaves an instance
        // that may exist but cannot be reached, and starting is the answer
        // that still gives the user a task manager.
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Activation::NoInstance,
        Err(error) => {
            tracing::warn!(%error, "instance mutex could not be opened");
            Activation::Unresponsive
        }
    }
}

/// Take this process's place in the session.
///
/// `on_show` runs on a dedicated waiter thread whenever another launch asks
/// this instance to show itself; it must only wake the UI, never block.
///
/// `elevation_handoff` marks the replacement started by an explicit
/// "restart elevated": the outgoing instance queues its close right after
/// launching it, so this process waits for ownership instead of bouncing off
/// its own predecessor.
pub fn acquire(elevation_handoff: bool, on_show: impl Fn() + Send + Sync + 'static) -> Role {
    let names = names();
    let security = object_security();
    let (mutex, existed) = match handle::named_mutex(&names.mutex, security.as_ref()) {
        Ok(created) => created,
        Err(error) => {
            tracing::warn!(%error, "single-instance coordination unavailable");
            return Role::Uncoordinated;
        }
    };
    let (show, ack) = match open_events(&names, security.as_ref()) {
        Ok(events) => events,
        Err(error) => {
            tracing::warn!(%error, "single-instance events unavailable");
            return Role::Uncoordinated;
        }
    };

    let mut owns_mutex = !existed;
    if existed {
        if elevation_handoff {
            if !wait(&mutex, HANDOFF_MS) {
                tracing::warn!("the outgoing instance never released ownership");
                return Role::Uncoordinated;
            }
            owns_mutex = true;
        } else if PROBE_UNRESPONSIVE.load(Ordering::Acquire) {
            // The pre-elevation probe already waited out this instance.
            return Role::Uncoordinated;
        } else {
            return match handshake(&names, &show, &ack) {
                Activation::Activated => Role::Deferred,
                _ => Role::Uncoordinated,
            };
        }
    }

    // Publishing is best effort: without it later launches fall back to the
    // acknowledgement alone, which is slower to give up on a wedged instance
    // but never wrong.
    let published = InfoView::create(&names, security.as_ref());
    if let Some(info) = &published {
        info.publish(std::process::id(), 0);
    }
    *tm_core::sync::lock(&INFO) = published;
    *tm_core::sync::lock(&ACK_EVENT) = Some(ack);

    let on_show = std::sync::Arc::new(on_show);
    let on_show_listener = std::sync::Arc::clone(&on_show);
    let on_show_hook = std::sync::Arc::clone(&on_show);

    LISTENER_STOP.store(false, Ordering::Release);
    let show = Arc::new(show);
    let show_listener = Arc::clone(&show);
    let listener = match std::thread::Builder::new()
        .name("tm-show-listener".into())
        .spawn(move || {
            loop {
                if WaitForSingleObject(show_listener.raw(), INFINITE) != WAIT_OBJECT_0 {
                    break;
                }
                if LISTENER_STOP.load(Ordering::Acquire) {
                    break;
                }
                // A launch reached this instance, so a Task Manager entry
                // point went through the shell rather than the keyboard
                // hook: put the hook back at the head of the chain (and back
                // at all, if Windows dropped it). Human-rate, so logged.
                tracing::info!("show request from another launch");
                super::hotkey_hook::request_move_to_front();
                on_show_listener();
            }
        }) {
        Ok(listener) => Some(listener),
        Err(error) => {
            // Extremely low-resource fallback: the UI polls the same event on
            // its repaint cadence, so a failed thread allocation does not
            // permanently break the hotkey.
            tracing::warn!(%error, "show listener could not start; using UI polling");
            *tm_core::sync::lock(&SHOW_FALLBACK) = Some(Arc::clone(&show));
            None
        }
    };
    let hotkey_hook = super::hotkey_hook::HotkeyHook::install(move || {
        on_show_hook();
    });
    Role::Primary(Primary {
        mutex,
        show,
        listener,
        _hotkey_hook: hotkey_hook,
        owns_mutex,
    })
}

/// Whether the UI must poll for show requests (the listener thread could not
/// be created).
pub fn show_polling_armed() -> bool {
    tm_core::sync::lock(&SHOW_FALLBACK).is_some()
}

/// Poll the show event on the UI's own cadence. Only ever true on the
/// fallback path; otherwise the listener thread delivers the request.
pub fn poll_show_request() -> bool {
    tm_core::sync::lock(&SHOW_FALLBACK)
        .as_ref()
        .is_some_and(|show| WaitForSingleObject(show.raw(), 0) == WAIT_OBJECT_0)
}

impl Drop for Primary {
    fn drop(&mut self) {
        PUBLISHED_HWND.store(0, Ordering::Release);
        super::hotkey_hook::set_target_window(0);
        *tm_core::sync::lock(&SHOW_FALLBACK) = None;
        *tm_core::sync::lock(&ACK_EVENT) = None;
        *tm_core::sync::lock(&INFO) = None;
        if let Some(listener) = self.listener.take() {
            LISTENER_STOP.store(true, Ordering::Release);
            let _ = SetEvent(self.show.raw());
            let _ = listener.join();
        }
        if self.owns_mutex {
            let _ = ReleaseMutex(self.mutex.raw());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Objects for one test, torn down with the guard.
    struct Fixture {
        names: Names,
        mutex: OwnedHandle,
        info: Option<InfoView>,
    }

    impl Fixture {
        fn new(scope: &str) -> Self {
            let names = names_for(scope);
            let (mutex, _) = handle::named_mutex(&names.mutex, None).expect("mutex");
            Self {
                names,
                mutex,
                info: None,
            }
        }

        /// Publish a record the way a primary instance would.
        fn publish(&mut self, pid: u32, hwnd: u64) {
            let info = InfoView::create(&self.names, None).expect("section");
            info.publish(pid, hwnd);
            self.info = Some(info);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = ReleaseMutex(self.mutex.raw());
        }
    }

    fn scope(name: &str) -> String {
        format!(".test-{}-{name}", std::process::id())
    }

    #[test]
    fn objects_are_session_local_and_versioned() {
        assert_eq!(names_for("").mutex, r"Local\TaskMan.Instance.v2");
    }

    /// A launch that finds nothing must start; it must never mistake an
    /// absent instance for one that is merely quiet.
    #[test]
    fn nothing_registered_reports_no_instance() {
        let names = names_for(&scope("empty"));
        assert_eq!(activate_in(&names), Activation::NoInstance);
    }

    /// The record survives the round trip through shared memory, and an
    /// unwritten section reads as absent rather than as a zeroed record.
    #[test]
    fn published_record_round_trips() {
        let mut fixture = Fixture::new(&scope("record"));
        assert!(read_primary_info(&fixture.names).is_none());
        fixture.publish(4321, 0x1234);
        let info = read_primary_info(&fixture.names).expect("published record");
        assert_eq!(info.pid, 4321);
        assert_eq!(info.hwnd, Some(0x1234));
    }

    /// A record whose process is gone must not cost the launch its whole
    /// acknowledgement deadline: the hotkey has to produce a task manager.
    #[test]
    fn a_dead_owner_is_not_waited_for() {
        let mut fixture = Fixture::new(&scope("dead"));
        // Never a live process: high, unassigned, and a multiple of four.
        fixture.publish(0xFFFF_FFF0, 0);
        let started = std::time::Instant::now();
        assert_eq!(activate_in(&fixture.names), Activation::Unresponsive);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(FIRST_ACK_MS as u64),
            "the dead-owner check waited for the acknowledgement deadline"
        );
    }

    #[test]
    fn liveness_follows_the_process_and_not_the_record() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(0xFFFF_FFF0));
        assert!(!process_alive(0));
    }

    /// Nothing published means "cannot tell", which must keep the launch on
    /// the acknowledgement path rather than duplicating the instance.
    #[test]
    fn a_missing_record_is_not_treated_as_a_dead_owner() {
        let fixture = Fixture::new(&scope("norecord"));
        assert!(read_primary_info(&fixture.names).is_none());
    }

    #[test]
    fn published_window_round_trip() {
        publish_window(0x4321);
        assert_eq!(published_window(), 0x4321);
        publish_window(0);
        assert_eq!(published_window(), 0);
    }

    #[test]
    fn unresponsive_marking() {
        PROBE_UNRESPONSIVE.store(false, Ordering::Release);
        assert!(!is_unresponsive_marked());
        mark_unresponsive();
        assert!(is_unresponsive_marked());
        PROBE_UNRESPONSIVE.store(false, Ordering::Release);
    }
}
