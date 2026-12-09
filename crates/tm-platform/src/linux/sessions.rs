//! Login sessions and their process association.
//!
//! Session enumeration uses `loginctl` only when systemd is the running
//! service manager. Disconnect/logoff controls remain unavailable: safely
//! terminating a session is not a read-only metadata operation. Per-process
//! session IDs come from the same validated cgroup read used by
//! `desktop_session`, so the collector does not reread procfs for them.

use super::launch;
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tm_core::error::{Result, TmError};
use tm_core::model::{UserSession, UserSessionState};

const LOGINCTL_DEADLINE: Duration = Duration::from_secs(3);
const LISTING_RETRY: Duration = Duration::from_secs(30);

/// The retry deadline of the last failed listing and the diagnostic that
/// caused it. Keeping the detail with the deadline lets the retry window report
/// the real failure instead of only that it is still cooling down.
#[derive(Debug)]
struct ListingState {
    retry_after: Option<Instant>,
    last_failure: Option<String>,
}

static LISTING_STATE: Mutex<ListingState> = Mutex::new(ListingState {
    retry_after: None,
    last_failure: None,
});

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionListRow {
    id: u32,
    user: String,
}

#[derive(Debug, Default)]
struct SessionProperties {
    name: Option<String>,
    state: Option<String>,
    timestamp_monotonic_us: Option<u64>,
    class: Option<String>,
}

/// Whether a logind session class is a user's service manager rather than a
/// login. systemd 256+ registers `user@UID.service` as its own session of class
/// `manager` (`manager-early` for lingering users); listing it would show the
/// same user twice, once for the login and once for the manager.
fn is_manager_class(class: Option<&str>) -> bool {
    matches!(class, Some("manager" | "manager-early"))
}

/// The session a user's service-manager processes belong to: logind's display
/// session for that user, the record `sd_uid_get_display()` reads.
///
/// Processes under `user@UID.service` (most of a modern desktop: portals,
/// D-Bus activated services, apps started through systemd) live outside any
/// `session-N.scope`, so without this they would count toward no session and
/// the Users page would show the user with only the few processes in the
/// login scope. `None` when the user has no display session or the record is
/// unreadable — the process then stays unattributed rather than guessed.
pub(super) fn display_session_for_uid(uid: u32) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/run/systemd/users/{uid}")).ok()?;
    parse_user_display(&text)
}

fn parse_user_display(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|line| line.strip_prefix("DISPLAY="))
        .and_then(|value| value.trim().parse().ok())
}

/// Whether this host can enumerate logind sessions at all.
///
/// This is a capability answer, so it must not fold in the retry cooldown: a
/// single failed `loginctl` run would otherwise claim the platform cannot do
/// sessions and blank the unrelated per-process Session column that the
/// collector derives from systemd cgroups.
pub fn available() -> bool {
    Path::new("/run/systemd/system").is_dir()
        && Path::new("/run/dbus/system_bus_socket").exists()
        && loginctl_path().is_some()
}

pub fn list_sessions() -> Result<Vec<UserSession>> {
    if !available() {
        return Err(TmError::Unsupported("user sessions (systemd/loginctl)"));
    }
    if !listing_available(Instant::now()) {
        let last_failure = lock_listing_state().last_failure.clone();
        return Err(TmError::platform(
            "loginctl list-sessions",
            cooldown_message(last_failure.as_deref()),
        ));
    }
    let loginctl = loginctl_path().ok_or(TmError::Unsupported("user sessions (loginctl path)"))?;
    let deadline = Instant::now() + LOGINCTL_DEADLINE;
    let output = run_loginctl(
        &loginctl,
        &["list-sessions", "--no-legend", "--no-pager"],
        deadline,
    )
    .map_err(|error| {
        let detail = error.to_string();
        note_listing_failure(&detail);
        TmError::platform("loginctl list-sessions", detail)
    })?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        note_listing_failure(&detail);
        return Err(TmError::platform("loginctl list-sessions", detail));
    }
    note_listing_success();

    let rows = parse_session_list(&String::from_utf8_lossy(&output.stdout));
    let boot_epoch_s = super::boot_time_s();
    let ids: Vec<u32> = rows.iter().map(|row| row.id).collect();
    let mut shown = show_sessions(&loginctl, &ids, deadline);
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        // A session can disappear between list-sessions and show-session.
        // Keep the stable list fields and report its state as unknown rather
        // than dropping a real session or failing the entire page.
        let properties = match shown.remove(&row.id) {
            Some(properties) => properties,
            // loginctl stops at a session it no longer knows, which costs the
            // ones after it their properties, so those are asked one by one.
            None if Instant::now() < deadline => show_sessions(&loginctl, &[row.id], deadline)
                .remove(&row.id)
                .unwrap_or_default(),
            None => SessionProperties::default(),
        };
        if is_manager_class(properties.class.as_deref()) {
            continue;
        }
        let user = properties
            .name
            .filter(|name| !name.is_empty())
            .unwrap_or(row.user);
        if user.is_empty() {
            continue;
        }
        out.push(UserSession {
            id: row.id,
            user,
            domain: None,
            state: properties
                .state
                .as_deref()
                .map(map_state)
                .unwrap_or(UserSessionState::Unknown),
            logon_epoch_s: logon_epoch_s(boot_epoch_s, properties.timestamp_monotonic_us),
            mem_bytes: 0,
            process_count: 0,
        });
    }
    Ok(out)
}

