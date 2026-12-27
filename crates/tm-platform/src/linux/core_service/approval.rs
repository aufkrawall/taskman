//! Which requests need the user's approval, and asking polkit for it.
//!
//! Being an enrolled user running the installed GUI is not proof that the user
//! wants something: any program of that user can start the GUI and speak through
//! it. So the broker only does on its own authority what the user may do anyway,
//! or what merely reads. Everything else is put to polkit, which decides by the
//! administrator's rules and, where they say so, asks for a password.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags};
use tm_core::error::{Result, TmError};

use super::super::{
    process_dump, process_tree, read_proc_start_ticks, services, sys, verify_process_identity,
};
use super::server::{error_response, mutation_target_refusal, service_unit_refusal};
use crate::linux_core_service::{
    APPROVAL_DEADLINE_MS, ActionRequest, PeerCredentials, Refusal, Request, Response, ServiceVerb,
};

/// systemd's own action for starting and stopping units, so the rules an
/// administrator wrote for `systemctl` hold here too.
const MANAGE_UNITS: &str = "org.freedesktop.systemd1.manage-units";
/// Declared in `packaging/linux/io.github.aufkrawall.taskman.policy`.
const MANAGE_PROCESSES: &str = "io.github.aufkrawall.taskman.manage-processes";
const DUMP_PROCESS: &str = "io.github.aufkrawall.taskman.dump-process";

const PTRACE_SCOPE: &str = "/proc/sys/kernel/yama/ptrace_scope";

/// What has to happen before a request is served.
#[derive(Debug)]
pub(super) enum Step {
    Serve,
    Ask(Question),
    Refuse(Response),
}

/// One polkit check.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Question {
    action: &'static str,
    /// Shown by the authentication dialog, and available to polkit rules.
    details: Vec<(&'static str, String)>,
}

pub(super) fn step_for(peer: &PeerCredentials, request: &Request) -> Step {
    // Root needs nobody's permission.
    if peer.uid == 0 {
        return Step::Serve;
    }
    match request {
        Request::Action { action } => action_step(peer, action),
        Request::CreateProcessDump { pid, .. } => dump_step(peer.uid, *pid),
        _ => Step::Serve,
    }
}

fn action_step(peer: &PeerCredentials, action: &ActionRequest) -> Step {
    let (pid, start_ticks, tree, verb) = match action {
        ActionRequest::Service { unit, verb } => {
            return match service_unit_refusal(unit) {
                Some(refusal) => Step::Refuse(refusal),
                None => Step::Ask(service_question(unit, *verb)),
            };
        }
        ActionRequest::Kill {
            pid,
            start_ticks,
            tree,
            ..
        } => (*pid, *start_ticks, *tree, "end"),
        ActionRequest::Suspend { pid, start_ticks } => (*pid, *start_ticks, false, "suspend"),
        ActionRequest::Resume { pid, start_ticks } => (*pid, *start_ticks, false, "resume"),
        ActionRequest::SetPriority {
            pid, start_ticks, ..
        } => (*pid, *start_ticks, false, "change the priority of"),
        ActionRequest::SetAffinity {
            pid, start_ticks, ..
        } => (*pid, *start_ticks, false, "change the CPU affinity of"),
        ActionRequest::SetEfficiencyMode {
            pid, start_ticks, ..
        } => (*pid, *start_ticks, false, "change the efficiency mode of"),
    };
    if let Some(refusal) = mutation_target_refusal(pid, peer.pid) {
        return Step::Refuse(refusal);
    }
    match all_owned_by(peer.uid, pid, start_ticks, tree) {
        Ok(true) => Step::Serve,
        Ok(false) => Step::Ask(process_question(MANAGE_PROCESSES, verb, pid)),
        Err(error) => Step::Refuse(error_response(error)),
    }
}

