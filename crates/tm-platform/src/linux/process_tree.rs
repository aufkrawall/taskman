//! Identity-checked Linux process-tree termination.
//!
//! `/proc` parent links identify a tree only when they are paired with process
//! creation ticks. A recorded PPID can outlive its parent and later name an
//! unrelated process with the recycled PID; descendants are therefore accepted
//! only when they are not older than the process currently reached by the walk.
//!
//! Termination is two-phase. `SIGTERM` asks, [`TERM_GRACE`] bounds the answer,
//! and `SIGKILL` takes whatever is still standing. "End task" promises that the
//! task ends — Windows' `TerminateProcess` is immediate — so a request alone is
//! not enough; a caller that cannot wait, or knows the graceful phase is
//! pointless, asks for [`KillMode::Force`] instead.
//!
//! The walk also reports whether it actually delivered a signal, because a
//! caller may retry the same kill through another identity: see
//! [`kill_process_with_delivery`].

use rustix::process::Signal;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use tm_core::error::Result;

/// How long a graceful attempt waits for its `SIGTERM` before it forces.
///
/// A grace period, not a race fix: a process still standing after it ignored
/// SIGTERM or is stuck, and the action exists precisely to end that process.
/// Two seconds keeps "End task" responsive while leaving an application room to
/// flush a file and quit.
const TERM_GRACE: Duration = Duration::from_secs(2);
/// Poll interval while waiting out [`TERM_GRACE`].
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TreeLink {
    pid: u32,
    parent_pid: u32,
    start_ticks: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Descendant {
    link: TreeLink,
    parent_start_ticks: i64,
}

/// One exact process generation this action signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    pid: u32,
    start_ticks: i64,
}

/// How a termination starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KillMode {
    /// `SIGTERM` first, then `SIGKILL` for every target still alive after
    /// [`TERM_GRACE`].
    Graceful,
    /// `SIGKILL` immediately: nothing gets a chance to flush its data.
    Force,
}

impl KillMode {
    fn first_signal(self) -> Signal {
        match self {
            Self::Graceful => Signal::TERM,
            Self::Force => Signal::KILL,
        }
    }

    pub(super) fn is_force(self) -> bool {
        self == Self::Force
    }
}

/// The exact generations one attempt signals.
struct TerminationTargets {
    root: Target,
    /// Descendants in signal order: every child before its parent.
    descendants: Vec<Descendant>,
}

impl TerminationTargets {
    /// Every target in signal order: descendants child-first, then the root.
    fn all(&self) -> impl Iterator<Item = Target> + '_ {
        self.descendants
            .iter()
            .map(|descendant| Target {
                pid: descendant.link.pid,
                start_ticks: descendant.link.start_ticks,
            })
            .chain([self.root])
    }
}

/// Terminate `pid`, and its descendants when `tree` is set, reporting whether
/// any signal was actually delivered.
///
/// The flag exists for one decision: whether the caller may retry this kill
/// under another identity. The walk signals child-first and can fail halfway —
/// a descendant this user owns receives SIGTERM, a foreign one answers EPERM —
/// so "the walk returned an error" does not mean "nothing happened". Repeating
/// that as root would signal part of the tree twice and act on a tree that has
/// changed since the first attempt, which is exactly the invariant the action
/// surface must not break.
pub(super) fn kill_process_with_delivery(
    pid: u32,
    expected_start_ticks: Option<i64>,
    tree: bool,
    mode: KillMode,
) -> (Result<()>, bool) {
    let mut delivered = false;
    let result = kill_process_tracked(pid, expected_start_ticks, tree, mode, &mut delivered);
    (result, delivered)
}

