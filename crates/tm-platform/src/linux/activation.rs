//! Per-user Linux activation coordinator.
//!
//! The first GUI process owns an advisory lock and a mode-0600 Unix socket in
//! the user's runtime directory. Later launches ask that process to show and
//! focus its window, then exit: one GUI process per session, always. The kernel
//! lock, not the PID written beside it, is the authority: a recycled PID can
//! never make a stale lock look live. A launch whose handoff does not finish
//! within a fixed deadline starts independently instead of refusing to open,
//! because a task manager that will not open when a previous copy is wedged
//! fails at the one moment it is needed.
//!
//! A handover carries the launcher's `XDG_ACTIVATION_TOKEN` when the launcher
//! provided one. Wayland compositors grant focus only to a client holding such
//! a token, and the token belongs to the *second* launch, so it travels beside
//! the request in a nonce-named file in the same owner-only directory. The
//! running instance consumes it and asks the compositor to activate its window;
//! without a token the window is still shown, and the compositor decides
//! whether it may also be raised.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::sys;
use rustix::event::{EventfdFlags, PollFd, PollFlags, eventfd};
use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

const LOCK_FILE_NAME: &str = "taskman-activation.lock";
const SOCKET_FILE_NAME: &str = "taskman-activation.sock";
const LOCK_RECORD_HEADER: &str = "taskman-instance-v1";
const REQUEST_PREFIX: &str = "TASKMAN-ACTIVATE/1 ";
const RESPONSE_PREFIX: &str = "TASKMAN-ACTIVATED/1 ";
const REJECT_PREFIX: &str = "TASKMAN-ACTIVATION-REJECTED/1 ";
const MAX_MESSAGE_BYTES: usize = 128;
/// Environment variable through which a Wayland launcher hands an activation
/// token to the program it starts.
const ACTIVATION_TOKEN_ENV: &str = "XDG_ACTIVATION_TOKEN";
/// Prefix of the per-request token file beside the socket.
const TOKEN_FILE_PREFIX: &str = "taskman-activation-token-";
/// Bounds for one token. Compositors use short UUID-like strings; anything
/// larger is not a token and must not be written or read.
const MAX_TOKEN_BYTES: usize = 256;
const HANDOFF_DEADLINE: Duration = Duration::from_secs(5);
const PER_CONNECTION_IO_TIMEOUT: Duration = Duration::from_secs(1);
const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(10);
/// Pause after a transient `poll`/`accept` failure. Long enough that a
/// persistent fd or memory shortage does not spin, short enough that a freed
/// descriptor is picked up within one launch's handoff deadline.
const RETRY_BACKOFF: Duration = Duration::from_millis(100);

/// The process that owns activation coordination for this user session.
///
/// Dropping the owner stops the listener and removes only the socket inode it
/// created. The advisory lock remains held for the lifetime of this value.
pub struct ActivationOwner {
    stop: Arc<AtomicBool>,
    socket_path: PathBuf,
    socket_identity: SocketIdentity,
    inbox: ActivationInbox,
    wake: Arc<OwnedFd>,
    listener_thread: Option<JoinHandle<()>>,
    _lock_file: File,
}

/// Cloneable UI-side receiver for activation requests.
#[derive(Clone)]
pub struct ActivationInbox {
    shared: Arc<InboxShared>,
}

/// Result of trying to join an existing TaskMan instance.
pub enum ActivationAcquisition {
    /// Another process accepted the activation request.
    HandedOff,
    /// This process now owns the per-user listener.
    Primary {
        owner: ActivationOwner,
        inbox: ActivationInbox,
    },
    /// Coordination failed or timed out; the GUI should start independently.
    Uncoordinated { detail: String },
}

/// A request that must be applied on the GUI thread.
///
/// `acknowledge` releases the waiting secondary launch. A wedged primary never
/// acknowledges, so the secondary can start its own window after its deadline.
pub struct ActivationRequest {
    /// Released by [`Self::acknowledge`]. There is no refusal: a handover that
    /// the running instance handled is always answered, and everything else is
    /// the sender's own deadline.
    reply: Sender<()>,
    /// The launcher's activation token, when the second launch was given one.
    token: Option<String>,
}

impl ActivationRequest {
    /// Confirm that the UI thread has queued the show/restore/focus commands.
    ///
    /// This answers "the running instance handled your request", not "the
    /// compositor granted focus": only the compositor can decide that, and a
    /// launch that answered anything else than "handled" would open a second
    /// window — the duplicate this coordinator exists to prevent.
    pub fn acknowledge(self) {
        let _ = self.reply.send(());
    }

    /// The launcher's activation token, if this handover carried one.
    ///
    /// The token is single-use: hand it to the window once, and expect the
    /// compositor to refuse a second attempt.
    pub fn activation_token(&self) -> Option<&str> {
        self.token.as_deref()
    }
}

struct InboxShared {
    receiver: Mutex<Receiver<ActivationRequest>>,
    sender: SyncSender<ActivationRequest>,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    ready: Condvar,
}