/// A user's own programs may normally not read each other's memory where Yama
/// restricts `ptrace`, so the broker does not lift that without being told to.
fn dump_step(uid: u32, pid: u32) -> Step {
    if let Err(error) = process_dump::check_same_uid_dumpable(pid, uid) {
        return Step::Refuse(Response::error(Refusal::Rejected, error.to_string()));
    }
    match dump_action(std::fs::read_to_string(PTRACE_SCOPE)) {
        None => Step::Serve,
        Some(action) => Step::Ask(process_question(action, "write a memory dump of", pid)),
    }
}

/// Scope 1 keeps a user's programs apart, which that user may lift. Scope 2
/// reserves `ptrace` for administrators. An unreadable setting counts as strict.
fn dump_action(scope: io::Result<String>) -> Option<&'static str> {
    match scope {
        Ok(text) => match text.trim() {
            "0" => None,
            "1" => Some(DUMP_PROCESS),
            _ => Some(MANAGE_PROCESSES),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(MANAGE_PROCESSES),
    }
}

/// Whether every process the action would reach runs entirely as `uid`.
fn all_owned_by(uid: u32, pid: u32, start_ticks: i64, tree: bool) -> Result<bool> {
    if !owned_by(uid, pid, start_ticks)? {
        return Ok(false);
    }
    if !tree {
        return Ok(true);
    }
    for (child, child_start) in process_tree::descendant_generations(pid, start_ticks)? {
        match owned_by(uid, child, child_start) {
            Ok(true) | Err(TmError::ProcessNotFound { .. }) => {}
            Ok(false) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Real, effective, saved and filesystem uid all have to match: a setuid
/// program keeps the user's real uid.
fn owned_by(uid: u32, pid: u32, start_ticks: i64) -> Result<bool> {
    verify_process_identity(pid, Some(start_ticks))?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            TmError::ProcessNotFound { pid }
        } else {
            TmError::platform("read /proc/pid/status", error.to_string())
        }
    })?;
    verify_process_identity(pid, Some(start_ticks))?;
    Ok(status_uids(&status).is_some_and(|uids| uids.iter().all(|&found| found == uid)))
}

fn status_uids(status: &str) -> Option<[u32; 4]> {
    let line = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    let mut fields = line.split_whitespace().map(|field| field.parse().ok());
    let mut next = || fields.next().flatten();
    Some([next()?, next()?, next()?, next()?])
}

fn service_question(unit: &str, verb: ServiceVerb) -> Question {
    let verb = match verb {
        ServiceVerb::Start => "start",
        ServiceVerb::Stop => "stop",
        ServiceVerb::Restart => "restart",
    };
    Question {
        action: MANAGE_UNITS,
        // `unit` and `verb` are the names systemd passes, so rules written for
        // `systemctl` match. The unit name was validated and is plain text.
        details: vec![
            ("unit", unit.to_string()),
            ("verb", verb.to_string()),
            (
                "polkit.message",
                format!("Authentication is required to {verb} {unit}."),
            ),
        ],
    }
}

fn process_question(action: &'static str, verb: &str, pid: u32) -> Question {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    let name = plain_name(&name);
    Question {
        action,
        details: vec![
            ("pid", pid.to_string()),
            ("program", name.clone()),
            (
                "polkit.message",
                format!("Authentication is required to {verb} process {pid} ({name})."),
            ),
        ],
    }
}

/// A process picks its own name, so nothing in it may read as markup or as one
/// of polkit's `$(...)` placeholders in the dialog.
fn plain_name(name: &str) -> String {
    let name: String = name
        .trim_end_matches('\n')
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ' | ':' | '/') {
                c
            } else {
                '?'
            }
        })
        .collect();
    if name.trim().is_empty() {
        "unknown".into()
    } else {
        name
    }
}

