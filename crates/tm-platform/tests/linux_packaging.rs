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
//! These read the checkout, not an installed system: the file the package
//! installs is this file, so the pin holds from the source tree and also runs
//! on the Windows development host where such an edit is made.
//! `CARGO_MANIFEST_DIR` rather than the test's working directory keeps the
//! path right under `cargo test --workspace`.

use std::path::Path;

/// The `taskman-core.service` shipped by `packaging/linux/`.
fn core_service_unit() -> String {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/linux/taskman-core.service");
    std::fs::read_to_string(&path)
        .expect("packaging/linux/taskman-core.service must be in the source tree")
}

/// Every value of a systemd list assignment, as `(inverted, token)` pairs.
///
/// Formatting-tolerant on purpose. systemd merges repeated list assignments,
/// so a second `CapabilityBoundingSet=` widens the set exactly like adding a
/// name to the first one, and whitespace around `=` is ignored — rewrapping
/// the line must not break the pin. The key is whatever precedes the first
/// `=`, since a value may contain one. A value prefixed with `~` turns the
/// setting into a denylist, where the same token means the opposite of
/// allowed, so the flag travels with every token instead of being dropped.
fn unit_tokens<'a>(unit: &'a str, key: &str) -> Vec<(bool, &'a str)> {
    unit.lines()
        .map(str::trim)
        // A commented-out assignment must not count as one.
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| name.trim() == key)
        .flat_map(|(_, value)| {
            let value = value.trim();
            let inverted = value.starts_with('~');
            value
                .trim_start_matches('~')
                .split_whitespace()
                .map(move |token| (inverted, token))
        })
        .collect()
}

/// Whether the unit lists `token` under `key` outside an inverted assignment.
fn unit_allows(unit: &str, key: &str, token: &str) -> bool {
    unit_tokens(unit, key)
        .into_iter()
        .any(|(inverted, value)| !inverted && value == token)
}

/// Sampling another process needs `CAP_PERFMON`, and the bounding set is what
/// takes it away even from a root service: a capability dropped there can
/// never be reacquired, and root without it is just a uid the kernel's perf
/// paranoid check does not exempt (the unit drops `CAP_SYS_ADMIN` as well).
#[test]
fn core_service_keeps_cap_perfmon_for_code_sampling() {
    let unit = core_service_unit();
    assert!(
        unit_allows(&unit, "CapabilityBoundingSet", "CAP_PERFMON"),
        "packaging/linux/taskman-core.service must list CAP_PERFMON in \
         CapabilityBoundingSet; without it perf_event_open of another process returns EPERM \
         inside the unit however root the broker is"
    );
}

/// `SystemCallFilter=` is an allowlist, and `perf_event_open` sits in
/// `@debug`, which `@system-service` does not include — the explicit name is
/// the only thing that lets the sampling syscall through seccomp.
#[test]
fn core_service_allows_perf_event_open_for_code_sampling() {
    let unit = core_service_unit();
    assert!(
        unit_allows(&unit, "SystemCallFilter", "perf_event_open"),
        "packaging/linux/taskman-core.service must allow perf_event_open in \
         SystemCallFilter; @system-service does not carry @debug, so a filter that loses the \
         explicit name kills every sample the unit opens"
    );
}