impl ActivationInbox {
    /// Install the GUI waker. Replacing it is intentional across renderer
    /// fallback attempts; the newest egui context is the one that can repaint.
    pub fn install_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(waker);
        *tm_core::sync::lock(&self.shared.waker) = Some(waker.clone());
        self.shared.ready.notify_all();
        waker();
    }

    /// Take the next request for the UI thread to apply.
    pub fn try_recv(&self) -> Option<ActivationRequest> {
        tm_core::sync::lock(&self.shared.receiver).try_recv().ok()
    }

    fn wake(&self) {
        let waker = tm_core::sync::lock(&self.shared.waker).clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    fn wait_until_ready(&self, stop: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut waker = tm_core::sync::lock(&self.shared.waker);
        while waker.is_none() {
            if stop.load(Ordering::Acquire) {
                return false;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let waited = self.shared.ready.wait_timeout(waker, remaining);
            match waited {
                Ok((guard, result)) => {
                    waker = guard;
                    if result.timed_out() && waker.is_none() {
                        return false;
                    }
                }
                Err(error) => {
                    let (guard, result) = error.into_inner();
                    waker = guard;
                    if result.timed_out() && waker.is_none() {
                        return false;
                    }
                }
            }
        }
        true
    }
}

impl ActivationOwner {
    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.shared().ready.notify_all();
    }

    fn shared(&self) -> &InboxShared {
        &self.inbox.shared
    }
}

impl Drop for ActivationOwner {
    fn drop(&mut self) {
        self.stop();
        signal_wake(&self.wake);
        if let Some(thread) = self.listener_thread.take() {
            let _ = thread.join();
        }
        remove_socket_if_owned(&self.socket_path, self.socket_identity);
    }
}

/// Try to hand this launch to the already-running instance.
///
/// All failures are converted to `Uncoordinated` because a task manager must
/// still open when its previous copy is wedged or the runtime directory has
/// been tampered with.
pub fn acquire() -> ActivationAcquisition {
    let runtime_dir = match runtime_dir() {
        Ok(path) => path,
        Err(error) => {
            return ActivationAcquisition::Uncoordinated {
                detail: error.to_string(),
            };
        }
    };
    match acquire_in(&runtime_dir) {
        Ok(acquisition) => acquisition,
        Err(error) => ActivationAcquisition::Uncoordinated {
            detail: error.to_string(),
        },
    }
}