fn kill_process_tracked(
    pid: u32,
    expected_start_ticks: Option<i64>,
    tree: bool,
    mode: KillMode,
    delivered: &mut bool,
) -> Result<()> {
    let targets = termination_targets(pid, expected_start_ticks, tree)?;
    let first = deliver(&targets, mode.first_signal(), delivered);
    if mode == KillMode::Force {
        return first;
    }
    // Nothing was delivered (a permission this process does not have, an
    // unreachable target): forcing would only repeat the same refusal, and the
    // caller still owes the user that error.
    first?;

    let survivors = survivors_after(targets.all(), TERM_GRACE);
    if survivors.is_empty() {
        return Ok(());
    }
    tracing::debug!(
        root = pid,
        survivors = survivors.len(),
        "SIGTERM did not end every target within the grace period; forcing"
    );
    force(&targets, &survivors, delivered)
}

/// Every process below `pid` that a tree kill would reach, as (pid, start
/// ticks). Nothing is signalled.
pub(super) fn descendant_generations(pid: u32, start_ticks: i64) -> Result<Vec<(u32, i64)>> {
    let targets = termination_targets(pid, Some(start_ticks), true)?;
    Ok(targets
        .descendants
        .iter()
        .map(|descendant| (descendant.link.pid, descendant.link.start_ticks))
        .collect())
}

/// Resolve the generations to signal. Nothing is signalled here.
fn termination_targets(
    pid: u32,
    expected_start_ticks: Option<i64>,
    tree: bool,
) -> Result<TerminationTargets> {
    let start_ticks = expected_start_ticks.ok_or_else(|| {
        tm_core::TmError::platform("kill", "process creation identity unavailable")
    })?;
    let root = Target { pid, start_ticks };
    if !tree {
        // `send_signal_checked` verifies the generation itself, through the
        // pidfd it pins before the `/proc` check.
        return Ok(TerminationTargets {
            root,
            descendants: Vec::new(),
        });
    }
    if pid == 0 {
        return Err(tm_core::TmError::platform("kill", "system process"));
    }
    super::verify_process_identity(pid, Some(start_ticks))?;

    let table = process_table()?;
    let Some(entry) = table.get(&pid) else {
        // Surface a vanished/recycled root as ProcessNotFound; only a live but
        // unreadable root is an inconclusive tree-enumeration failure.
        super::verify_process_identity(pid, Some(start_ticks))?;
        return Err(tm_core::TmError::platform(
            "terminate process tree",
            "could not establish the root process identity",
        ));
    };
    if entry.start_ticks != start_ticks {
        return Err(tm_core::TmError::ProcessNotFound { pid });
    }
    let descendants = descendants(pid, start_ticks, &table);

    // The root must still be the selected process before any descendant is
    // touched. A vanished/reused root aborts the action without guessing.
    super::verify_process_identity(pid, Some(start_ticks))?;

    // `/proc` is not one atomic process table. Re-read each candidate's own
    // identity and its parent generation before any signal. If an ancestor's
    // relation was invalidated, exclude its whole subtree rather than guessing.
    let mut valid_parents = HashSet::from([pid]);
    let mut safe_descendants = Vec::new();
    for descendant in descendants {
        if !valid_parents.contains(&descendant.link.parent_pid) {
            continue;
        }
        if relationship_is_current(&descendant)? {
            valid_parents.insert(descendant.link.pid);
            safe_descendants.push(descendant);
        }
    }

    // BFS puts every parent before its children. Reversing it is child-first:
    // no descendant can keep a parent busy with waiting or shutdown work. The
    // process running the action is never a target, merely because it happens
    // to sit below the selected root — the Windows action contract says so too.
    let descendants = safe_descendants
        .into_iter()
        .rev()
        .filter(|descendant| descendant.link.pid != std::process::id())
        .collect();
    Ok(TerminationTargets { root, descendants })
}

