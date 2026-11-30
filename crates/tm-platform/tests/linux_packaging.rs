//! Packaging contract tests for the Linux code-sampling path.
//!
//! The sampler itself is exercised by `linux::code_samples`, but the shipped
//! `taskman-core.service` decides whether the kernel lets it run at all, and
//! nothing else in the tree reads that unit file. Two of its hardening lines
//! are load-bearing here: `CAP_PERFMON` in `CapabilityBoundingSet` and an
//! explicit `perf_event_open` in `SystemCallFilter`.
//!
//! Losing either is silent. The unit still starts, still answers every other
//! request, and only sampling fails — with `EPERM` from `perf_event_open`,
//! which the broker reports as an error naming `kernel.perf_event_paranoid`,
//! the knob that would have caused exactly this. The packaging mistake
//! therefore reads as a kernel setting on the user's machine.
//!
//! The parse below follows the parts of systemd's unit semantics that can
//! change the answer: list assignments are additive across repeats, an empty
//! assignment clears what came before, a leading `~` turns the assignment into
//! a denylist, `\` continues a line, and a key outside `[Service]` is not a
//! setting at all (systemd warns and starts the unit unhardened). Capability
//! names are compared the way systemd reads them, case-insensitively and with
//! the `CAP_` prefix optional, and a syscall group that carries the sampling
//! syscall counts as allowing it.
//!
//! What this cannot see is a drop-in under `taskman-core.service.d/`. Such a
//! file is allowed to widen the set, and the pin deliberately stops at the
//! unit this repository ships.
//!
//! These read the checkout, not an installed system: the file the package
//! installs is this one, so the pin holds from the source tree and also runs
//! on the Windows development host where such an edit is made.

/// One list assignment of a `[Service]` key, as it was written.
struct Assignment {
    /// The value began with `~`: the named entries are denied, not allowed.
    inverted: bool,
    value: String,
}

/// Every assignment of `key` in the unit's `[Service]` section, in order.
///
/// `\`-continued lines are joined first, so rewrapping the hardening lines
/// cannot change the answer. Comment lines are dropped before the join so a
/// commented-out assignment never counts as one.
fn service_assignments(unit: &str, key: &str) -> Vec<Assignment> {
    let mut assignments = Vec::new();
    let mut section = String::new();
    let mut logical = String::new();
    for raw in unit.lines() {
        let trimmed_end = raw.trim_end();
        let continued = trimmed_end.ends_with('\\');
        let piece = if continued {
            &trimmed_end[..trimmed_end.len() - 1]
        } else {
            trimmed_end
        };
        if !logical.is_empty() {
            logical.push(' ');
        }
        logical.push_str(piece.trim());
        if continued {
            continue;
        }
        let text = std::mem::take(&mut logical);
        let text = text.trim();
        if text.is_empty() || text.starts_with('#') || text.starts_with(';') {
            continue;
        }
        if let Some(name) = text
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = name.trim().to_string();
            continue;
        }
        let Some((name, value)) = text.split_once('=') else {
            continue;
        };
        // Outside [Service] these keys are not directives; systemd ignores
        // them with a warning and starts the unit without the hardening.
        if section != "Service" || name.trim() != key {
            continue;
        }
        let value = value.trim();
        assignments.push(Assignment {
            inverted: value.starts_with('~'),
            value: value.trim_start_matches('~').trim().to_string(),
        });
    }
    assignments
}

/// The `(denied, token)` list of `key`, after applying systemd's resets.
fn service_tokens(unit: &str, key: &str) -> Vec<(bool, String)> {
    let mut tokens = Vec::new();
    for assignment in service_assignments(unit, key) {
        // `Key=` on its own clears the list: for the bounding set that means
        // no capability at all, for the syscall filter no filter at all.
        if assignment.value.is_empty() {
            tokens.clear();
            continue;
        }
        for token in assignment.value.split_whitespace() {
            tokens.push((assignment.inverted, token.to_string()));
        }
    }
    tokens
}

/// A capability name the way systemd compares it: any case, `CAP_` optional.
fn same_capability(left: &str, right: &str) -> bool {
    fn normalize(name: &str) -> String {
        let upper = name.trim().to_ascii_uppercase();
        match upper.strip_prefix("CAP_") {
            Some(rest) => rest.to_string(),
            None => upper,
        }
    }
    normalize(left) == normalize(right)
}

/// Whether the unit's bounding set keeps `capability`.
fn capability_granted(unit: &str, capability: &str) -> bool {
    let tokens = service_tokens(unit, "CapabilityBoundingSet");
    let denied = tokens
        .iter()
        .any(|(inverted, token)| *inverted && same_capability(token, capability));
    let listed = tokens
        .iter()
        .any(|(inverted, token)| !*inverted && same_capability(token, capability));
    // `~` makes the set a denylist: everything but the named capabilities
    // stays. A deny entry wins either way, which is what keeps a mixed unit
    // from reading as a grant.
    let inverted = tokens.iter().any(|(inverted, _)| *inverted);
    !denied && (inverted || listed)
}

/// Syscall groups that contain `perf_event_open`.
///
/// `@system-service` does not (`systemd-analyze syscall-filter` shows it under
/// `@debug`), so naming the syscall is what the shipped filter has to do; a
/// filter that names the group instead still works and is accepted here.
const GROUPS_CARRYING_PERF_EVENT_OPEN: [&str; 1] = ["@debug"];

fn covers_perf_event_open(token: &str) -> bool {
    token == "perf_event_open" || GROUPS_CARRYING_PERF_EVENT_OPEN.contains(&token)
}