fn acquire_in(runtime_dir: &Path) -> io::Result<ActivationAcquisition> {
    let lock_path = runtime_dir.join(LOCK_FILE_NAME);
    let socket_path = runtime_dir.join(SOCKET_FILE_NAME);
    let lock_file = open_lock_file(&lock_path)?;

    if try_acquire_lock(&lock_file)? {
        return establish_primary(runtime_dir, lock_file, socket_path);
    }

    let deadline = Instant::now() + HANDOFF_DEADLINE;
    let mut last_error = None;
    while Instant::now() < deadline {
        match activate_existing(runtime_dir, &socket_path, deadline) {
            Ok(true) => return Ok(ActivationAcquisition::HandedOff),
            // An instance running the previous coordinator answered that it
            // cannot present its window. It predates the unconditional
            // acknowledgement, so this launch opens its own window rather than
            // leaving the user with nothing.
            Ok(false) => {
                return Ok(ActivationAcquisition::Uncoordinated {
                    detail: "the running instance declined the handover".into(),
                });
            }
            Err(error) => last_error = Some(error),
        }

        // The owner may have exited while we were connecting. Re-checking the
        // flock is authoritative; no PID from the lock record is trusted.
        if try_acquire_lock(&lock_file)? {
            return establish_primary(runtime_dir, lock_file, socket_path);
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        // Unix-domain sockets have no separate readiness object. This short
        // retry exists solely under the fixed handoff deadline while a primary
        // is binding its listener; it is not a synchronization guarantee.
        thread::sleep(remaining.min(CONNECT_RETRY_INTERVAL));
    }

    if try_acquire_lock(&lock_file)? {
        return establish_primary(runtime_dir, lock_file, socket_path);
    }

    let mut detail = last_error
        .map(|error| error.to_string())
        .unwrap_or_else(|| "primary did not become ready".to_string());
    if let Some(record) = read_lock_record_file(&lock_file)
        && lock_record_is_live(record)
    {
        detail.push_str(&format!("; lock owner pid {} is live", record.pid));
    }
    Ok(ActivationAcquisition::Uncoordinated { detail })
}

fn read_lock_record_file(file: &File) -> Option<LockRecord> {
    let mut file = file.try_clone().ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    file.take(4096).read_to_end(&mut bytes).ok()?;
    parse_lock_record(&String::from_utf8_lossy(&bytes))
}

fn establish_primary(
    runtime_dir: &Path,
    mut lock_file: File,
    socket_path: PathBuf,
) -> io::Result<ActivationAcquisition> {
    write_lock_record(&mut lock_file)?;
    let wake = Arc::new(create_wake_fd()?);
    remove_stale_socket(&socket_path)?;
    // No other instance can be mid-handover now: this process owns the lock.
    // Anything left here belongs to a launch whose owner is gone.
    remove_stale_token_files(runtime_dir);
    let listener = UnixListener::bind(&socket_path)?;
    if let Err(error) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(&socket_path);
        return Err(error);
    }
    let socket_identity = match read_socket_identity(&socket_path) {
        Ok(identity) => identity,
        Err(error) => {
            let _ = fs::remove_file(&socket_path);
            return Err(error);
        }
    };
    if let Err(error) = listener.set_nonblocking(true) {
        let _ = fs::remove_file(&socket_path);
        return Err(error);
    }

    let (sender, receiver) = mpsc::sync_channel(8);
    let inbox = ActivationInbox {
        shared: Arc::new(InboxShared {
            receiver: Mutex::new(receiver),
            sender,
            waker: Mutex::new(None),
            ready: Condvar::new(),
        }),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let thread_inbox = inbox.clone();
    let thread_stop = stop.clone();
    let thread_wake = wake.clone();
    let thread_socket_path = socket_path.clone();
    let thread_socket_identity = socket_identity;
    let thread_runtime_dir = runtime_dir.to_path_buf();
    let listener_thread = thread::Builder::new()
        .name("tm-linux-activation".into())
        .spawn(move || {
            serve_activation(
                listener,
                thread_inbox,
                &thread_stop,
                &thread_wake,
                &thread_runtime_dir,
                &thread_socket_path,
                thread_socket_identity,
            );
        })
        .map_err(|error| {
            remove_socket_if_owned(&socket_path, socket_identity);
            io::Error::other(format!(
                "failed to start activation listener in {}: {error}",
                runtime_dir.display()
            ))
        })?;

    Ok(ActivationAcquisition::Primary {
        owner: ActivationOwner {
            stop,
            socket_path,
            socket_identity,
            inbox: inbox.clone(),
            wake,
            listener_thread: Some(listener_thread),
            _lock_file: lock_file,
        },
        inbox,
    })
}

/// What the listener loop does with one `accept` result.
///
/// No accept outcome ends the loop: the advisory lock keeps this process the
/// session's coordinator until it exits, so a listener that gave up would leave
/// the socket gone (or unanswered) while the lock still blocked every successor.
/// Teardown belongs to `poll_failure`, which reserves it for a descriptor that
/// `poll` proves unusable.
enum AcceptOutcome {
    Serve(UnixStream),
    NextPoll,
    RetryImmediately,
    RetryAfterBackoff(io::Error),
}

fn accept_outcome(result: io::Result<UnixStream>) -> AcceptOutcome {
    match result {
        Ok(stream) => AcceptOutcome::Serve(stream),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => AcceptOutcome::NextPoll,
        Err(error) if error.kind() == io::ErrorKind::Interrupted => AcceptOutcome::RetryImmediately,
        // EMFILE, ENFILE, ENOMEM, ENOBUFS, ECONNABORTED and anything else the
        // kernel reports here leave the listener intact.
        Err(error) => AcceptOutcome::RetryAfterBackoff(error),
    }
}

/// What the listener loop does with a failed `poll`.
///
/// A transient failure must not cost the session its endpoint: this process would
/// keep the flock and unlink the socket, so every later launch would burn the
/// whole handoff deadline and open a duplicate window. `poll(2)` documents
/// `ENOMEM`, and `EAGAIN`/`EINTR` and any errno this build does not name are
/// treated the same way. Only an error that names an unusable descriptor
/// (`EBADF`, `EINVAL`, `EFAULT`) ends the listener.
#[derive(Debug, PartialEq, Eq)]
enum PollFailure {
    RetryImmediately,
    RetryAfterBackoff,
    TearDown,
}

fn poll_failure(error: &io::Error) -> PollFailure {
    if error.kind() == io::ErrorKind::Interrupted {
        return PollFailure::RetryImmediately;
    }
    match error.raw_os_error() {
        // An allowlist on purpose: a missing case must retry, never tear down.
        Some(libc::EBADF | libc::EINVAL | libc::EFAULT) => PollFailure::TearDown,
        _ => PollFailure::RetryAfterBackoff,
    }
}

fn serve_activation(
    listener: UnixListener,
    inbox: ActivationInbox,
    stop: &AtomicBool,
    wake: &OwnedFd,
    runtime_dir: &Path,
    socket_path: &Path,
    socket_identity: SocketIdentity,
) {
    // One warning per failure episode, and one flag per route: a poll-failure
    // warning must not swallow the first accept-failure warning of the same run.
    let mut poll_failure_reported = false;
    let mut accept_failure_reported = false;
    loop {
        // Checked before every poll attempt, because both retry arms below jump
        // back here: a persistently failing poll would otherwise keep the
        // listener (and `ActivationOwner::drop`'s join) alive past shutdown.
        if stop.load(Ordering::Acquire) {
            break;
        }
        let mut polled = [
            PollFd::new(&listener, PollFlags::IN),
            PollFd::new(wake, PollFlags::IN),
        ];
        if let Err(error) = sys::poll(&mut polled, None) {
            match poll_failure(&error) {
                PollFailure::RetryImmediately => continue,
                // A transient failure keeps the live endpoint: this process holds
                // the advisory lock, so tearing the listener down would make
                // every later launch retry the whole handoff deadline and open a
                // duplicate window. Back off interruptibly and poll again.
                PollFailure::RetryAfterBackoff => {
                    if !poll_failure_reported {
                        tracing::warn!(
                            %error,
                            "Linux activation listener poll failed; keeping the endpoint"
                        );
                        poll_failure_reported = true;
                    }
                    wait_for_stop(wake, RETRY_BACKOFF);
                    continue;
                }
                PollFailure::TearDown => {
                    tracing::warn!(%error, "Linux activation listener poll failed");
                    break;
                }
            }
        }
        // A poll that returned ends the poll-failure episode, so a later one
        // warns again.
        poll_failure_reported = false;
        if stop.load(Ordering::Acquire) {
            break;
        }
        let [listening, woken] = polled.map(|entry| entry.revents());
        if !woken.is_empty() {
            break;
        }
        if listening.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
            tracing::warn!("Linux activation listener reported a fatal poll event");
            break;
        }
        if listening.contains(PollFlags::IN) {
            loop {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                match accept_outcome(listener.accept().map(|(stream, _peer)| stream)) {
                    AcceptOutcome::Serve(stream) => {
                        accept_failure_reported = false;
                        serve_activation_connection(stream, &inbox, stop, runtime_dir)
                    }
                    AcceptOutcome::NextPoll => break,
                    AcceptOutcome::RetryImmediately => continue,
                    // A transient failure (EMFILE/ENFILE/ENOMEM/ENOBUFS, an
                    // aborted pending connection) must not end coordination:
                    // this process keeps the advisory lock for its whole
                    // lifetime, so a listener that unlinked its own socket
                    // would make every later launch retry the full handoff
                    // deadline and open a duplicate window. Teardown belongs to
                    // the poll result above, which is what proves a descriptor
                    // unusable (`POLLNVAL`, or a poll error naming it). Back off
                    // so a persistent shortage cannot spin, and let the stop
                    // wake-up end the wait immediately.
                    AcceptOutcome::RetryAfterBackoff(error) => {
                        if !accept_failure_reported {
                            tracing::warn!(
                                %error,
                                "Linux activation listener accept failed; keeping the endpoint"
                            );
                            accept_failure_reported = true;
                        }
                        wait_for_stop(wake, RETRY_BACKOFF);
                        break;
                    }
                }
            }
        }
    }
    remove_socket_if_owned(socket_path, socket_identity);
}

