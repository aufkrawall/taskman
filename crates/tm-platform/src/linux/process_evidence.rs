//! Identity-bracketed Linux process security/hardening evidence from `/proc/<pid>`.
//!
//! Shared between the root core service and the unelevated GUI: the GUI calls
//! this locally for its own processes and asks `taskman-core.service` only when
//! root-withheld fields (e.g. `cwd`, `ns`, `oom_score*`, or another user's
//! `status`) are unavailable.

use std::io::Read;
use std::path::Path;

use crate::linux_core_service::{NamespaceId, ProcessEvidence, ResourceLimit};
use tm_core::error::TmError;

const MAX_PROC_TEXT_BYTES: u64 = 64 * 1024;
const MAX_LIMIT_ROWS: usize = 64;
const MAX_NAMESPACE_ENTRIES: usize = 32;
const MAX_OPEN_FDS: u32 = 1_000_000;

/// Read the process evidence for `(pid, expected_start_ticks)`.
///
/// `/proc/<pid>/io` is deliberately not read: [`ProcessEvidence`] has no field
/// for it, and touching a file nothing can render would only widen what the
/// collector reaches into without producing an answer.
pub(super) fn collect_evidence(
    pid: u32,
    expected_start_ticks: Option<i64>,
) -> Result<ProcessEvidence, TmError> {
    // `/proc/<pid>/stat` is the creation identity, read before and after the
    // walk so a recycled pid cannot be described with a mix of two processes.
    let before = super::process_start_for_read(pid, expected_start_ticks)?;
    let status = read_proc_text(pid, "status")
        .as_deref()
        .map(parse_status_fields)
        .unwrap_or_default();
    let rollup = read_proc_text(pid, "smaps_rollup")
        .as_deref()
        .map(parse_smaps_rollup)
        .unwrap_or_default();
    let limits = read_proc_text(pid, "limits")
        .as_deref()
        .map(parse_limits)
        .unwrap_or_default();
    let StatusFields {
        name,
        state,
        threads,
        uid,
        gid,
        euid,
        egid,
        capability_effective,
        capability_permitted,
        capability_bounding,
        seccomp_mode,
        no_new_privs,
        dumpable,
        rss_bytes,
        swap_bytes,
    } = status;

    let evidence = ProcessEvidence {
        pid,
        start_ticks: before,
        name: name.unwrap_or_default(),
        exe: read_link_text(format!("/proc/{pid}/exe")),
        cwd: read_link_text(format!("/proc/{pid}/cwd")),
        root: read_link_text(format!("/proc/{pid}/root")),
        uid,
        gid,
        euid,
        egid,
        state,
        threads,
        capability_effective,
        capability_permitted,
        capability_bounding,
        seccomp_mode,
        no_new_privs,
        dumpable,
        oom_score: read_proc_i32(pid, "oom_score"),
        oom_score_adj: read_proc_i32(pid, "oom_score_adj"),
        // smaps_rollup is the accounting sum; status carries the coarse
        // `VmRSS`/`VmSwap` when the rollup is not readable.
        rss_bytes: rollup.rss_bytes.or(rss_bytes),
        pss_bytes: rollup.pss_bytes,
        swap_bytes: rollup.swap_bytes.or(swap_bytes),
        open_fds: count_open_fds(pid),
        namespaces: read_namespaces(pid),
        cgroup: read_proc_text(pid, "cgroup")
            .as_deref()
            .and_then(parse_cgroup),
        security_label: read_proc_text(pid, "attr/current")
            .as_deref()
            .and_then(parse_security_label),
        limits,
    };
    super::ensure_process_generation(pid, before)?;
    Ok(evidence)
}

/// Read the 20-byte ELF header of `exe_path` and format its architecture label
/// (e.g. `"x86_64 (64-bit)"`, `"ARM64 (64-bit)"`). Returns `None` if the file
/// cannot be read or is not an ELF image.
pub(super) fn elf_machine_label(exe_path: &Path) -> Option<String> {
    let mut hdr = [0u8; 20];
    let mut file = std::fs::File::open(exe_path).ok()?;
    file.read_exact(&mut hdr).ok()?;
    parse_elf_machine_label(&hdr)
}