/// Whether the unit's seccomp filter lets `perf_event_open` through.
fn perf_event_open_allowed(unit: &str) -> bool {
    if service_assignments(unit, "SystemCallFilter").is_empty() {
        // No filter at all: only the kernel's own permission check decides.
        return true;
    }
    let tokens = service_tokens(unit, "SystemCallFilter");
    if tokens.is_empty() {
        // `SystemCallFilter=` alone removes the filter, so it blocks nothing.
        return true;
    }
    if tokens.iter().any(|(inverted, _)| *inverted) {
        // Denylist: the syscall passes unless it, or a group carrying it, is
        // named as denied.
        return !tokens
            .iter()
            .any(|(inverted, token)| *inverted && covers_perf_event_open(token));
    }
    tokens
        .iter()
        .any(|(inverted, token)| !*inverted && covers_perf_event_open(token))
}

/// The `taskman-core.service` shipped by `packaging/linux/`, compiled in so a
/// moved file is a build error rather than a test-time panic.
const CORE_SERVICE_UNIT: &str = include_str!("../../../packaging/linux/taskman-core.service");

/// Sampling another process needs `CAP_PERFMON`, and the bounding set is what
/// takes it away even from a root service: a capability dropped there can
/// never be reacquired, and root without it is just a uid the kernel's perf
/// paranoid check does not exempt (the unit drops `CAP_SYS_ADMIN` as well).
#[test]
fn core_service_keeps_cap_perfmon_for_code_sampling() {
    assert!(
        capability_granted(CORE_SERVICE_UNIT, "CAP_PERFMON"),
        "packaging/linux/taskman-core.service must list CAP_PERFMON in \
         CapabilityBoundingSet; without it perf_event_open of another process returns EPERM \
         inside the unit however root the broker is"
    );
}

/// `SystemCallFilter=` is an allowlist, and `perf_event_open` sits in
/// `@debug`, which `@system-service` does not include — an explicit name is
/// what lets the sampling syscall through seccomp.
#[test]
fn core_service_allows_perf_event_open_for_code_sampling() {
    assert!(
        perf_event_open_allowed(CORE_SERVICE_UNIT),
        "packaging/linux/taskman-core.service must allow perf_event_open in \
         SystemCallFilter; @system-service does not carry @debug, so a filter that loses the \
         explicit name kills every sample the unit opens"
    );
}

/// One deny entry is enough to take the syscall away, however many allow
/// assignments precede it. Reading only the allow side made a mixed unit look
/// healthy while the kernel denied every sample.
#[test]
fn a_deny_assignment_beats_an_allow_assignment() {
    let unit = "[Service]\n\
                SystemCallFilter=@system-service perf_event_open\n\
                SystemCallFilter=~perf_event_open\n";
    assert!(!perf_event_open_allowed(unit));
    let capabilities = "[Service]\n\
                        CapabilityBoundingSet=CAP_KILL CAP_PERFMON\n\
                        CapabilityBoundingSet=~CAP_PERFMON\n";
    assert!(!capability_granted(capabilities, "CAP_PERFMON"));
}

#[test]
fn a_continued_line_is_one_assignment() {
    let unit = "[Service]\n\
                SystemCallFilter=@system-service bpf \\\n\
                    perf_event_open setpriority\n";
    assert!(perf_event_open_allowed(unit));
    let capabilities = "[Service]\n\
                        CapabilityBoundingSet=CAP_KILL \\\n\
                        CAP_PERFMON\n";
    assert!(capability_granted(capabilities, "CAP_PERFMON"));
}

#[test]
fn an_empty_assignment_clears_an_earlier_list() {
    // A cleared bounding set grants nothing, so the capability is gone.
    let capabilities = "[Service]\n\
                        CapabilityBoundingSet=CAP_KILL CAP_PERFMON\n\
                        CapabilityBoundingSet=\n";
    assert!(!capability_granted(capabilities, "CAP_PERFMON"));
    // A cleared syscall filter blocks nothing.
    let unit = "[Service]\n\
                SystemCallFilter=@system-service\n\
                SystemCallFilter=\n";
    assert!(perf_event_open_allowed(unit));
}

#[test]
fn capability_names_are_case_and_prefix_insensitive() {
    assert!(capability_granted(
        "[Service]\nCapabilityBoundingSet=perfmon\n",
        "CAP_PERFMON"
    ));
    assert!(capability_granted(
        "[Service]\nCapabilityBoundingSet=cap_perfmon kill\n",
        "CAP_PERFMON"
    ));
}

#[test]
fn the_debug_group_counts_as_allowing_the_sampling_syscall() {
    assert!(perf_event_open_allowed(
        "[Service]\nSystemCallFilter=@system-service @debug\n"
    ));
    assert!(!perf_event_open_allowed(
        "[Service]\nSystemCallFilter=@system-service bpf\n"
    ));
}

/// A key outside `[Service]` is not a setting: systemd warns and starts the
/// unit without the hardening, which must not read as a grant.
#[test]
fn an_assignment_outside_the_service_section_is_ignored() {
    assert!(!capability_granted(
        "[Unit]\nCapabilityBoundingSet=CAP_PERFMON\n",
        "CAP_PERFMON"
    ));
}

/// The shipped unit documents both settings in comments above the real lines.
/// Those comments must never satisfy the pin.
#[test]
fn commented_out_assignments_do_not_count() {
    assert!(!capability_granted(
        "[Service]\n#CapabilityBoundingSet=CAP_PERFMON\n",
        "CAP_PERFMON"
    ));
    assert!(!perf_event_open_allowed(
        "[Service]\nSystemCallFilter=@system-service\n#SystemCallFilter=perf_event_open\n"
    ));
}