fn serve_activation_connection(
    mut stream: UnixStream,
    inbox: &ActivationInbox,
    stop: &AtomicBool,
    runtime_dir: &Path,
) {
    let deadline = Instant::now() + HANDOFF_DEADLINE;
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let Ok(credentials) = peer_credentials(&stream) else {
        return;
    };
    let uid = effective_uid();
    if credentials.uid != uid {
        tracing::warn!(
            peer_pid = credentials.pid,
            peer_uid = credentials.uid,
            uid,
            "rejected cross-user Linux activation request"
        );
        return;
    }

    let Ok(message) = read_bounded_until(&mut stream, deadline) else {
        return;
    };
    let Some(nonce) = parse_message(&message, REQUEST_PREFIX) else {
        return;
    };
    // Consumed whether or not it is usable: a token that was not attached to
    // this request must not be picked up by a later one either.
    let token = take_activation_token(runtime_dir, nonce);

    let ready_wait = deadline.saturating_duration_since(Instant::now());
    if !inbox.wait_until_ready(stop, ready_wait) || stop.load(Ordering::Acquire) {
        return;
    }
    let (reply, acknowledged) = mpsc::channel::<()>();
    if inbox
        .shared
        .sender
        .try_send(ActivationRequest { reply, token })
        .is_err()
    {
        return;
    }
    inbox.wake();

    let ack_wait = deadline
        .saturating_duration_since(Instant::now())
        .min(PER_CONNECTION_IO_TIMEOUT);
    match acknowledged.recv_timeout(ack_wait) {
        Ok(()) => {}
        Err(_) => {
            tracing::warn!(
                peer_pid = credentials.pid,
                "Linux activation request was not acknowledged by the UI"
            );
            return;
        }
    }
    if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
        return;
    }
    let response = encode_message(RESPONSE_PREFIX, nonce);
    let _ = write_all_until(&mut stream, response.as_bytes(), deadline);
    let _ = stream.shutdown(Shutdown::Write);
}

fn activate_existing(
    runtime_dir: &Path,
    socket_path: &Path,
    deadline: Instant,
) -> io::Result<bool> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "activation deadline expired",
        ));
    }
    let mut stream = connect_unix(socket_path, remaining)?;
    let nonce = fresh_nonce();
    // Written before the request so the owner can never see one without the
    // other. Dropped (and unlinked) on every path, including the error ones.
    let _token = ActivationTokenFile::create(runtime_dir, nonce);
    write_all_until(
        &mut stream,
        encode_message(REQUEST_PREFIX, nonce).as_bytes(),
        deadline,
    )?;
    stream.shutdown(Shutdown::Write)?;
    let response = read_bounded_until(&mut stream, deadline)?;
    if parse_message(&response, RESPONSE_PREFIX) == Some(nonce) {
        return Ok(true);
    }
    // A peer that predates the unconditional acknowledgement refuses instead of
    // presenting; that answer is understood but never produced by this build.
    if parse_message(&response, REJECT_PREFIX) == Some(nonce) {
        return Ok(false);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "activation response did not answer this request",
    ))
}

fn connect_unix(path: &Path, connect_timeout: Duration) -> io::Result<UnixStream> {
    if !socket_path_fits(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid activation socket path",
        ));
    }
    let socket = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    match rustix::net::connect(&socket, &SocketAddrUnix::new(path)?) {
        Ok(()) => {}
        Err(Errno::INPROGRESS | Errno::AGAIN) => {
            wait_writable(&socket, connect_timeout)?;
            socket_error(&socket)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(UnixStream::from(socket))
}

fn wait_writable(socket: &OwnedFd, timeout: Duration) -> io::Result<()> {
    let timed_out = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "Linux activation connect timed out",
        )
    };
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timed_out());
        }
        match sys::wait(socket, PollFlags::OUT, remaining) {
            Ok(ready) if ready.is_empty() => return Err(timed_out()),
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn socket_error(socket: impl AsFd) -> io::Result<()> {
    Ok(rustix::net::sockopt::socket_error(socket)??)
}

fn peer_credentials(stream: &UnixStream) -> io::Result<PeerCredentials> {
    let peer = sys::peer(stream)?;
    match u32::try_from(peer.pid) {
        Ok(pid) if pid > 0 => Ok(PeerCredentials { pid, uid: peer.uid }),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Unix peer credentials",
        )),
    }
}