fn parse_elf_machine_label(hdr: &[u8; 20]) -> Option<String> {
    if &hdr[0..4] != b"\x7fELF" {
        return None;
    }
    let bits = match hdr[4] {
        1 => "32-bit",
        2 => "64-bit",
        _ => return None,
    };
    let machine = match hdr[5] {
        1 => u16::from_le_bytes([hdr[18], hdr[19]]),
        2 => u16::from_be_bytes([hdr[18], hdr[19]]),
        _ => return None,
    };
    let arch = match machine {
        3 => "x86",
        62 => "x86_64",
        40 => "ARM",
        183 => "ARM64",
        243 => "RISC-V",
        8 => "MIPS",
        20 => "PowerPC",
        21 => "PowerPC64",
        22 => "s390x",
        258 => "LoongArch",
        other => return Some(format!("0x{other:04X} ({bits})")),
    };
    Some(format!("{arch} ({bits})"))
}

fn read_link_text(path: impl AsRef<Path>) -> Option<String> {
    let target = std::fs::read_link(path.as_ref()).ok()?;
    Some(target.to_string_lossy().into_owned())
}

/// Read one `/proc/<pid>` text record with a hard size cap.
///
/// A truncated read drops its last line: a half record must not be parsed into a
/// plausible-looking value.
fn read_proc_text(pid: u32, name: &str) -> Option<String> {
    let path = format!("/proc/{pid}/{name}");
    let file = std::fs::File::open(&path).ok()?;
    let mut bytes = Vec::with_capacity(4 * 1024);
    file.take(MAX_PROC_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let truncated = bytes.len() as u64 > MAX_PROC_TEXT_BYTES;
    if truncated {
        bytes.truncate(MAX_PROC_TEXT_BYTES as usize);
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(if truncated {
        cut_last_line(&text)
    } else {
        text
    })
}

/// Keep only the complete lines of a truncated record.
fn cut_last_line(text: &str) -> String {
    match text.rfind('\n') {
        Some(end) => text[..=end].to_string(),
        None => String::new(),
    }
}

fn read_proc_i32(pid: u32, name: &str) -> Option<i32> {
    read_proc_text(pid, name)?.trim().parse().ok()
}

/// Whether the kernel keeps this process' ptrace-guarded facts (`cwd`, `ns`)
/// from the current token.
pub(super) fn withheld_from_this_token(pid: u32) -> bool {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
}

fn count_open_fds(pid: u32) -> Option<u32> {
    let path = format!("/proc/{pid}/fd");
    // Linux 6.2+ reports the number of open descriptors as the directory's
    // size. Older kernels report 0, which the walk below then settles.
    if let Some(count) = std::fs::metadata(&path)
        .ok()
        .and_then(|metadata| u32::try_from(metadata.len()).ok())
        .filter(|count| *count > 0)
    {
        return Some(count);
    }
    let entries = std::fs::read_dir(&path).ok()?;
    let mut count = 0u32;
    for _ in entries.flatten() {
        count = count.saturating_add(1);
        if count > MAX_OPEN_FDS {
            // A truncated count is a fabricated number, so answer unknown.
            return None;
        }
    }
    Some(count)
}

fn read_namespaces(pid: u32) -> Vec<NamespaceId> {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/ns")) else {
        return Vec::new();
    };
    let mut namespaces = Vec::new();
    for entry in entries.flatten() {
        if namespaces.len() >= MAX_NAMESPACE_ENTRIES {
            break;
        }
        let Some(target) = read_link_text(entry.path()) else {
            continue;
        };
        if let Some(namespace) = parse_namespace_link(&target) {
            namespaces.push(namespace);
        }
    }
    namespaces.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.inode.cmp(&b.inode)));
    namespaces.dedup_by(|a, b| a.kind == b.kind && a.inode == b.inode);
    namespaces
}

/// Everything one `/proc/<pid>/status` read can state. Every field is optional
/// because a line the kernel does not publish must not read as a value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StatusFields {
    name: Option<String>,
    state: Option<String>,
    threads: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
    euid: Option<u32>,
    egid: Option<u32>,
    capability_effective: Option<u64>,
    capability_permitted: Option<u64>,
    capability_bounding: Option<u64>,
    seccomp_mode: Option<u32>,
    no_new_privs: Option<bool>,
    dumpable: Option<bool>,
    rss_bytes: Option<u64>,
    swap_bytes: Option<u64>,
}