/// Deliver `signal` to every target, child-first, and compose the result.
fn deliver(targets: &TerminationTargets, signal: Signal, delivered: &mut bool) -> Result<()> {
    let mut child_error = None;
    for child in &targets.descendants {
        match child_identity_is_current(child) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                tracing::debug!(
                    child = child.link.pid,
                    error = %error,
                    "tree-kill child identity could not be revalidated"
                );
                child_error.get_or_insert(error);
                continue;
            }
        }
        match super::send_signal_checked(child.link.pid, Some(child.link.start_ticks), signal) {
            // The child received it: from here on this attempt is not a
            // "nothing happened" failure.
            Ok(()) => *delivered = true,
            Err(tm_core::TmError::ProcessNotFound { .. }) => {}
            Err(error) => {
                tracing::debug!(
                    child = child.link.pid,
                    error = %error,
                    "tree-kill child failed"
                );
                child_error.get_or_insert(error);
            }
        }
    }

    let root_result =
        super::send_signal_checked(targets.root.pid, Some(targets.root.start_ticks), signal);
    *delivered |= root_result.is_ok();
    root_result.and(child_error.map_or(Ok(()), Err))
}

/// Wait out `grace` and return the targets that are still running.
///
/// A target is alive while `/proc` still reports its own generation. A zombie
/// counts as gone: it has finished running, `SIGKILL` cannot shorten anything,
/// and only its unreaped task structure is left. An unreadable `/proc` entry is
/// NOT proof of exit, so it stays a survivor and the force phase re-verifies the
/// generation before it signals.
fn survivors_after(targets: impl Iterator<Item = Target>, grace: Duration) -> Vec<Target> {
    let targets: Vec<Target> = targets.collect();
    let deadline = Instant::now() + grace;
    loop {
        let survivors: Vec<Target> = targets
            .iter()
            .copied()
            .filter(|target| !generation_is_gone(*target))
            .collect();
        let now = Instant::now();
        if survivors.is_empty() || now >= deadline {
            return survivors;
        }
        std::thread::sleep(EXIT_POLL_INTERVAL.min(deadline - now));
    }
}

/// `SIGKILL` every survivor that still occupies the generation we recorded.
fn force(targets: &TerminationTargets, survivors: &[Target], delivered: &mut bool) -> Result<()> {
    let mut root_result = Ok(());
    let mut child_error = None;
    for survivor in survivors {
        if survivor.pid == std::process::id() {
            continue;
        }
        match super::send_signal_checked(survivor.pid, Some(survivor.start_ticks), Signal::KILL) {
            Ok(()) => *delivered = true,
            // Gone between the wait and the signal, or the pid now belongs to a
            // different generation: both are the outcome this phase wanted.
            Err(tm_core::TmError::ProcessNotFound { .. }) => {}
            Err(error) => {
                if survivor.pid == targets.root.pid {
                    root_result = Err(error);
                } else {
                    tracing::debug!(
                        child = survivor.pid,
                        error = %error,
                        "tree-kill child could not be forced"
                    );
                    child_error.get_or_insert(error);
                }
            }
        }
    }
    root_result.and(child_error.map_or(Ok(()), Err))
}

/// True once the recorded generation no longer runs.
fn generation_is_gone(target: Target) -> bool {
    match std::fs::read(format!("/proc/{}/stat", target.pid)) {
        Ok(stat) => {
            // A pid that now reports other ticks belongs to another generation:
            // the process we signalled has exited, and its pid was recycled.
            let recycled = super::parse_proc_stat_starttime(&stat)
                .is_some_and(|start_ticks| start_ticks != target.start_ticks);
            recycled || stat_state(&stat) == Some(b'Z')
        }
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Field 3 of a `/proc/<pid>/stat` record, read after the parenthesized `comm`
/// that may itself contain spaces and parentheses.
fn stat_state(stat: &[u8]) -> Option<u8> {
    let after_comm = stat.iter().rposition(|&byte| byte == b')')? + 1;
    stat[after_comm..]
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
}

fn process_table() -> Result<HashMap<u32, TreeLink>> {
    let entries = std::fs::read_dir("/proc").map_err(|error| {
        tm_core::TmError::platform("read /proc", format!("process table: {error}"))
    })?;
    let mut table = HashMap::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            tm_core::TmError::platform(
                "terminate process tree",
                format!("could not enumerate /proc: {error}"),
            )
        })?;
        let Some(pid) = entry.file_name().to_string_lossy().parse::<u32>().ok() else {
            continue;
        };
        let link = match read_tree_link(pid) {
            Ok(Some(link)) => link,
            Ok(None) => {
                // A process that disappeared during the walk is no longer a
                // target. Permission, I/O, and parse failures are different:
                // they mean the tree cannot be proven complete.
                continue;
            }
            Err(error) => return Err(error),
        };
        table.insert(pid, link);
    }
    Ok(table)
}