fn wait_fd(stream: &UnixStream, events: PollFlags, deadline: Instant) -> io::Result<()> {
    let expired = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "Linux activation I/O deadline expired",
        )
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(expired());
        }
        match sys::wait(stream, events, remaining) {
            Ok(ready) if ready.is_empty() => return Err(expired()),
            Ok(ready) if ready.intersects(PollFlags::ERR | PollFlags::NVAL) => {
                return socket_error(stream);
            }
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn read_bounded_until(stream: &mut UnixStream, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 64];
    loop {
        wait_fd(stream, PollFlags::IN | PollFlags::HUP, deadline)?;
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if out.len() + read > MAX_MESSAGE_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "activation message is too large",
                    ));
                }
                out.extend_from_slice(&buffer[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(out)
}

fn write_all_until(stream: &mut UnixStream, mut bytes: &[u8], deadline: Instant) -> io::Result<()> {
    while !bytes.is_empty() {
        wait_fd(stream, PollFlags::OUT, deadline)?;
        match stream.write(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "activation peer closed during write",
                ));
            }
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn encode_message(prefix: &str, nonce: u64) -> String {
    format!("{prefix}{nonce:016x}\n")
}

fn parse_message(message: &[u8], prefix: &str) -> Option<u64> {
    let expected_len = prefix.len() + 16 + 1;
    if message.len() != expected_len
        || !message.starts_with(prefix.as_bytes())
        || message.last() != Some(&b'\n')
    {
        return None;
    }
    let nonce = &message[prefix.len()..prefix.len() + 16];
    if !nonce.iter().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    std::str::from_utf8(nonce)
        .ok()
        .and_then(|text| u64::from_str_radix(text, 16).ok())
}

fn fresh_nonce() -> u64 {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    time ^ ((u64::from(std::process::id())) << 32) ^ sequence
}

fn create_wake_fd() -> io::Result<OwnedFd> {
    Ok(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?)
}

fn signal_wake(fd: &OwnedFd) {
    // Full means that a wake-up is already pending.
    let _ = rustix::io::retry_on_intr(|| rustix::io::write(fd, &1u64.to_ne_bytes()));
}

/// Wait out a retry backoff, ending early when the owner asks the listener to
/// stop. The same eventfd that interrupts accept polling ends this wait, so a
/// backoff can never delay GUI shutdown by more than one scheduler wake-up.
fn wait_for_stop(wake: &OwnedFd, delay: Duration) {
    let _ = sys::wait(wake, PollFlags::IN, delay);
}

fn runtime_dir() -> io::Result<PathBuf> {
    let uid = effective_uid();
    if let Some(configured) = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    {
        if configured.is_absolute() && socket_path_fits(&configured.join(SOCKET_FILE_NAME)) {
            match validate_private_dir(&configured, uid) {
                Ok(()) => return Ok(configured),
                Err(error) => tracing::warn!(
                    path = %configured.display(),
                    %error,
                    "XDG_RUNTIME_DIR is not private; using the validated fallback"
                ),
            }
        } else if !configured.is_absolute() {
            tracing::warn!(
                path = %configured.display(),
                "XDG_RUNTIME_DIR is not absolute; using the validated fallback"
            );
        } else {
            tracing::warn!(
                path = %configured.display(),
                "XDG_RUNTIME_DIR is too long for a Unix socket; using the validated fallback"
            );
        }
    }

    let fallback = Path::new("/tmp").join(format!("taskman-runtime-{uid}"));
    ensure_fallback_dir(&fallback, uid)?;
    Ok(fallback)
}

fn socket_path_fits(path: &Path) -> bool {
    /// Room for a path in the kernel's `sockaddr_un`, terminator included.
    const CAPACITY: usize =
        size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let bytes = path.as_os_str().as_bytes();
    !bytes.is_empty() && !bytes.contains(&0) && bytes.len() < CAPACITY
}

fn ensure_fallback_dir(path: &Path, uid: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    validate_private_dir(path, uid)
        .map_err(|error| io::Error::new(io::ErrorKind::PermissionDenied, error.to_string()))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrivateDirError {
    Missing,
    NotDirectory,
    Symlink,
    WrongOwner,
    InsecureMode,
}

impl std::fmt::Display for PrivateDirError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Missing => "directory does not exist",
            Self::NotDirectory => "path is not a directory",
            Self::Symlink => "directory is a symbolic link",
            Self::WrongOwner => "directory is owned by another user",
            Self::InsecureMode => "directory permissions are not 0700",
        })
    }
}