/// Put `question` to polkit and wait for the answer.
///
/// The wait ends early when the client goes away or the service stops: an
/// approval nobody is waiting for any more must not start anything.
pub(super) fn ask(
    question: &Question,
    peer: &PeerCredentials,
    client: &UnixStream,
    stop: BorrowedFd<'_>,
) -> std::result::Result<(), Response> {
    let refused = |detail: &str| Response::error(Refusal::NotAuthorized, detail);
    let started = read_proc_start_ticks(peer.pid)
        .map_err(|_| refused("the requesting process is no longer running"))?;
    let pkcheck = services::trusted_system_tool("pkcheck")
        .map_err(|_| refused("this needs approval through polkit, which is not installed"))?;
    let mut command = Command::new(pkcheck);
    command
        .arg("--action-id")
        .arg(question.action)
        .arg("--process")
        .arg(format!("{},{started},{}", peer.pid, peer.uid))
        .arg("--allow-user-interaction")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (key, value) in &question.details {
        command.arg("--detail").arg(key).arg(value);
    }
    let mut child = command
        .spawn()
        .map_err(|error| refused(&format!("polkit could not be asked: {error}")))?;
    let deadline = Instant::now() + Duration::from_millis(APPROVAL_DEADLINE_MS);
    if let Err(detail) = wait_for_answer(&child, client, stop, deadline) {
        // polkit withdraws its dialog when the process that asked disappears.
        let _ = child.kill();
        let _ = child.wait();
        return Err(refused(detail));
    }
    // It has exited and starts no processes, so nothing keeps the pipe open.
    let output = child
        .wait_with_output()
        .map_err(|error| refused(&format!("polkit's answer could not be read: {error}")))?;
    match output.status.code() {
        Some(0) => Ok(()),
        code => {
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            tracing::info!(
                action = question.action,
                peer_uid = peer.uid,
                ?code,
                diagnostic = diagnostic.trim(),
                "polkit did not approve a request"
            );
            Err(refused(denial(code)))
        }
    }
}

/// `pkcheck` documents these exit codes.
fn denial(code: Option<i32>) -> &'static str {
    match code {
        Some(1) => "polkit did not authorize this",
        Some(2) => {
            "this needs an administrator's approval, and no polkit authentication agent is \
             running in this session to ask for it"
        }
        Some(3) => "the authentication dialog was dismissed",
        _ => "polkit could not decide whether this is allowed",
    }
}