fn read_tree_link(pid: u32) -> Result<Option<TreeLink>> {
    let path = format!("/proc/{pid}/stat");
    let stat = match std::fs::read(&path) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(tm_core::TmError::platform(
                "terminate process tree",
                format!("{path}: {error}"),
            ));
        }
    };
    parse_tree_link(pid, &stat).map(Some).ok_or_else(|| {
        tm_core::TmError::platform(
            "terminate process tree",
            format!("{path}: malformed process record"),
        )
    })
}

fn parse_tree_link(pid: u32, stat: &[u8]) -> Option<TreeLink> {
    // Field 2 (`comm`) can contain spaces, parentheses, and non-UTF-8 bytes.
    // Split after its final `)` instead of breaking the line on whitespace.
    let after_comm = stat.iter().rposition(|&byte| byte == b')')? + 1;
    let mut fields = stat[after_comm..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|part| !part.is_empty());
    fields.next()?; // field 3: state
    let parent_pid = std::str::from_utf8(fields.next()?)
        .ok()?
        .parse::<u32>()
        .ok()?;
    let start_ticks = std::str::from_utf8(fields.nth(17)?)
        .ok()?
        .parse::<i64>()
        .ok()?;
    Some(TreeLink {
        pid,
        parent_pid,
        start_ticks,
    })
}

fn descendants(
    root: u32,
    root_start_ticks: i64,
    table: &HashMap<u32, TreeLink>,
) -> Vec<Descendant> {
    let mut children_of: HashMap<u32, Vec<TreeLink>> = HashMap::new();
    for link in table.values() {
        // PID 0 names itself as its parent; it must never become a child.
        if link.pid != link.parent_pid {
            children_of.entry(link.parent_pid).or_default().push(*link);
        }
    }
    for children in children_of.values_mut() {
        children.sort_unstable_by_key(|link| (link.start_ticks, link.pid));
    }

    let mut out = Vec::new();
    let mut queue = VecDeque::from([(root, root_start_ticks)]);
    let mut seen = std::collections::HashSet::from([root]);
    while let Some((parent, parent_start_ticks)) = queue.pop_front() {
        for child in children_of.get(&parent).into_iter().flatten() {
            // A child cannot predate its parent. If it does, its recorded PPID
            // belongs to a parent generation that has already exited.
            if child.start_ticks < parent_start_ticks || !seen.insert(child.pid) {
                continue;
            }
            out.push(Descendant {
                link: *child,
                parent_start_ticks,
            });
            queue.push_back((child.pid, child.start_ticks));
        }
    }
    out
}

fn relationship_is_current(descendant: &Descendant) -> Result<bool> {
    let Some(parent) = read_tree_link(descendant.link.parent_pid)? else {
        return Ok(false);
    };
    let Some(child) = read_tree_link(descendant.link.pid)? else {
        return Ok(false);
    };
    Ok(relationship_matches(&parent, &child, descendant))
}

fn child_identity_is_current(descendant: &Descendant) -> Result<bool> {
    Ok(read_tree_link(descendant.link.pid)?
        .is_some_and(|child| child.start_ticks == descendant.link.start_ticks))
}