fn validate_private_dir(path: &Path, expected_uid: u32) -> Result<(), PrivateDirError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(PrivateDirError::Missing);
        }
        Err(_) => return Err(PrivateDirError::Missing),
    };
    if metadata.file_type().is_symlink() {
        return Err(PrivateDirError::Symlink);
    }
    if !metadata.is_dir() {
        return Err(PrivateDirError::NotDirectory);
    }
    if metadata.uid() != expected_uid {
        return Err(PrivateDirError::WrongOwner);
    }
    if metadata.mode() & 0o7777 != 0o700 {
        return Err(PrivateDirError::InsecureMode);
    }
    Ok(())
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "activation lock is not a regular file",
        ));
    }
    if metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "activation lock has multiple hard links",
        ));
    }
    if metadata.uid() != effective_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "activation lock is owned by another user",
        ));
    }
    if metadata.mode() & 0o7777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn try_acquire_lock(file: &File) -> io::Result<bool> {
    match rustix::fs::flock(file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(Errno::WOULDBLOCK) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LockRecord {
    pid: u32,
    start_ticks: i64,
}

fn write_lock_record(file: &mut File) -> io::Result<()> {
    let pid = std::process::id();
    let start_ticks = super::linux_proc_start_ticks(pid).unwrap_or(-1);
    let record = format!("{LOCK_RECORD_HEADER}\npid={pid}\nstart_ticks={start_ticks}\n");
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(record.as_bytes())?;
    file.flush()
}

fn parse_lock_record(text: &str) -> Option<LockRecord> {
    let mut lines = text.lines();
    if lines.next() != Some(LOCK_RECORD_HEADER) {
        return None;
    }
    let pid = lines.next()?.strip_prefix("pid=")?.parse().ok()?;
    let start_ticks = lines.next()?.strip_prefix("start_ticks=")?.parse().ok()?;
    if lines.next().is_some() {
        return None;
    }
    Some(LockRecord { pid, start_ticks })
}

fn lock_record_is_live(record: LockRecord) -> bool {
    record.pid > 0 && super::linux_proc_start_ticks(record.pid) == Some(record.start_ticks)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SocketIdentity {
    device: u64,
    inode: u64,
}

fn read_socket_identity(path: &Path) -> io::Result<SocketIdentity> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket() || metadata.uid() != effective_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "activation socket is not an owned Unix socket",
        ));
    }
    Ok(SocketIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

fn remove_stale_socket(path: &Path) -> io::Result<()> {
    let identity = match read_socket_identity(path) {
        Ok(identity) => identity,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    match connect_unix(path, Duration::from_millis(100)) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "an activation socket is live despite a stale lock",
        )),
        Err(error)
            if error.kind() == io::ErrorKind::ConnectionRefused
                || error.kind() == io::ErrorKind::NotFound =>
        {
            remove_socket_if_owned(path, identity);
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn remove_socket_if_owned(path: &Path, expected: SocketIdentity) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_socket()
        && metadata.uid() == effective_uid()
        && metadata.dev() == expected.device
        && metadata.ino() == expected.inode
    {
        let _ = fs::remove_file(path);
    }
}

/// The activation token this process was launched with, when it is usable.
fn launch_activation_token() -> Option<String> {
    let token = std::env::var_os(ACTIVATION_TOKEN_ENV)?;
    sanitized_token(token.to_str()?)
}

/// A token that may travel through the runtime directory.
///
/// Only what a compositor would accept: a non-empty, bounded, printable string.
/// The compositor still decides validity, and a token it does not know is
/// simply ignored, so this check only keeps junk out of the protocol call.
fn sanitized_token(token: &str) -> Option<String> {
    let bytes = token.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_TOKEN_BYTES
        || bytes.iter().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    Some(token.to_owned())
}

fn token_path(runtime_dir: &Path, nonce: u64) -> PathBuf {
    runtime_dir.join(format!("{TOKEN_FILE_PREFIX}{nonce:016x}.token"))
}

/// The token file a launch writes for its own handover request.
///
/// The name carries the request's nonce, so two launches never read each
/// other's token, and the file is unlinked when this launch gives up — on every
/// path, including the error ones.
struct ActivationTokenFile {
    path: Option<PathBuf>,
}

impl ActivationTokenFile {
    /// Write this launch's token for `nonce`, when it has one.
    fn create(runtime_dir: &Path, nonce: u64) -> Self {
        let Some(token) = launch_activation_token() else {
            return Self { path: None };
        };
        let path = token_path(runtime_dir, nonce);
        match write_private_file(&path, token.as_bytes()) {
            Ok(()) => Self { path: Some(path) },
            Err(error) => {
                // The handover itself still works; only the raise may be
                // refused, and the compositor decides that either way.
                tracing::debug!(
                    %error,
                    "could not pass the activation token to the running instance"
                );
                Self { path: None }
            }
        }
    }
}

impl Drop for ActivationTokenFile {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Read, validate, and remove the token `nonce`'s launch left behind.
fn take_activation_token(runtime_dir: &Path, nonce: u64) -> Option<String> {
    let path = token_path(runtime_dir, nonce);
    let bytes = match read_private_file(&path, MAX_TOKEN_BYTES + 1) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::debug!(%error, "could not read the activation token");
            let _ = fs::remove_file(&path);
            return None;
        }
    };
    let _ = fs::remove_file(&path);
    std::str::from_utf8(&bytes).ok().and_then(sanitized_token)
}