fn wait_for_answer(
    child: &Child,
    client: &UnixStream,
    stop: BorrowedFd<'_>,
    deadline: Instant,
) -> std::result::Result<(), &'static str> {
    let Some(exited) = sys::exit_descriptor(child.id()) else {
        return Err("the kernel offers no way to wait for polkit's answer");
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("nobody answered the authentication dialog in time");
        }
        let mut polled = [
            // No event is asked for: a hang-up is always reported.
            PollFd::new(client, PollFlags::empty()),
            PollFd::from_borrowed_fd(stop, PollFlags::IN),
            PollFd::from_borrowed_fd(exited.as_fd(), PollFlags::IN),
        ];
        match sys::poll(&mut polled, Some(remaining)) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("waiting for polkit's answer failed"),
        }
        let [client, stop, exited] = polled.map(|entry| !entry.revents().is_empty());
        if client {
            return Err("the requesting window is gone");
        }
        if stop {
            return Err("the service is stopping");
        }
        if exited {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> PeerCredentials {
        PeerCredentials {
            // Not this process, which the mutation guards refuse.
            pid: std::os::unix::process::parent_id(),
            uid: 4_000_000_001,
            gid: 4_000_000_001,
        }
    }

    fn sleeper() -> (Child, i64) {
        let child = Command::new("sleep").arg("30").spawn().expect("sleep");
        let start = read_proc_start_ticks(child.id()).expect("start ticks");
        (child, start)
    }

    fn suspend(pid: u32, start_ticks: i64) -> Request {
        Request::Action {
            action: ActionRequest::Suspend { pid, start_ticks },
        }
    }

    /// The service would otherwise start any unit, `debug-shell.service`
    /// included, for whatever runs as an enrolled user.
    #[test]
    fn service_control_is_always_put_to_systemds_own_polkit_action() {
        let request = Request::Action {
            action: ActionRequest::Service {
                unit: "debug-shell.service".into(),
                verb: ServiceVerb::Start,
            },
        };
        let Step::Ask(question) = step_for(&peer(), &request) else {
            panic!("service control must need approval");
        };
        assert_eq!(question.action, MANAGE_UNITS);
        assert!(
            question
                .details
                .contains(&("unit", "debug-shell.service".into()))
        );
        assert!(question.details.contains(&("verb", "start".into())));
        let root = PeerCredentials { uid: 0, ..peer() };
        assert!(matches!(step_for(&root, &request), Step::Serve));
    }

    #[test]
    fn only_the_users_own_processes_change_without_approval() {
        let (mut child, start) = sleeper();
        let own_uid = rustix::process::getuid().as_raw();
        let request = suspend(child.id(), start);
        let foreign = step_for(&peer(), &request);
        let own = all_owned_by(own_uid, child.id(), start, true);
        let stale = step_for(&peer(), &suspend(child.id(), start + 1));
        let _ = child.kill();
        let _ = child.wait();

        let Step::Ask(question) = foreign else {
            panic!("another user's process must need approval: {foreign:?}");
        };
        assert_eq!(question.action, MANAGE_PROCESSES);
        assert!(own.expect("own process is readable"));
        assert!(matches!(stale, Step::Refuse(_)));
    }

    #[test]
    fn a_setuid_program_does_not_count_as_the_users_own() {
        let uids = |line: &str| status_uids(&format!("Name:\tx\n{line}\nGid:\t1\t1\t1\t1\n"));
        assert_eq!(
            uids("Uid:\t1000\t0\t0\t0"),
            Some([1000, 0, 0, 0]),
            "the effective uid has to be compared too"
        );
        assert_eq!(uids("Uid:\t1000\t1000"), None);
        assert_eq!(status_uids("Name:\tx\n"), None);
    }

    #[test]
    fn a_dump_needs_approval_wherever_the_kernel_restricts_ptrace() {
        let scope = |text: &str| dump_action(Ok(text.to_string()));
        assert_eq!(scope("0\n"), None);
        assert_eq!(scope("1\n"), Some(DUMP_PROCESS));
        assert_eq!(scope("2\n"), Some(MANAGE_PROCESSES));
        assert_eq!(scope("what"), Some(MANAGE_PROCESSES));
        assert_eq!(dump_action(Err(io::ErrorKind::NotFound.into())), None);
        assert_eq!(
            dump_action(Err(io::ErrorKind::PermissionDenied.into())),
            Some(MANAGE_PROCESSES)
        );
    }

    #[test]
    fn a_process_name_cannot_add_markup_or_placeholders_to_the_dialog() {
        assert_eq!(plain_name("kworker/0:1\n"), "kworker/0:1");
        assert_eq!(plain_name("<b>$(unit)</b>"), "?b???unit??/b?");
        assert_eq!(plain_name("\n"), "unknown");
    }

    #[test]
    fn a_pending_question_ends_when_the_client_leaves_or_the_service_stops() {
        let far = Instant::now() + Duration::from_secs(20);
        let (stop_read, stop_write) = rustix::pipe::pipe().expect("pipe");
        let (client, other_end) = UnixStream::pair().expect("socket pair");
        let (mut child, _) = sleeper();

        drop(other_end);
        let gone = wait_for_answer(&child, &client, stop_read.as_fd(), far);
        let (client, _other_end) = UnixStream::pair().expect("socket pair");
        rustix::io::write(&stop_write, &[1]).expect("wake");
        let stopping = wait_for_answer(&child, &client, stop_read.as_fd(), far);
        let expired = wait_for_answer(&child, &client, stop_read.as_fd(), Instant::now());
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(gone, Err("the requesting window is gone"));
        assert_eq!(stopping, Err("the service is stopping"));
        assert!(expired.is_err());
        assert!(Instant::now() < far, "none of these may wait for the child");
    }
}