/// One `--property` per field: current loginctl treats a comma list as ONE
/// (unknown) property name and prints nothing at all, which left every
/// session's state, logon time and class unread.
const SHOW_SESSION_PROPERTIES: [&str; 5] = [
    "--property=Id",
    "--property=Name",
    "--property=State",
    "--property=TimestampMonotonic",
    "--property=Class",
];

/// The properties of every session in `ids` that loginctl still knows, from one
/// process instead of one per session.
fn show_sessions(
    loginctl: &Path,
    ids: &[u32],
    deadline: Instant,
) -> HashMap<u32, SessionProperties> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
    let mut arguments = vec!["show-session", "--no-pager"];
    arguments.extend(SHOW_SESSION_PROPERTIES);
    arguments.extend(ids.iter().map(String::as_str));
    // The exit status is not consulted: one session that ended since the listing
    // fails the whole run, while every block printed is still a complete answer
    // that names its own session.
    run_loginctl(loginctl, &arguments, deadline)
        .map(|output| parse_sessions(&String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default()
}

/// `loginctl show-session` output: one `Key=Value` block per session, separated
/// by blank lines, each carrying its `Id=`.
fn parse_sessions(text: &str) -> HashMap<u32, SessionProperties> {
    text.split("\n\n")
        .filter_map(|block| {
            let id = block
                .lines()
                .find_map(|line| line.strip_prefix("Id="))?
                .trim()
                .parse()
                .ok()?;
            Some((id, parse_session_properties(block)))
        })
        .collect()
}

fn run_loginctl(loginctl: &Path, args: &[&str], deadline: Instant) -> std::io::Result<Output> {
    let mut child = Command::new(loginctl)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    // The output is drained under the same deadline as the exit: a process that
    // inherited these pipes would otherwise block the read past it.
    let result = launch::wait_with_output(&mut child, deadline, "loginctl");
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn lock_listing_state() -> std::sync::MutexGuard<'static, ListingState> {
    LISTING_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn listing_available(now: Instant) -> bool {
    listing_retry_available(lock_listing_state().retry_after, now)
}

fn listing_retry_available(retry_after: Option<Instant>, now: Instant) -> bool {
    retry_after.is_none_or(|retry_after| now >= retry_after)
}

/// The error a request inside the retry window answers with. The last real
/// diagnostic is appended when there is one: the whole point of the window is
/// to stop respawning a failing `loginctl`, not to hide why it failed.
fn cooldown_message(last_failure: Option<&str>) -> String {
    match last_failure
        .map(str::trim)
        .filter(|detail| !detail.is_empty())
    {
        Some(detail) => {
            format!("a recent loginctl failure is still cooling down; last failure: {detail}")
        }
        None => "a recent loginctl failure is still cooling down".to_string(),
    }
}

fn note_listing_failure(detail: &str) {
    let mut state = lock_listing_state();
    state.retry_after = Some(Instant::now() + LISTING_RETRY);
    state.last_failure = Some(detail.to_string());
}

fn note_listing_success() {
    let mut state = lock_listing_state();
    state.retry_after = None;
    state.last_failure = None;
}

fn parse_session_list(text: &str) -> Vec<SessionListRow> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_ascii_whitespace().collect();
            let id = fields.first()?.parse().ok()?;
            Some(SessionListRow {
                id,
                user: fields.get(2).copied().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

fn parse_session_properties(text: &str) -> SessionProperties {
    let mut out = SessionProperties::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key {
            "Name" => out.name = Some(value.to_string()),
            "State" => out.state = Some(value.to_string()),
            "TimestampMonotonic" => out.timestamp_monotonic_us = value.parse().ok(),
            "Class" => out.class = Some(value.to_string()),
            _ => {}
        }
    }
    out
}

fn map_state(state: &str) -> UserSessionState {
    match state {
        "active" => UserSessionState::Active,
        "online" => UserSessionState::Connected,
        "offline" => UserSessionState::Disconnected,
        "closing" => UserSessionState::Down,
        _ => UserSessionState::Unknown,
    }
}

fn logon_epoch_s(boot_epoch_s: Option<u64>, monotonic_us: Option<u64>) -> Option<i64> {
    let boot = i64::try_from(boot_epoch_s?).ok()?;
    let monotonic_us = monotonic_us.filter(|micros| *micros > 0)?;
    let elapsed = i64::try_from(monotonic_us.checked_div(1_000_000)?).ok()?;
    boot.checked_add(elapsed)
}

/// `loginctl` at a trusted absolute path.
///
/// The caller executes this binary, so it is held to the same policy as
/// `systemctl` and `pkexec`: a canonical absolute path whose every ancestor is
/// root-owned and not group/other writable. A root-owned but writable tool, or
/// one reachable through a writable directory, is refused instead of run.
fn loginctl_path() -> Option<std::path::PathBuf> {
    // Same candidate list, and therefore the same NixOS profile paths, as the
    // `systemctl` resolver: one list keeps the two probes from disagreeing about
    // which systemd tools this host has.
    super::services::trusted_system_tool("loginctl").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_show_answers_every_session_it_names() {
        let sessions = parse_sessions(
            "Id=3\nName=ann\nTimestampMonotonic=10\nClass=user\nState=active\n\n\
             Id=c1\nName=greeter\n\n\
             Id=7\nName=bob\nClass=manager\nState=online\n",
        );
        assert_eq!(sessions.len(), 2, "{sessions:?}");
        assert_eq!(sessions[&3].name.as_deref(), Some("ann"));
        assert_eq!(sessions[&3].timestamp_monotonic_us, Some(10));
        assert_eq!(sessions[&7].class.as_deref(), Some("manager"));
        assert!(parse_sessions("").is_empty());
    }

    /// systemd 256+ lists the user's service manager as session class
    /// `manager`; it must neither appear as a second row for the same user nor
    /// leave the manager's processes unattributed.
    #[test]
    fn manager_sessions_are_hidden_and_their_processes_join_the_display_session() {
        assert!(is_manager_class(Some("manager")));
        assert!(is_manager_class(Some("manager-early")));
        assert!(!is_manager_class(Some("user")));
        assert!(
            !is_manager_class(None),
            "an older logind without Class keeps the row"
        );
        let properties = parse_session_properties("Name=alice\nClass=manager\n");
        assert_eq!(properties.class.as_deref(), Some("manager"));

        let record = "# This is private data. Do not parse.\nNAME=alice\nDISPLAY=2\nSESSIONS=3 2\n";
        assert_eq!(parse_user_display(record), Some(2));
        assert_eq!(parse_user_display("NAME=alice\nSESSIONS=3\n"), None);
    }

    #[test]
    fn session_list_parses_ids_and_users() {
        let rows = parse_session_list(
            "\
 12 1000 julian seat0 tty2
  3 0 root - -
",
        );
        assert_eq!(
            rows,
            vec![
                SessionListRow {
                    id: 12,
                    user: "julian".into(),
                },
                SessionListRow {
                    id: 3,
                    user: "root".into(),
                },
            ]
        );
    }

    #[test]
    fn show_session_fields_map_to_user_session() {
        let properties = parse_session_properties(
            "\
Name=julian@example.test
State=online
TimestampMonotonic=1234567890
",
        );
        assert_eq!(properties.name.as_deref(), Some("julian@example.test"));
        assert_eq!(properties.state.as_deref(), Some("online"));
        assert_eq!(properties.timestamp_monotonic_us, Some(1_234_567_890));
    }

    #[test]
    fn logind_states_map_to_the_shared_model_without_guessing() {
        assert_eq!(map_state("active"), UserSessionState::Active);
        assert_eq!(map_state("online"), UserSessionState::Connected);
        assert_eq!(map_state("offline"), UserSessionState::Disconnected);
        assert_eq!(map_state("closing"), UserSessionState::Down);
        assert_eq!(map_state("something-new"), UserSessionState::Unknown);
    }

    #[test]
    fn logon_time_is_boot_time_plus_monotonic_seconds() {
        assert_eq!(
            logon_epoch_s(Some(1_700_000_000), Some(12_345_678)),
            Some(1_700_000_012)
        );
        assert_eq!(logon_epoch_s(Some(1_700_000_000), Some(0)), None);
        assert_eq!(logon_epoch_s(None, Some(1)), None);
    }

    #[test]
    fn failed_session_listing_has_a_bounded_retry_window() {
        let now = Instant::now();
        assert!(listing_retry_available(None, now));
        assert!(!listing_retry_available(Some(now + LISTING_RETRY), now));
        assert!(listing_retry_available(Some(now), now));
        assert_eq!(
            cooldown_message(None),
            "a recent loginctl failure is still cooling down"
        );
        assert_eq!(
            cooldown_message(Some("Failed to connect to bus: No such file")),
            "a recent loginctl failure is still cooling down; last failure: \
             Failed to connect to bus: No such file"
        );
        assert_eq!(
            cooldown_message(Some("   ")),
            cooldown_message(None),
            "a blank diagnostic must not add an empty suffix"
        );
    }

    #[test]
    fn command_runner_enforces_its_absolute_deadline() {
        let started = Instant::now();
        let error = run_loginctl(
            Path::new("/bin/sh"),
            &["-c", "while :; do :; done"],
            started + Duration::from_millis(100),
        )
        .expect_err("the busy child must hit the deadline");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// The helper's output is bounded by the same deadline as its exit. The
    /// child here exits at once, but the `sleep` it left behind keeps the
    /// inherited pipes open, which a plain read-to-EOF would wait out.
    #[test]
    fn a_pipe_held_open_by_a_leftover_process_still_hits_the_deadline() {
        let started = Instant::now();
        let error = run_loginctl(
            Path::new("/bin/sh"),
            &["-c", "sleep 1 & exec sleep 0.05"],
            started + Duration::from_millis(200),
        )
        .expect_err("the held pipe must hit the deadline");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