fn relationship_matches(parent: &TreeLink, child: &TreeLink, expected: &Descendant) -> bool {
    parent.start_ticks == expected.parent_start_ticks
        && child.start_ticks == expected.link.start_ticks
        && child.parent_pid == expected.link.parent_pid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(pid: u32, parent_pid: u32, start_ticks: i64) -> TreeLink {
        TreeLink {
            pid,
            parent_pid,
            start_ticks,
        }
    }

    fn table(links: &[TreeLink]) -> HashMap<u32, TreeLink> {
        links.iter().map(|link| (link.pid, *link)).collect()
    }

    #[test]
    fn proc_stat_parses_parent_and_start_ticks_after_a_hostile_comm() {
        let stat =
            b"42 (worker (x) \xff) S 17 42 42 0 -1 4194304 10 0 2 0 1 0 0 0 20 0 4 0 12345 1000 50";
        assert_eq!(
            parse_tree_link(42, stat),
            Some(TreeLink {
                pid: 42,
                parent_pid: 17,
                start_ticks: 12345,
            })
        );
        assert_eq!(parse_tree_link(42, b"not-a-stat"), None);
    }

    #[test]
    fn descendant_walk_includes_children_and_grandchildren() {
        let table = table(&[
            link(100, 1, 1_000),
            link(200, 100, 1_100),
            link(201, 100, 1_050),
            link(300, 200, 1_200),
            link(400, 999, 1_300),
        ]);
        let pids: Vec<u32> = descendants(100, 1_000, &table)
            .into_iter()
            .map(|descendant| descendant.link.pid)
            .collect();
        assert_eq!(pids, [201, 200, 300]);
    }

    #[test]
    fn descendant_walk_rejects_children_of_a_recycled_parent_pid() {
        let table = table(&[
            link(100, 1, 1_000),   // selected root
            link(200, 100, 500),   // older process naming the recycled PPID
            link(201, 200, 600),   // that stranger's own child
            link(300, 100, 1_500), // genuine child
            link(400, 300, 1_600), // genuine grandchild
            link(500, 300, 1_200), // older than 300: recycled parent link
            link(0, 0, 0),         // idle names itself
        ]);
        let pids: Vec<u32> = descendants(100, 1_000, &table)
            .into_iter()
            .map(|descendant| descendant.link.pid)
            .collect();
        assert_eq!(pids, [300, 400]);
    }

    #[test]
    fn descendant_relation_requires_the_expected_parent_and_child_generations() {
        let expected = Descendant {
            link: link(200, 100, 1_100),
            parent_start_ticks: 1_000,
        };
        assert!(relationship_matches(
            &link(100, 1, 1_000),
            &link(200, 100, 1_100),
            &expected
        ));
        assert!(!relationship_matches(
            &link(100, 1, 2_000),
            &link(200, 100, 1_100),
            &expected
        ));
        assert!(!relationship_matches(
            &link(100, 1, 1_000),
            &link(200, 100, 2_100),
            &expected
        ));
    }

    #[test]
    fn reversed_breadth_first_order_signals_every_child_before_its_parent() {
        let links = [
            link(100, 1, 1_000),
            link(200, 100, 1_100),
            link(201, 100, 1_050),
            link(300, 200, 1_200),
            link(400, 300, 1_300),
        ];
        let tree = table(&links);
        let mut order: Vec<u32> = descendants(100, 1_000, &tree)
            .iter()
            .rev()
            .map(|descendant| descendant.link.pid)
            .collect();
        order.push(100); // the root is signalled after every descendant
        assert_eq!(order, [400, 300, 200, 201, 100]);

        let position = |pid: u32| {
            order
                .iter()
                .position(|&candidate| candidate == pid)
                .expect("target in order")
        };
        for (child, parent) in [(400, 300), (300, 200), (200, 100), (201, 100)] {
            assert!(
                position(child) < position(parent),
                "child {child} must be signalled before parent {parent}"
            );
        }
    }

    #[test]
    fn an_attempt_that_never_reached_a_signal_reports_nothing_delivered() {
        // The escalation gate reads this flag: a refusal before the first
        // signal must leave it false, whatever failed.
        let (result, delivered) = kill_process_with_delivery(0, None, false, KillMode::Graceful);
        assert!(result.is_err());
        assert!(!delivered, "pid 0 never receives a signal");

        let (result, delivered) = kill_process_with_delivery(0, None, true, KillMode::Graceful);
        assert!(result.is_err());
        assert!(!delivered);

        // A vanished root is refused by the identity check, before any walk.
        let (result, delivered) =
            kill_process_with_delivery(u32::MAX - 1, Some(1), true, KillMode::Graceful);
        assert!(result.is_err());
        assert!(!delivered);

        // Without a sampled identity there is nothing to verify against, so the
        // attempt stops before signalling either.
        let (result, delivered) =
            kill_process_with_delivery(u32::MAX - 1, None, true, KillMode::Graceful);
        assert!(result.is_err());
        assert!(!delivered);
    }

    #[test]
    fn a_graceful_attempt_starts_with_sigterm_and_a_forced_one_with_sigkill() {
        // Which signal opens an attempt is the whole difference between the two
        // modes, and a swap here would either kill a process without a grace
        // period or promise a force that never forces.
        assert_eq!(KillMode::Graceful.first_signal(), Signal::TERM);
        assert_eq!(KillMode::Force.first_signal(), Signal::KILL);
        assert!(!KillMode::Graceful.is_force());
        assert!(KillMode::Force.is_force());
    }

    #[test]
    fn proc_stat_state_is_read_after_a_hostile_comm() {
        let stat =
            b"42 (worker (x) Z) R 17 42 42 0 -1 4194304 10 0 2 0 1 0 0 0 20 0 4 0 12345 1000 50";
        assert_eq!(stat_state(stat), Some(b'R'));
        assert_eq!(stat_state(b"42 (stopped) T 1 2 3"), Some(b'T'));
        assert_eq!(stat_state(b"not-a-stat"), None);
    }

    /// Spawn `/bin/sh` that ignores SIGTERM and reports when the trap is
    /// installed, so the test never depends on a sleep to reach that state.
    fn spawn_sigterm_ignoring_child() -> Option<std::process::Child> {
        use std::io::Read;
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("trap '' TERM; echo ready; sleep 120")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let mut ready = [0u8; 6];
        stdout.read_exact(&mut ready).ok()?;
        assert_eq!(&ready, b"ready\n");
        Some(child)
    }

    /// Reap the child within `within`, so a signal that was only queued is
    /// observed as an exit instead of being mistaken for a live process.
    fn wait_for_child_exit(child: &mut std::process::Child, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) => {}
                Err(_) => return false,
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn target_of(child: &std::process::Child) -> Target {
        let pid = child.id();
        Target {
            pid,
            start_ticks: super::super::linux_proc_start_ticks(pid)
                .expect("a spawned child has a /proc identity"),
        }
    }

    #[test]
    fn a_target_that_ignores_sigterm_is_forced_within_the_grace_period() {
        // The reported defect: "End task" reported success after a SIGTERM the
        // process ignored, and the process kept running. The action has to end
        // it, so SIGTERM is followed by SIGKILL and a real exit.
        let Some(mut child) = spawn_sigterm_ignoring_child() else {
            // No /bin/sh to reproduce with: nothing to assert, not a failure.
            return;
        };
        let target = target_of(&child);
        assert!(
            !generation_is_gone(target),
            "the child must be running before the action"
        );

        let (result, delivered) = kill_process_with_delivery(
            target.pid,
            Some(target.start_ticks),
            false,
            KillMode::Graceful,
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(delivered, "the SIGTERM was delivered before the escalation");
        assert!(
            wait_for_child_exit(&mut child, Duration::from_secs(5)),
            "the process must exit once the action returns"
        );
        assert!(generation_is_gone(target));
    }

    #[test]
    fn a_forced_attempt_signals_without_waiting_out_the_grace_period() {
        let Some(mut child) = spawn_sigterm_ignoring_child() else {
            return;
        };
        let target = target_of(&child);
        let started = std::time::Instant::now();

        let (result, delivered) = kill_process_with_delivery(
            target.pid,
            Some(target.start_ticks),
            false,
            KillMode::Force,
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(delivered);
        assert!(
            started.elapsed() < TERM_GRACE,
            "a forced kill must not sit out the graceful wait"
        );
        assert!(wait_for_child_exit(&mut child, Duration::from_secs(5)));
        assert!(generation_is_gone(target));
    }
}