fn parse_status_fields(text: &str) -> StatusFields {
    let mut fields = StatusFields::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "Name" => fields.name = (!value.is_empty()).then(|| value.to_string()),
            // `State` is "S (sleeping)"; the single-letter code is the fact.
            "State" => fields.state = value.split_whitespace().next().map(str::to_string),
            "Threads" => fields.threads = value.parse().ok(),
            "Uid" => {
                let (real, effective) = parse_id_pair(value);
                fields.uid = real;
                fields.euid = effective;
            }
            "Gid" => {
                let (real, effective) = parse_id_pair(value);
                fields.gid = real;
                fields.egid = effective;
            }
            "CapEff" => fields.capability_effective = parse_hex_u64(value),
            "CapPrm" => fields.capability_permitted = parse_hex_u64(value),
            "CapBnd" => fields.capability_bounding = parse_hex_u64(value),
            "Seccomp" => fields.seccomp_mode = value.parse().ok(),
            "NoNewPrivs" => fields.no_new_privs = parse_bool_flag(value),
            // Only newer kernels publish `Dumpable`; where it is missing the
            // answer stays unknown instead of being inferred from ptrace rules.
            "Dumpable" => fields.dumpable = parse_bool_flag(value),
            "VmRSS" => fields.rss_bytes = parse_kib_bytes(value),
            "VmSwap" => fields.swap_bytes = parse_kib_bytes(value),
            _ => {}
        }
    }
    fields
}

fn parse_id_pair(value: &str) -> (Option<u32>, Option<u32>) {
    let ids = value
        .split_whitespace()
        .filter_map(|part| part.parse::<u32>().ok())
        .collect::<Vec<_>>();
    match ids.as_slice() {
        [real, effective, ..] => (Some(*real), Some(*effective)),
        _ => (None, None),
    }
}