/// Remove token files no live handover can own.
///
/// Only called while this process owns the advisory lock, i.e. when no other
/// instance exists that could still be waiting for an answer.
fn remove_stale_token_files(runtime_dir: &Path) {
    let Ok(entries) = fs::read_dir(runtime_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(TOKEN_FILE_PREFIX) && name.ends_with(".token") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

fn read_private_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != effective_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "activation token is not a file of this user",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[derive(Debug, Clone, Copy)]
struct PeerCredentials {
    pid: u32,
    uid: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "taskman-linux-activation-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn private_directory_requires_owner_and_mode_0700() {
        let dir = test_dir("private-dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(validate_private_dir(&dir, effective_uid()), Ok(()));

        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            validate_private_dir(&dir, effective_uid()),
            Err(PrivateDirError::InsecureMode)
        );
        assert_eq!(
            validate_private_dir(&dir, effective_uid().wrapping_add(1)),
            Err(PrivateDirError::WrongOwner)
        );

        let link = dir.with_extension("link");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert_eq!(
            validate_private_dir(&link, effective_uid()),
            Err(PrivateDirError::Symlink)
        );
        let _ = fs::remove_file(link);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fallback_directory_is_created_owner_only() {
        let root = test_dir("fallback-root");
        let dir = root.join(format!("taskman-runtime-{}", effective_uid()));
        ensure_fallback_dir(&dir, effective_uid()).unwrap();
        assert_eq!(validate_private_dir(&dir, effective_uid()), Ok(()));
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o7777, 0o700);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn activation_message_parser_is_exact_and_bounded() {
        let nonce = 0x0123_4567_89ab_cdef;
        let request = encode_message(REQUEST_PREFIX, nonce);
        assert_eq!(
            parse_message(request.as_bytes(), REQUEST_PREFIX),
            Some(nonce)
        );
        assert_eq!(
            parse_message(
                encode_message(RESPONSE_PREFIX, nonce).as_bytes(),
                RESPONSE_PREFIX,
            ),
            Some(nonce)
        );
        assert_eq!(
            parse_message(format!("{request}\n").as_bytes(), REQUEST_PREFIX,),
            None
        );
        assert_eq!(
            parse_message(request.trim_end().as_bytes(), REQUEST_PREFIX),
            None
        );
        assert_eq!(
            parse_message(request.replace('0', "x").as_bytes(), REQUEST_PREFIX),
            None
        );
        assert_eq!(
            parse_message(
                encode_message(RESPONSE_PREFIX, nonce).as_bytes(),
                REQUEST_PREFIX,
            ),
            None
        );
    }

    #[test]
    fn transient_accept_failures_keep_the_listener_alive() {
        // The lock outlives the listener, so a torn-down endpoint would block
        // every later launch for the whole handoff deadline and then open a
        // duplicate window. No accept error ends the loop; only the poll result
        // may, because that is what proves a descriptor unusable.
        for errno in [
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOMEM,
            libc::ENOBUFS,
            libc::ECONNABORTED,
        ] {
            assert!(
                matches!(
                    accept_outcome(Err(io::Error::from_raw_os_error(errno))),
                    AcceptOutcome::RetryAfterBackoff(_)
                ),
                "errno {errno} must not end the listener"
            );
        }
        assert!(matches!(
            accept_outcome(Err(io::Error::from(io::ErrorKind::Interrupted))),
            AcceptOutcome::RetryImmediately
        ));
        assert!(matches!(
            accept_outcome(Err(io::Error::from(io::ErrorKind::WouldBlock))),
            AcceptOutcome::NextPoll
        ));
    }

    #[test]
    fn transient_poll_failures_keep_the_listener_alive() {
        // The flock is held for the process lifetime, so ending the listener
        // would strand every later launch the same way a torn-down accept path
        // does. Teardown is an allowlist of descriptor errors; everything else,
        // named here or not, has to retry.
        for errno in [libc::ENOMEM, libc::EAGAIN, libc::EPERM] {
            assert_eq!(
                poll_failure(&io::Error::from_raw_os_error(errno)),
                PollFailure::RetryAfterBackoff,
                "errno {errno} must not end the listener"
            );
        }
        assert_eq!(
            poll_failure(&io::Error::from(io::ErrorKind::Interrupted)),
            PollFailure::RetryImmediately
        );
        for errno in [libc::EBADF, libc::EINVAL, libc::EFAULT] {
            assert_eq!(
                poll_failure(&io::Error::from_raw_os_error(errno)),
                PollFailure::TearDown,
                "errno {errno} names an unusable descriptor"
            );
        }
    }

    #[test]
    fn a_handover_token_is_private_single_use_and_validated() {
        let dir = test_dir("token");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let nonce = 0x0123_4567_89ab_cdef;
        let path = token_path(&dir, nonce);
        write_private_file(&path, b"0123-4567-abcd").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            take_activation_token(&dir, nonce).as_deref(),
            Some("0123-4567-abcd")
        );
        assert!(!path.exists(), "a token is consumed once");
        assert_eq!(take_activation_token(&dir, nonce), None);

        // Junk in the file must not become a protocol argument, and must not
        // stay behind either: the next request has the same nonce only if the
        // pid and clock collide, so the file is swept by its own name.
        for junk in [
            Vec::new(),
            b"with\ncontrol".to_vec(),
            vec![b'a'; MAX_TOKEN_BYTES + 1],
        ] {
            let path = token_path(&dir, nonce);
            write_private_file(&path, &junk).unwrap();
            assert_eq!(take_activation_token(&dir, nonce), None);
            assert!(!path.exists());
        }

        // A nonce names one launch only.
        let path = token_path(&dir, nonce);
        write_private_file(&path, b"other-launch").unwrap();
        assert_eq!(take_activation_token(&dir, nonce ^ 1), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_handover_is_only_successful_on_an_answer_to_its_own_request() {
        let dir = test_dir("handover-answer");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join(SOCKET_FILE_NAME);

        // Answer the one request this launch makes with `prefix` and, when
        // `matching` is false, another nonce, the way a confused or hostile
        // peer would.
        fn answer(listener: UnixListener, prefix: &'static str, matching: bool) -> JoinHandle<()> {
            thread::spawn(move || {
                let (mut stream, _peer) = listener.accept().unwrap();
                let deadline = Instant::now() + HANDOFF_DEADLINE;
                let request = read_bounded_until(&mut stream, deadline).unwrap();
                let nonce = parse_message(&request, REQUEST_PREFIX).expect("a request");
                let nonce = if matching { nonce } else { nonce ^ 1 };
                stream.set_nonblocking(false).unwrap();
                stream
                    .write_all(encode_message(prefix, nonce).as_bytes())
                    .unwrap();
                stream.flush().unwrap();
            })
        }

        fn bind(socket: &Path) -> UnixListener {
            let _ = fs::remove_file(socket);
            let listener = UnixListener::bind(socket).unwrap();
            fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).unwrap();
            listener
        }

        let deadline = || Instant::now() + HANDOFF_DEADLINE;

        let server = answer(bind(&socket), RESPONSE_PREFIX, true);
        assert!(matches!(
            activate_existing(&dir, &socket, deadline()),
            Ok(true)
        ));
        server.join().unwrap();

        // A refusal is understood but is not this build's answer: only an
        // instance running the older coordinator sends it.
        let server = answer(bind(&socket), REJECT_PREFIX, true);
        assert!(matches!(
            activate_existing(&dir, &socket, deadline()),
            Ok(false)
        ));
        server.join().unwrap();

        // An answer to a different request proves nothing about this one.
        let server = answer(bind(&socket), RESPONSE_PREFIX, false);
        assert!(activate_existing(&dir, &socket, deadline()).is_err());
        server.join().unwrap();

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn activation_tokens_and_token_files_reject_symlinks() {
        let dir = test_dir("token-links");
        let nonce = 7;
        let path = token_path(&dir, nonce);
        let target = dir.join("target");
        fs::write(&target, b"secret").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(write_private_file(&path, b"t").is_err());
        assert!(read_private_file(&path, MAX_TOKEN_BYTES).is_err());
        assert!(take_activation_token(&dir, nonce).is_none());
        assert!(!path.exists(), "the link itself is removed, not its target");
        assert_eq!(fs::read(&target).unwrap(), b"secret");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_token_files_are_swept_without_touching_anything_else() {
        let dir = test_dir("token-sweep");
        let stale = token_path(&dir, 1);
        let stale_other = token_path(&dir, 2);
        write_private_file(&stale, b"a").unwrap();
        write_private_file(&stale_other, b"b").unwrap();
        let socket = dir.join(SOCKET_FILE_NAME);
        let lock = dir.join(LOCK_FILE_NAME);
        fs::write(&socket, b"").unwrap();
        fs::write(&lock, b"").unwrap();

        remove_stale_token_files(&dir);
        assert!(!stale.exists());
        assert!(!stale_other.exists());
        assert!(socket.exists() && lock.exists(), "only tokens are swept");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_printable_bounded_tokens_travel_between_processes() {
        assert_eq!(sanitized_token("a1b2c3d4").as_deref(), Some("a1b2c3d4"));
        assert_eq!(sanitized_token(""), None);
        assert_eq!(sanitized_token("line\nbreak"), None);
        assert_eq!(sanitized_token("nul\0byte"), None);
        assert_eq!(sanitized_token(&"x".repeat(MAX_TOKEN_BYTES + 1)), None);
        assert!(sanitized_token(&"x".repeat(MAX_TOKEN_BYTES)).is_some());
    }

    #[test]
    fn stale_socket_is_removed_only_after_refused_connect() {
        let dir = test_dir("stale-socket");
        let socket = dir.join(SOCKET_FILE_NAME);
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(remove_stale_socket(&socket).is_err());
        assert!(socket.exists());
        drop(listener);

        // The stale case uses a socket that was bound but never listened on.
        // Dropping a real listener is not a deterministic "stale" fixture: any
        // test in this process that spawns a child duplicates every open
        // descriptor between fork and exec (CLOEXEC only acts at exec), so the
        // "dropped" listener can still accept for that instant.
        let stale = dir.join("stale.sock");
        bind_without_listening(&stale);
        fs::set_permissions(&stale, fs::Permissions::from_mode(0o600)).unwrap();
        remove_stale_socket(&stale).unwrap();
        assert!(!stale.exists());
        let _ = fs::remove_dir_all(dir);
    }

    /// Create a socket file whose socket refuses every connection.
    fn bind_without_listening(path: &Path) {
        let socket = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        rustix::net::bind(&socket, &SocketAddrUnix::new(path).unwrap()).unwrap();
    }

    #[test]
    fn advisory_lock_survives_pid_record_reuse_checks() {
        let dir = test_dir("lock");
        let path = dir.join(LOCK_FILE_NAME);
        let first = open_lock_file(&path).unwrap();
        assert!(try_acquire_lock(&first).unwrap());
        assert_eq!(first.metadata().unwrap().mode() & 0o777, 0o600);
        let second = open_lock_file(&path).unwrap();
        assert!(!try_acquire_lock(&second).unwrap());
        // Closing alone releases the lock only once no copy of the descriptor
        // is left, and a parallel test that spawns a child has one between fork
        // and exec.
        first.unlock().unwrap();
        drop(first);
        assert!(try_acquire_lock(&second).unwrap());

        let pid = std::process::id();
        let start_ticks = super::super::linux_proc_start_ticks(pid).unwrap();
        let live = LockRecord { pid, start_ticks };
        assert!(lock_record_is_live(live));
        assert!(!lock_record_is_live(LockRecord {
            pid,
            start_ticks: start_ticks + 1,
        }));
        assert!(!lock_record_is_live(LockRecord {
            pid: u32::MAX,
            start_ticks,
        }));
        assert_eq!(
            parse_lock_record(&format!(
                "{LOCK_RECORD_HEADER}\npid={pid}\nstart_ticks={start_ticks}\n"
            )),
            Some(live)
        );
        drop(second);
        let _ = fs::remove_dir_all(dir);
    }
}