fn parse_bool_flag(value: &str) -> Option<bool> {
    match value {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn parse_hex_u64(value: &str) -> Option<u64> {
    u64::from_str_radix(value, 16).ok()
}

fn parse_kib_bytes(value: &str) -> Option<u64> {
    let kib: u64 = value.split_whitespace().next()?.parse().ok()?;
    kib.checked_mul(1024)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RollupFields {
    rss_bytes: Option<u64>,
    pss_bytes: Option<u64>,
    swap_bytes: Option<u64>,
}

fn parse_smaps_rollup(text: &str) -> RollupFields {
    let mut fields = RollupFields::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let bytes = parse_kib_bytes(value);
        match key {
            "Rss" => fields.rss_bytes = bytes,
            "Pss" => fields.pss_bytes = bytes,
            "Swap" => fields.swap_bytes = bytes,
            _ => {}
        }
    }
    fields
}

/// `/proc/<pid>/limits` rows are `<name> <soft> <hard> [<unit>]`, and the last
/// two rows (`Max nice priority`, `Max realtime priority`) have no unit column,
/// so the unit is the last word only when that word is not a value.
fn parse_limits(text: &str) -> Vec<ResourceLimit> {
    let mut limits = Vec::new();
    for line in text.lines().skip(1) {
        if limits.len() >= MAX_LIMIT_ROWS {
            break;
        }
        if let Some(limit) = parse_limit_row(line) {
            limits.push(limit);
        }
    }
    limits
}

fn parse_limit_row(line: &str) -> Option<ResourceLimit> {
    let words = line.split_whitespace().collect::<Vec<_>>();
    let unit_present = words.len() >= 4 && !is_limit_value(words[words.len() - 1]);
    let value_words = if unit_present {
        &words[..words.len() - 1]
    } else {
        &words[..]
    };
    if value_words.len() < 3 {
        return None;
    }
    let name_end = value_words.len() - 2;
    let name = value_words[..name_end].join(" ");
    if name.is_empty() || !name.bytes().any(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    Some(ResourceLimit {
        name,
        soft: parse_limit_value(value_words[name_end])?,
        hard: parse_limit_value(value_words[name_end + 1])?,
    })
}

/// `RLIM_INFINITY` on the wire is `u64::MAX`, so `unlimited` and the numeric
/// form of infinity cannot be confused with a real limit.
fn parse_limit_value(value: &str) -> Option<u64> {
    if value == "unlimited" {
        return Some(u64::MAX);
    }
    value.parse().ok()
}

fn is_limit_value(value: &str) -> bool {
    value == "unlimited" || value.parse::<u64>().is_ok()
}

/// Pick one cgroup path: the unified (v2) hierarchy when it exists, otherwise
/// the first hierarchy the kernel lists.
fn parse_cgroup(text: &str) -> Option<String> {
    let mut unified = None;
    let mut first = None;
    for line in text.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(hierarchy), Some(controllers), Some(path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = path.trim();
        if path.is_empty() {
            continue;
        }
        if hierarchy == "0" && controllers.is_empty() {
            unified.get_or_insert_with(|| path.to_string());
        } else {
            first.get_or_insert_with(|| path.to_string());
        }
    }
    unified.or(first)
}

fn parse_security_label(text: &str) -> Option<String> {
    let label = text.trim().trim_matches('\0').trim();
    (!label.is_empty()).then(|| label.to_string())
}

fn parse_namespace_link(target: &str) -> Option<NamespaceId> {
    let (kind, rest) = target.split_once(":[")?;
    if kind.is_empty()
        || !kind
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let inode = rest.strip_suffix(']')?;
    Some(NamespaceId {
        kind: kind.to_string(),
        inode: inode.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS_TEXT: &str = "\
Name:\ttaskman-service\n\
State:\tS (sleeping)\n\
Uid:\t0\t0\t0\t0\n\
Gid:\t0\t0\t0\t0\n\
Threads:\t4\n\
CapPrm:\t000001ffffffffff\n\
CapEff:\t000001ffffffffff\n\
CapBnd:\t000001ffffffffff\n\
Seccomp:\t0\n\
NoNewPrivs:\t1\n\
VmRSS:\t  12345 kB\n\
VmSwap:\t      8 kB\n";

    #[test]
    fn status_text_supplies_identity_and_hardening_fields() {
        let fields = parse_status_fields(STATUS_TEXT);
        assert_eq!(fields.name.as_deref(), Some("taskman-service"));
        assert_eq!(fields.state.as_deref(), Some("S"));
        assert_eq!(fields.threads, Some(4));
        assert_eq!((fields.uid, fields.euid), (Some(0), Some(0)));
        assert_eq!((fields.gid, fields.egid), (Some(0), Some(0)));
        assert_eq!(fields.capability_effective, Some(0x0000_01ff_ffff_ffff));
        assert_eq!(fields.capability_permitted, Some(0x0000_01ff_ffff_ffff));
        assert_eq!(fields.capability_bounding, Some(0x0000_01ff_ffff_ffff));
        assert_eq!(fields.seccomp_mode, Some(0));
        assert_eq!(fields.no_new_privs, Some(true));
        assert_eq!(fields.rss_bytes, Some(12_345 * 1024));
        assert_eq!(fields.swap_bytes, Some(8 * 1024));
    }

    #[test]
    fn absent_status_lines_stay_unknown_rather_than_defaulting() {
        let fields = parse_status_fields("Name:\tworker\nUid:\tbroken\n");
        assert_eq!(fields.name.as_deref(), Some("worker"));
        assert_eq!((fields.uid, fields.euid), (None, None));
        assert_eq!(fields.capability_effective, None);
        assert_eq!(fields.dumpable, None);
        assert_eq!(fields.seccomp_mode, None);
        assert_eq!(fields.no_new_privs, None);
        assert_eq!(fields.state, None);
        assert_eq!(fields.rss_bytes, None);
    }

    #[test]
    fn smaps_rollup_converts_kib_and_ignores_derived_rows() {
        let rollup = parse_smaps_rollup(
            "\
Rss:               40960 kB\n\
Pss:               20480 kB\n\
Pss_Dirty:             0 kB\n\
Swap:               1024 kB\n",
        );
        assert_eq!(rollup.rss_bytes, Some(40_960 * 1024));
        assert_eq!(rollup.pss_bytes, Some(20_480 * 1024));
        assert_eq!(rollup.swap_bytes, Some(1024 * 1024));

        let missing = parse_smaps_rollup("Rss:            12 kB\n");
        assert_eq!(missing.pss_bytes, None);
        assert_eq!(missing.swap_bytes, None);
    }

    #[test]
    fn limit_rows_tolerate_a_missing_units_column() {
        let limits = parse_limits(
            "\
Limit                     Soft Limit           Hard Limit           Units     \n\
Max cpu time              unlimited            unlimited            seconds   \n\
Max open files            1024                 1048576              files     \n\
Max nice priority         0                    0                              \n\
Max realtime timeout      unlimited            unlimited            us        \n",
        );
        assert_eq!(limits.len(), 4);
        assert_eq!(limits[0].name, "Max cpu time");
        assert_eq!((limits[0].soft, limits[0].hard), (u64::MAX, u64::MAX));
        assert_eq!(limits[1].name, "Max open files");
        assert_eq!((limits[1].soft, limits[1].hard), (1024, 1_048_576));
        assert_eq!(limits[2].name, "Max nice priority");
        assert_eq!((limits[2].soft, limits[2].hard), (0, 0));
        assert_eq!(limits[3].name, "Max realtime timeout");
    }

    #[test]
    fn rlimit_infinity_is_u64_max_and_nothing_else() {
        assert_eq!(parse_limit_value("unlimited"), Some(u64::MAX));
        assert_eq!(parse_limit_value("0"), Some(0));
        assert_eq!(parse_limit_value("-1"), None);
        assert_eq!(parse_limit_value("lots"), None);
        assert_eq!(parse_limit_row("garbage"), None);
    }

    #[test]
    fn limit_parsing_is_bounded() {
        let mut text = String::from("header\n");
        for row in 0..500 {
            text.push_str(&format!(
                "Max limit {row}    1                    2                    files\n"
            ));
        }
        assert_eq!(parse_limits(&text).len(), MAX_LIMIT_ROWS);
    }

    #[test]
    fn cgroup_prefers_the_unified_hierarchy() {
        assert_eq!(
            parse_cgroup("1:name=systemd:/system.slice/taskman-core.service\n0::/system.slice\n")
                .as_deref(),
            Some("/system.slice")
        );
        assert_eq!(
            parse_cgroup("4:cpu,cpuacct:/system.slice\n").as_deref(),
            Some("/system.slice")
        );
        assert_eq!(parse_cgroup("\n"), None);
    }

    #[test]
    fn namespace_links_need_a_kind_and_an_inode() {
        assert_eq!(
            parse_namespace_link("pid:[4026531836]"),
            Some(NamespaceId {
                kind: "pid".into(),
                inode: 4_026_531_836,
            })
        );
        assert_eq!(parse_namespace_link("garbage"), None);
        assert_eq!(parse_namespace_link(":[1]"), None);
        assert_eq!(parse_namespace_link("net:[not-a-number]"), None);
        assert_eq!(parse_namespace_link("net:4026531840"), None);
    }

    #[test]
    fn security_labels_never_become_an_empty_string() {
        assert_eq!(
            parse_security_label("unconfined\n").as_deref(),
            Some("unconfined")
        );
        assert_eq!(parse_security_label("  \n"), None);
        assert_eq!(parse_security_label("\0\0"), None);
    }

    #[test]
    fn truncated_proc_text_drops_its_partial_tail() {
        assert_eq!(cut_last_line("Name:\tx\nState:\tS (slee"), "Name:\tx\n");
        assert_eq!(cut_last_line("Name:\tx\n"), "Name:\tx\n");
        assert_eq!(cut_last_line("no newline"), "");
    }

    /// The directory's size and its walk answer the same question, so whichever
    /// this kernel offers has to follow the descriptors actually opened.
    #[test]
    fn open_descriptor_count_follows_the_descriptor_table() {
        let (reader, _writer) = std::io::pipe().expect("pipe");
        let mut child = std::process::Command::new("cat")
            .stdin(reader)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn cat");
        let listed = std::fs::read_dir(format!("/proc/{}/fd", child.id()))
            .expect("own child's descriptors")
            .count();
        // `spawn` returns after the exec, and `cat` blocks on its pipe with
        // the three standard descriptors.
        let counted = count_open_fds(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(listed >= 3, "{listed}");
        assert!(counted.is_some_and(|count| count >= 3), "{counted:?}");
    }

    #[test]
    fn elf_machine_label_decodes_endianness_and_arch() {
        let mut hdr = [0u8; 20];
        hdr[0..4].copy_from_slice(b"\x7fELF");
        hdr[4] = 2; // 64-bit
        hdr[5] = 1; // little-endian
        hdr[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86_64
        assert_eq!(
            parse_elf_machine_label(&hdr).as_deref(),
            Some("x86_64 (64-bit)")
        );

        hdr[18..20].copy_from_slice(&183u16.to_le_bytes()); // AArch64
        assert_eq!(
            parse_elf_machine_label(&hdr).as_deref(),
            Some("ARM64 (64-bit)")
        );

        hdr[4] = 1; // 32-bit
        hdr[18..20].copy_from_slice(&3u16.to_le_bytes()); // x86
        assert_eq!(
            parse_elf_machine_label(&hdr).as_deref(),
            Some("x86 (32-bit)")
        );

        hdr[0] = 0; // not ELF
        assert_eq!(parse_elf_machine_label(&hdr), None);
    }
}
