//! Turns the raw facts of the Influences page into findings a person can judge:
//! sorted by how much they say, with a sentence on what each one means.
//!
//! Pure: facts in, report out. A check ends in exactly one of four ways - a
//! finding, clean, not fully checked, or not run yet. The facts carry a refused
//! query as an `Err`, so it cannot turn into "nothing found".

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use tm_core::format;
use tm_core::i18n::{self, K};
use tm_core::model::{
    AppCompatLayerInfo, AppInitConfig, CodePatchScan, DebuggerInfo, HandleAudit, HandleHolderInfo,
    HardwareBreakpoints, IfeoEntry, InfluenceParentInfo, InfluenceReason, InjectedModuleInfo,
    MemoryScan, OverlayWindowInfo, PatchTarget, SilentProcessExitInfo, ThreadStartIssue,
    UnbackedRegionInfo, VulkanLayerInfo,
};
use tm_platform::win::influence_probes::known_product;

use crate::tabs::modules::reason_label;

/// The outcome of one query, or why Windows refused it.
pub type Check<T> = Result<T, String>;

#[derive(Debug, Clone, Default)]
pub struct ThreadStarts {
    pub outside: Vec<ThreadStartIssue>,
    /// Threads whose start address Windows withheld.
    pub unknown: usize,
}

#[derive(Debug, Clone, Default)]
pub struct VulkanFacts {
    /// Registered layers whose DLL is loaded in the process.
    pub loaded: Vec<VulkanLayerInfo>,
    /// Manifests that could not be read.
    pub unreadable: Vec<String>,
}

/// Everything one background pass collected.
#[derive(Debug, Clone)]
pub struct Facts {
    /// Whether the user had the process examined. Until then the fields behind
    /// [`EXAMINING`] mean nothing.
    pub examined: bool,
    /// Full path of the executable, empty when unknown.
    pub exe_path: String,
    /// The runtime that explains generated code.
    pub jit: Option<&'static str>,
    pub parent: Option<InfluenceParentInfo>,
    /// Lowercase paths of the modules that belong to the program or to Windows.
    pub own_modules: HashSet<String>,
    pub modules: Check<Vec<InjectedModuleInfo>>,
    pub memory: Check<MemoryScan>,
    pub threads: Check<ThreadStarts>,
    pub debugger: Check<DebuggerInfo>,
    pub breakpoints: Check<HardwareBreakpoints>,
    pub patches: Check<CodePatchScan>,
    pub handles: Check<HandleAudit>,
    pub overlays: Check<Vec<OverlayWindowInfo>>,
    pub vulkan: Check<VulkanFacts>,
    pub environment: Check<Vec<(String, String)>>,
    pub ifeo: Check<Option<IfeoEntry>>,
    pub appinit: Check<AppInitConfig>,
    pub appcert: Check<Vec<String>>,
    pub silent_exit: Check<Option<SilentProcessExitInfo>>,
    pub compat: Check<Vec<AppCompatLayerInfo>>,
}

impl Facts {
    /// Nothing looked at yet.
    pub fn none() -> Self {
        fn no<T>() -> Check<T> {
            Err(String::new())
        }
        Self {
            examined: false,
            exe_path: String::new(),
            jit: None,
            parent: None,
            own_modules: HashSet::new(),
            modules: no(),
            memory: no(),
            threads: no(),
            debugger: no(),
            breakpoints: no(),
            patches: no(),
            handles: no(),
            overlays: no(),
            vulkan: no(),
            environment: no(),
            ifeo: no(),
            appinit: no(),
            appcert: no(),
            silent_exit: no(),
            compat: no(),
        }
    }
}

/// How much a finding says, most first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Hardly ever there without somebody interfering.
    High,
    /// Has harmless explanations, but is worth knowing.
    Review,
    /// Common on a healthy PC.
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    ShowModule(u64),
    OpenLocation(String),
    ShowProcess { pid: u32, name: String },
}

/// One line of evidence, with what can be done about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    pub value: String,
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Stable between refreshes, so that keyboard focus stays where it is.
    pub key: String,
    pub severity: Severity,
    pub title: String,
    pub text: &'static str,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// Checks that ran completely and found nothing.
    pub clean: Vec<&'static str>,
    /// Checks that could not run, or only in part, and why.
    pub limited: Vec<(&'static str, String)>,
    /// Checks that wait for the user, see [`EXAMINING`].
    pub waiting: Vec<&'static str>,
}

impl Report {
    pub fn count(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    }

    /// The most serious severity present.
    pub fn worst(&self) -> Option<Severity> {
        self.findings.iter().map(|finding| finding.severity).min()
    }

    /// The one sentence at the top of the page.
    pub fn verdict(&self) -> String {
        let counted = |key, severity| i18n::trf(key, &[&self.count(severity).to_string()]);
        match self.worst() {
            Some(Severity::High) => counted(K::InfluencesVerdictHigh, Severity::High),
            Some(Severity::Review) => counted(K::InfluencesVerdictReview, Severity::Review),
            _ if !self.waiting.is_empty() => i18n::tr(K::InfluencesVerdictWaiting).to_string(),
            _ if !self.limited.is_empty() => i18n::tr(K::InfluencesVerdictLimited).to_string(),
            Some(Severity::Info) => counted(K::InfluencesVerdictInfo, Severity::Info),
            None => i18n::tr(K::InfluencesVerdictNone).to_string(),
        }
    }

    /// The whole report as text, for the clipboard.
    pub fn to_text(&self, process: &str) -> String {
        let mut lines = vec![process.to_string(), self.verdict()];
        for (severity, heading) in GROUPS {
            if self.count(severity) == 0 {
                continue;
            }
            lines.push(String::new());
            lines.push(format!("## {}", i18n::tr(heading)));
            for finding in self.findings.iter().filter(|f| f.severity == severity) {
                lines.push(format!("- {}", finding.title));
                for row in &finding.rows {
                    lines.push(if row.label.is_empty() {
                        format!("    {}", row.value)
                    } else {
                        format!("    {}: {}", row.label, row.value)
                    });
                }
            }
        }
        if !self.limited.is_empty() {
            lines.push(String::new());
            lines.push(format!("## {}", i18n::tr(K::InfluencesGroupLimited)));
            lines.extend(
                self.limited
                    .iter()
                    .map(|(check, why)| format!("- {check}: {why}")),
            );
        }
        for (heading, checks) in [
            (K::InfluencesGroupWaiting, &self.waiting),
            (K::InfluencesGroupClean, &self.clean),
        ] {
            if !checks.is_empty() {
                lines.push(String::new());
                lines.push(format!("## {}", i18n::tr(heading)));
                lines.extend(checks.iter().map(|check| format!("- {check}")));
            }
        }
        lines.push(String::new());
        lines.join("\n")
    }
}

/// The finding groups in the order the page shows them.
pub const GROUPS: [(Severity, K); 3] = [
    (Severity::High, K::InfluencesGroupHigh),
    (Severity::Review, K::InfluencesGroupReview),
    (Severity::Info, K::InfluencesGroupInfo),
];

/// The checks that open the process, or other programs, for their memory,
/// modules, threads or handles. Anti-cheat software watches for that, so they
/// run only when the user asks for them.
pub const EXAMINING: [K; 9] = [
    K::InfluencesCheckDebugger,
    K::InfluencesCheckMemory,
    K::InfluencesCheckThreads,
    K::InfluencesCheckPatches,
    K::InfluencesCheckBreakpoints,
    K::InfluencesCheckHandles,
    K::InfluencesCheckModules,
    K::InfluencesCheckVulkan,
    K::InfluencesCheckEnvironment,
];

/// Every check, in the order [`build`] runs them.
pub const CHECKS: [K; 14] = [
    K::InfluencesCheckDebugger,
    K::InfluencesCheckMemory,
    K::InfluencesCheckThreads,
    K::InfluencesCheckPatches,
    K::InfluencesCheckBreakpoints,
    K::InfluencesCheckHandles,
    K::InfluencesCheckModules,
    K::InfluencesCheckOverlays,
    K::InfluencesCheckVulkan,
    K::InfluencesCheckEnvironment,
    K::InfluencesCheckIfeo,
    K::InfluencesCheckGlobalDlls,
    K::InfluencesCheckSilentExit,
    K::InfluencesCheckCompat,
];

fn row(label: impl Into<String>, value: impl Into<String>) -> Row {
    Row {
        label: label.into(),
        value: value.into(),
        actions: Vec::new(),
    }
}

/// A row that names a file the user can go to.
fn path_row(label: impl Into<String>, path: &str) -> Row {
    let mut row = row(label, path);
    if Path::new(path).is_absolute() {
        row.actions.push(Action::OpenLocation(path.to_string()));
    }
    row
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(
        || path.to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// `name`, with the product it is known for.
fn with_product(name: &str) -> String {
    match known_product(name) {
        Some(product) => format!("{name} ({})", i18n::trf(K::InfluencesLooksLike, &[product])),
        None => name.to_string(),
    }
}

fn hex(value: u64) -> String {
    format!("{value:#x}")
}

/// Collects findings and files every check under exactly one outcome.
#[derive(Default)]
struct Builder {
    examined: bool,
    report: Report,
}

impl Builder {
    /// Run one check. `build` adds its findings and returns what it could not
    /// look at.
    fn check<T>(
        &mut self,
        name: K,
        facts: &Check<T>,
        build: impl FnOnce(&T, &mut Vec<Finding>) -> Vec<String>,
    ) {
        let waits = !self.examined && EXAMINING.contains(&name);
        let name = i18n::tr(name);
        match facts {
            _ if waits => self.report.waiting.push(name),
            Err(error) => self.report.limited.push((name, error.clone())),
            Ok(facts) => {
                let mut found = Vec::new();
                let gaps = build(facts, &mut found);
                if !gaps.is_empty() {
                    self.report.limited.push((name, gaps.join(" ")));
                } else if found.is_empty() {
                    self.report.clean.push(name);
                }
                self.report.findings.append(&mut found);
            }
        }
    }
}

fn finding(
    key: impl Into<String>,
    severity: Severity,
    title: impl Into<String>,
    text: K,
    rows: Vec<Row>,
) -> Finding {
    Finding {
        key: key.into(),
        severity,
        title: title.into(),
        text: i18n::tr(text),
        rows,
    }
}

pub fn build(facts: &Facts) -> Report {
    let mut builder = Builder {
        examined: facts.examined,
        ..Default::default()
    };
    builder.check(K::InfluencesCheckDebugger, &facts.debugger, debugger);
    builder.check(K::InfluencesCheckMemory, &facts.memory, |scan, found| {
        memory(facts, scan, found)
    });
    builder.check(
        K::InfluencesCheckThreads,
        &facts.threads,
        |starts, found| threads(facts, starts, found),
    );
    builder.check(K::InfluencesCheckPatches, &facts.patches, |scan, found| {
        patches(facts, scan, found)
    });
    builder.check(
        K::InfluencesCheckBreakpoints,
        &facts.breakpoints,
        breakpoints,
    );
    builder.check(K::InfluencesCheckHandles, &facts.handles, |audit, found| {
        handles(facts, audit, found)
    });
    builder.check(K::InfluencesCheckModules, &facts.modules, |list, found| {
        modules(list, found)
    });
    builder.check(
        K::InfluencesCheckOverlays,
        &facts.overlays,
        |list, found| overlays(list, found),
    );
    builder.check(K::InfluencesCheckVulkan, &facts.vulkan, vulkan);
    builder.check(
        K::InfluencesCheckEnvironment,
        &facts.environment,
        |list, found| environment(list, found),
    );
    builder.check(K::InfluencesCheckIfeo, &facts.ifeo, ifeo);
    let global = facts
        .appinit
        .clone()
        .and_then(|appinit| Ok((appinit, facts.appcert.clone()?)));
    builder.check(K::InfluencesCheckGlobalDlls, &global, global_dlls);
    builder.check(
        K::InfluencesCheckSilentExit,
        &facts.silent_exit,
        |entry, found| silent_exit(facts, entry.as_ref(), found),
    );
    builder.check(K::InfluencesCheckCompat, &facts.compat, |list, found| {
        compat(list, found)
    });
    let mut report = builder.report;
    // Stable: within a severity the order of the checks stays.
    report.findings.sort_by_key(|finding| finding.severity);
    report
}

fn debugger(info: &DebuggerInfo, found: &mut Vec<Finding>) -> Vec<String> {
    let mut signals = Vec::new();
    for (fired, name) in [
        (
            info.check_remote_present == Some(true),
            "CheckRemoteDebuggerPresent",
        ),
        (info.debug_port == Some(true), "ProcessDebugPort"),
        (info.debug_object == Some(true), "ProcessDebugObjectHandle"),
        (info.debug_flags == Some(0), "ProcessDebugFlags"),
        (info.peb_being_debugged == Some(true), "PEB BeingDebugged"),
    ] {
        if fired {
            signals.push(name.to_string());
        }
    }
    if let Some(flags) = info.peb_nt_global_flag.filter(|flags| flags & 0x70 != 0) {
        signals.push(format!("PEB NtGlobalFlag {flags:#x}"));
    }
    let rows = vec![row(i18n::tr(K::InfluencesRowSignals), signals.join(", "))];
    if info.attached() {
        found.push(finding(
            "debugger",
            Severity::High,
            i18n::tr(K::InfluencesDebuggerTitle),
            K::InfluencesDebuggerText,
            rows,
        ));
    } else if info.traces() {
        found.push(finding(
            "debugger-traces",
            Severity::Review,
            i18n::tr(K::InfluencesTracesTitle),
            K::InfluencesTracesText,
            rows,
        ));
    }
    Vec::new()
}

fn region_row(region: &UnbackedRegionInfo) -> Row {
    let mut facts = vec![
        format::format_bytes_loc(region.size_bytes),
        i18n::tr(if region.is_mapped {
            K::InfluencesRegionMapped
        } else {
            K::InfluencesRegionPrivate
        })
        .to_string(),
    ];
    if region.writable {
        facts.push(i18n::tr(K::InfluencesRegionWritable).to_string());
    }
    row(hex(region.base_address), facts.join(", "))
}

fn memory(facts: &Facts, scan: &MemoryScan, found: &mut Vec<Finding>) -> Vec<String> {
    let mut replaced: BTreeMap<&str, Vec<Row>> = BTreeMap::new();
    let (mut hidden, mut plain, mut plain_bytes) = (Vec::new(), Vec::new(), 0u64);
    for region in &scan.regions {
        if let Some(module) = region.inside_module.as_deref() {
            replaced.entry(module).or_default().push(region_row(region));
        } else if region.has_pe_header {
            hidden.push(region_row(region));
        } else {
            plain.push(region_row(region));
            plain_bytes = plain_bytes.saturating_add(region.size_bytes);
        }
    }
    if !hidden.is_empty() {
        found.push(finding(
            "hidden-pe",
            Severity::High,
            i18n::tr(K::InfluencesHiddenPeTitle),
            K::InfluencesHiddenPeText,
            hidden,
        ));
    }
    for (module, rows) in replaced {
        found.push(finding(
            format!("replaced-{module}"),
            Severity::High,
            i18n::trf(K::InfluencesReplacedTitle, &[module]),
            K::InfluencesReplacedText,
            rows,
        ));
    }
    if !scan.unlisted_images.is_empty() {
        found.push(finding(
            "unlisted",
            Severity::Review,
            i18n::tr(K::InfluencesUnlistedTitle),
            K::InfluencesUnlistedText,
            scan.unlisted_images
                .iter()
                .map(|image| {
                    path_row(
                        hex(image.base_address),
                        image
                            .path
                            .as_deref()
                            .unwrap_or(i18n::tr(K::InfluencesUnknownFile)),
                    )
                })
                .collect(),
        ));
    }
    if !plain.is_empty() {
        let count = plain.len().to_string();
        let size = format::format_bytes_loc(plain_bytes);
        found.push(match facts.jit {
            Some(runtime) => finding(
                "generated-code",
                Severity::Info,
                i18n::trf(K::InfluencesJitTitle, &[runtime, &count, &size]),
                K::InfluencesJitText,
                plain,
            ),
            None => finding(
                "generated-code",
                Severity::Review,
                i18n::trf(K::InfluencesCodeTitle, &[&count, &size]),
                K::InfluencesCodeText,
                plain,
            ),
        });
    }
    if scan.truncated {
        vec![i18n::tr(K::InfluencesMemoryTruncated).to_string()]
    } else {
        Vec::new()
    }
}

fn threads(facts: &Facts, starts: &ThreadStarts, found: &mut Vec<Finding>) -> Vec<String> {
    // Code that is there now, against an address whose DLL is long gone. Without
    // the memory scan nobody knows, so it counts as there.
    let in_code = |address: u64| match &facts.memory {
        Ok(scan) => {
            scan.truncated
                || scan.regions.iter().any(|region| {
                    address >= region.base_address
                        && address - region.base_address < region.size_bytes
                })
        }
        Err(_) => true,
    };
    let (live, gone): (Vec<_>, Vec<_>) = starts
        .outside
        .iter()
        .partition(|issue| in_code(issue.start_address));
    let rows = |issues: Vec<&ThreadStartIssue>| {
        issues
            .into_iter()
            .map(|issue| {
                row(
                    i18n::trf(K::InfluencesThreadRow, &[&issue.tid.to_string()]),
                    hex(issue.start_address),
                )
            })
            .collect::<Vec<_>>()
    };
    if !live.is_empty() {
        found.push(finding(
            "thread-start",
            Severity::High,
            i18n::tr(K::InfluencesThreadTitle),
            K::InfluencesThreadText,
            rows(live),
        ));
    }
    if !gone.is_empty() {
        found.push(finding(
            "thread-gone",
            Severity::Info,
            i18n::tr(K::InfluencesThreadGoneTitle),
            K::InfluencesThreadGoneText,
            rows(gone),
        ));
    }
    gap(K::InfluencesThreadsUnknown, starts.unknown)
}

fn gap(key: K, count: usize) -> Vec<String> {
    if count == 0 {
        Vec::new()
    } else {
        vec![i18n::trf(key, &[&count.to_string()])]
    }
}

fn breakpoints(info: &HardwareBreakpoints, found: &mut Vec<Finding>) -> Vec<String> {
    if !info.threads.is_empty() {
        let threads: Vec<String> = info.threads.iter().map(u32::to_string).collect();
        found.push(finding(
            "breakpoints",
            Severity::High,
            i18n::tr(K::InfluencesBreakpointTitle),
            K::InfluencesBreakpointText,
            vec![row(i18n::tr(K::InfluencesRowThreads), threads.join(", "))],
        ));
    }
    gap(K::InfluencesBreakpointsUnknown, info.unreadable)
}

fn patches(facts: &Facts, scan: &CodePatchScan, found: &mut Vec<Finding>) -> Vec<String> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum Target {
        Foreign(String),
        Outside,
        Unknown,
        Own,
    }
    let mut groups: BTreeMap<Target, Vec<Row>> = BTreeMap::new();
    for patch in &scan.patches {
        let place = match &patch.function {
            Some((name, 0)) => format!("{}!{name}", patch.module),
            Some((name, offset)) => format!("{}!{name}+{offset:#x}", patch.module),
            None => format!("{}!{:#x}", patch.module, patch.address),
        };
        let (target, value) = match &patch.target {
            PatchTarget::Module(path) => (
                if facts.own_modules.contains(&path.to_lowercase()) {
                    Target::Own
                } else {
                    Target::Foreign(path.clone())
                },
                file_name(path),
            ),
            PatchTarget::Outside(address) => (Target::Outside, hex(*address)),
            PatchTarget::Unknown => (Target::Unknown, hex(patch.address)),
        };
        groups.entry(target).or_default().push(row(place, value));
    }
    for (target, mut rows) in groups {
        let (key, severity, title, text) = match target {
            Target::Foreign(path) => {
                let title = i18n::trf(
                    K::InfluencesPatchForeignTitle,
                    &[&with_product(&file_name(&path))],
                );
                rows.insert(0, path_row(i18n::tr(K::InfluencesRowPath), &path));
                (
                    format!("patch-{path}"),
                    Severity::Review,
                    title,
                    K::InfluencesPatchText,
                )
            }
            Target::Outside => (
                "patch-outside".to_string(),
                Severity::Review,
                i18n::tr(K::InfluencesPatchOutsideTitle).to_string(),
                K::InfluencesPatchText,
            ),
            Target::Unknown => (
                "patch-unknown".to_string(),
                Severity::Review,
                i18n::tr(K::InfluencesPatchUnknownTitle).to_string(),
                K::InfluencesPatchText,
            ),
            Target::Own => (
                "patch-own".to_string(),
                Severity::Info,
                i18n::tr(K::InfluencesPatchOwnTitle).to_string(),
                K::InfluencesPatchOwnText,
            ),
        };
        found.push(finding(key, severity, title, text, rows));
    }
    let mut gaps = Vec::new();
    if !scan.skipped.is_empty() {
        gaps.push(i18n::trf(
            K::InfluencesPatchSkipped,
            &[&scan.skipped.join(", ")],
        ));
    }
    if scan.truncated {
        gaps.push(i18n::tr(K::InfluencesPatchTruncated).to_string());
    }
    gaps
}

/// The process access rights that matter here, by their Windows names.
fn access_names(access: u32) -> String {
    [
        (0x0020, "VM_WRITE"),
        (0x0008, "VM_OPERATION"),
        (0x0002, "CREATE_THREAD"),
        (0x0010, "VM_READ"),
    ]
    .into_iter()
    .filter(|(right, _)| access & right != 0)
    .map(|(_, name)| name)
    .collect::<Vec<_>>()
    .join(", ")
}

fn handles(facts: &Facts, audit: &HandleAudit, found: &mut Vec<Finding>) -> Vec<String> {
    let holder_row = |holder: &HandleHolderInfo| {
        let mut row = row(
            format!("{} (PID {})", with_product(&holder.name), holder.pid),
            access_names(holder.access),
        );
        row.actions.push(Action::ShowProcess {
            pid: holder.pid,
            name: holder.name.clone(),
        });
        if let Some(path) = &holder.path {
            row.actions.push(Action::OpenLocation(path.clone()));
        }
        row
    };
    let dir = |path: &str| {
        Path::new(path)
            .parent()
            .map(|dir| dir.to_string_lossy().to_lowercase())
    };
    let own_dir = dir(&facts.exe_path);
    let (mut own, mut readers) = (Vec::new(), Vec::new());
    for holder in &audit.holders {
        let related = facts
            .parent
            .as_ref()
            .is_some_and(|parent| parent.pid == holder.pid)
            || (own_dir.is_some() && holder.path.as_deref().and_then(dir) == own_dir);
        if related {
            own.push(holder_row(holder));
        } else if holder.can_modify() {
            found.push(finding(
                format!("handle-{}", holder.pid),
                Severity::Review,
                i18n::trf(
                    K::InfluencesHandleWriteTitle,
                    &[&with_product(&holder.name)],
                ),
                K::InfluencesHandleWriteText,
                vec![holder_row(holder)],
            ));
        } else {
            readers.push(holder_row(holder));
        }
    }
    for (key, rows, title, text) in [
        (
            "handle-read",
            readers,
            K::InfluencesHandleReadTitle,
            K::InfluencesHandleReadText,
        ),
        (
            "handle-own",
            own,
            K::InfluencesHandleOwnTitle,
            K::InfluencesHandleOwnText,
        ),
    ] {
        if !rows.is_empty() {
            let title = i18n::trf(title, &[&rows.len().to_string()]);
            found.push(finding(key, Severity::Info, title, text, rows));
        }
    }
    gap(K::InfluencesHandlesUnchecked, audit.unchecked)
}

fn modules(modules: &[InjectedModuleInfo], found: &mut Vec<Finding>) -> Vec<String> {
    let mut harmless = Vec::new();
    for module in modules {
        let has = |reason| module.reasons.contains(&reason);
        let proxy = has(InfluenceReason::ProxyDllSideload);
        let review = proxy
            || !module.signed
            || has(InfluenceReason::AppInitDLL)
            || has(InfluenceReason::IFEOVerifierDll)
            || has(InfluenceReason::KnownSuspiciousPath);
        let mut location = path_row(i18n::tr(K::InfluencesRowPath), &module.path);
        location
            .actions
            .insert(0, Action::ShowModule(module.base_address));
        if !review {
            location.label = with_product(&module.name);
            harmless.push(location);
            continue;
        }
        let reasons: Vec<&str> = module.reasons.iter().map(reason_label).collect();
        let name = with_product(&module.name);
        found.push(finding(
            format!("module-{:x}", module.base_address),
            Severity::Review,
            i18n::trf(
                if proxy {
                    K::InfluencesProxyTitle
                } else {
                    K::InfluencesModuleTitle
                },
                &[&name],
            ),
            if proxy {
                K::InfluencesProxyText
            } else {
                K::InfluencesModuleText
            },
            vec![
                location,
                row(i18n::tr(K::InfluencesRowReason), reasons.join(" + ")),
            ],
        ));
    }
    if !harmless.is_empty() {
        found.push(finding(
            "modules-signed",
            Severity::Info,
            i18n::trf(
                K::InfluencesSignedModulesTitle,
                &[&harmless.len().to_string()],
            ),
            K::InfluencesSignedModulesText,
            harmless,
        ));
    }
    Vec::new()
}

fn overlays(windows: &[OverlayWindowInfo], found: &mut Vec<Finding>) -> Vec<String> {
    /// From here on the overlay is as good as the whole window.
    const WHOLE_WINDOW_PCT: u8 = 90;
    let mut by_owner: BTreeMap<u32, Vec<&OverlayWindowInfo>> = BTreeMap::new();
    for window in windows {
        by_owner.entry(window.owner_pid).or_default().push(window);
    }
    for (pid, windows) in by_owner {
        let covering = windows
            .iter()
            .any(|window| window.click_through && window.coverage_pct >= WHOLE_WINDOW_PCT);
        let owner = &windows[0].owner_name;
        let name = if owner.is_empty() {
            format!("PID {pid}")
        } else {
            with_product(owner)
        };
        let rows = windows
            .iter()
            .map(|window| {
                let title = if window.title.is_empty() {
                    i18n::tr(K::InfluencesNoTitle)
                } else {
                    &window.title
                };
                let mut row = row(
                    title,
                    i18n::trf(K::InfluencesOverlayRow, &[&window.coverage_pct.to_string()]),
                );
                row.actions.push(Action::ShowProcess {
                    pid,
                    name: owner.clone(),
                });
                row
            })
            .collect();
        let key = format!("overlay-{pid}");
        found.push(if covering {
            finding(
                key,
                Severity::Review,
                i18n::trf(K::InfluencesOverlayClickTitle, &[&name]),
                K::InfluencesOverlayClickText,
                rows,
            )
        } else {
            finding(
                key,
                Severity::Info,
                i18n::trf(K::InfluencesOverlayTitle, &[&name]),
                K::InfluencesOverlayText,
                rows,
            )
        });
    }
    Vec::new()
}

fn vulkan(facts: &VulkanFacts, found: &mut Vec<Finding>) -> Vec<String> {
    if !facts.loaded.is_empty() {
        let rows = facts
            .loaded
            .iter()
            .map(|layer| {
                let label = if layer.description.is_empty() {
                    &layer.name
                } else {
                    &layer.description
                };
                path_row(label, &layer.library)
            })
            .collect::<Vec<_>>();
        found.push(finding(
            "vulkan",
            Severity::Info,
            i18n::trf(K::InfluencesVulkanTitle, &[&rows.len().to_string()]),
            K::InfluencesVulkanText,
            rows,
        ));
    }
    if facts.unreadable.is_empty() {
        Vec::new()
    } else {
        vec![i18n::trf(
            K::InfluencesVulkanUnreadable,
            &[&facts.unreadable.join(", ")],
        )]
    }
}

fn environment(variables: &[(String, String)], found: &mut Vec<Finding>) -> Vec<String> {
    if !variables.is_empty() {
        found.push(finding(
            "environment",
            Severity::Review,
            i18n::tr(K::InfluencesEnvironmentTitle),
            K::InfluencesEnvironmentText,
            variables
                .iter()
                .map(|(name, value)| row(name, value))
                .collect(),
        ));
    }
    Vec::new()
}

/// GlobalFlag with the names of the bits that matter here.
fn global_flag(flags: u32) -> String {
    let names: Vec<&str> = [
        (0x100, "Application Verifier"),
        (0x200, "SilentProcessExit"),
        (0x0200_0000, "Page Heap"),
    ]
    .into_iter()
    .filter(|(bit, _)| flags & bit != 0)
    .map(|(_, name)| name)
    .collect();
    if names.is_empty() {
        format!("{flags:#x}")
    } else {
        format!("{flags:#x} ({})", names.join(", "))
    }
}

fn ifeo(entry: &Option<IfeoEntry>, found: &mut Vec<Finding>) -> Vec<String> {
    let Some(entry) = entry else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (name, value) in [
        ("Debugger", entry.debugger.clone()),
        ("VerifierDlls", entry.verifier_dlls.clone()),
        ("GlobalFlag", entry.global_flag.map(global_flag)),
        ("MitigationOptions", entry.mitigation_options.clone()),
    ] {
        if let Some(value) = value {
            rows.push(row(name, value));
        }
    }
    if let Some(path) = &entry.filter_path {
        rows.push(row(i18n::tr(K::InfluencesRowFilter), path));
    }
    let (severity, title, text) = if entry.debugger.is_some() {
        (
            Severity::Review,
            K::InfluencesIfeoDebuggerTitle,
            K::InfluencesIfeoDebuggerText,
        )
    } else if entry.verifier_dlls.is_some() {
        (
            Severity::Review,
            K::InfluencesIfeoVerifierTitle,
            K::InfluencesIfeoVerifierText,
        )
    } else {
        (
            Severity::Info,
            K::InfluencesIfeoOtherTitle,
            K::InfluencesIfeoOtherText,
        )
    };
    let title = i18n::trf(title, &[&entry.exe_name]);
    found.push(finding("ifeo", severity, title, text, rows));
    Vec::new()
}

fn global_dlls(
    (appinit, appcert): &(AppInitConfig, Vec<String>),
    found: &mut Vec<Finding>,
) -> Vec<String> {
    let rows = |dlls: &[String]| dlls.iter().map(|dll| path_row("", dll)).collect::<Vec<_>>();
    if !appinit.dlls.is_empty() {
        let (severity, title, text) = if appinit.disabled_by_secure_boot {
            (
                Severity::Info,
                K::InfluencesAppInitOffTitle,
                K::InfluencesAppInitOffText,
            )
        } else {
            (
                Severity::Review,
                K::InfluencesAppInitTitle,
                K::InfluencesAppInitText,
            )
        };
        let rows = rows(&appinit.dlls);
        found.push(finding("appinit", severity, i18n::tr(title), text, rows));
    }
    if !appcert.is_empty() {
        found.push(finding(
            "appcert",
            Severity::Review,
            i18n::tr(K::InfluencesAppCertTitle),
            K::InfluencesAppCertText,
            rows(appcert),
        ));
    }
    Vec::new()
}

fn silent_exit(
    facts: &Facts,
    entry: Option<&SilentProcessExitInfo>,
    found: &mut Vec<Finding>,
) -> Vec<String> {
    /// `FLG_MONITOR_SILENT_PROCESS_EXIT`
    const MONITOR_EXIT: u32 = 0x200;
    let Some(entry) = entry else {
        return Vec::new();
    };
    // An IFEO entry that could not be read does not switch this one off.
    let inactive = facts.ifeo.as_ref().is_ok_and(|ifeo| {
        ifeo.as_ref()
            .and_then(|ifeo| ifeo.global_flag)
            .is_none_or(|flags| flags & MONITOR_EXIT == 0)
    });
    let mut rows = Vec::new();
    for (name, value) in [
        ("MonitorProcess", entry.monitor_process.clone()),
        ("LocalDumpFolder", entry.local_dump_folder.clone()),
        (
            "ReportingMode",
            entry.reporting_mode.map(|mode| format!("{mode:#x}")),
        ),
        ("DumpType", entry.dump_type.map(|kind| format!("{kind:#x}"))),
    ] {
        if let Some(value) = value {
            rows.push(row(name, value));
        }
    }
    if inactive {
        rows.push(row("", i18n::tr(K::InfluencesSilentExitInactive)));
    }
    let starts = entry.monitor_process.is_some() && !inactive;
    found.push(finding(
        "silent-exit",
        if starts {
            Severity::Review
        } else {
            Severity::Info
        },
        i18n::tr(if starts {
            K::InfluencesSilentExitTitle
        } else {
            K::InfluencesSilentExitInfoTitle
        }),
        K::InfluencesSilentExitText,
        rows,
    ));
    Vec::new()
}

fn compat(layers: &[AppCompatLayerInfo], found: &mut Vec<Finding>) -> Vec<String> {
    if !layers.is_empty() {
        found.push(finding(
            "compat",
            Severity::Info,
            i18n::tr(K::InfluencesCompatTitle),
            K::InfluencesCompatText,
            layers
                .iter()
                .map(|layer| {
                    row(
                        i18n::tr(if layer.per_user {
                            K::InfluencesCompatUser
                        } else {
                            K::InfluencesCompatMachine
                        }),
                        &layer.flags,
                    )
                })
                .collect(),
        ));
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::model::{CodePatchInfo, UnlistedImageInfo};

    fn quiet() -> Facts {
        Facts {
            examined: true,
            exe_path: r"C:\Apps\App\app.exe".into(),
            jit: None,
            parent: None,
            own_modules: HashSet::new(),
            modules: Ok(Vec::new()),
            memory: Ok(MemoryScan::default()),
            threads: Ok(ThreadStarts::default()),
            debugger: Ok(DebuggerInfo {
                debug_port: Some(false),
                ..Default::default()
            }),
            breakpoints: Ok(HardwareBreakpoints::default()),
            patches: Ok(CodePatchScan::default()),
            handles: Ok(HandleAudit::default()),
            overlays: Ok(Vec::new()),
            vulkan: Ok(VulkanFacts::default()),
            environment: Ok(Vec::new()),
            ifeo: Ok(None),
            appinit: Ok(AppInitConfig::default()),
            appcert: Ok(Vec::new()),
            silent_exit: Ok(None),
            compat: Ok(Vec::new()),
        }
    }

    fn severity_of(report: &Report, key: &str) -> Option<Severity> {
        report
            .findings
            .iter()
            .find(|finding| finding.key == key)
            .map(|finding| finding.severity)
    }

    fn region(base: u64) -> UnbackedRegionInfo {
        UnbackedRegionInfo {
            base_address: base,
            size_bytes: 0x1000,
            writable: true,
            is_mapped: false,
            has_pe_header: false,
            inside_module: None,
        }
    }

    #[test]
    fn a_quiet_process_is_clean_in_every_check() {
        let report = build(&quiet());
        assert!(report.findings.is_empty() && report.limited.is_empty());
        assert_eq!(report.clean, CHECKS.map(i18n::tr));
        assert_eq!(report.verdict(), i18n::tr(K::InfluencesVerdictNone));
    }

    /// Regression: with the module list refused, the page claimed that there
    /// was no executable memory outside of modules and no debugger.
    #[test]
    fn a_refused_check_is_never_reported_as_clean() {
        fn no<T>() -> Check<T> {
            Err("access denied".into())
        }
        let facts = Facts {
            modules: no(),
            memory: no(),
            threads: no(),
            debugger: no(),
            breakpoints: no(),
            patches: no(),
            handles: no(),
            overlays: no(),
            vulkan: no(),
            environment: no(),
            ifeo: no(),
            appinit: no(),
            appcert: no(),
            silent_exit: no(),
            compat: no(),
            ..quiet()
        };
        let report = build(&facts);
        assert!(report.clean.is_empty() && report.findings.is_empty());
        assert_eq!(report.limited.len(), CHECKS.len());
        assert_eq!(report.verdict(), i18n::tr(K::InfluencesVerdictLimited));
        assert!(report.to_text("app").contains("access denied"));
    }

    /// What nobody looked at is neither clean nor refused, and the page does not
    /// claim that there are no influences.
    #[test]
    fn checks_that_wait_for_the_user_are_reported_as_such() {
        let report = build(&Facts {
            examined: false,
            ..quiet()
        });
        assert_eq!(report.waiting, EXAMINING.map(i18n::tr));
        assert_eq!(report.clean.len(), CHECKS.len() - EXAMINING.len());
        assert!(report.limited.is_empty() && report.findings.is_empty());
        assert_eq!(report.verdict(), i18n::tr(K::InfluencesVerdictWaiting));
        assert!(
            report
                .to_text("app")
                .contains(i18n::tr(K::InfluencesGroupWaiting))
        );
    }

    #[test]
    fn a_partial_check_is_limited_even_without_a_finding() {
        let facts = Facts {
            threads: Ok(ThreadStarts {
                outside: Vec::new(),
                unknown: 3,
            }),
            breakpoints: Ok(HardwareBreakpoints {
                threads: Vec::new(),
                unreadable: 1,
            }),
            handles: Ok(HandleAudit {
                holders: Vec::new(),
                unchecked: 20,
            }),
            memory: Ok(MemoryScan {
                truncated: true,
                ..Default::default()
            }),
            patches: Ok(CodePatchScan {
                skipped: vec!["dxgi.dll".into()],
                ..Default::default()
            }),
            ..quiet()
        };
        let report = build(&facts);
        assert_eq!(report.limited.len(), 5);
        assert_eq!(report.clean.len(), CHECKS.len() - 5);
    }

    #[test]
    fn generated_code_is_judged_by_the_runtime() {
        let scan = |region| {
            Ok(MemoryScan {
                regions: vec![region],
                ..Default::default()
            })
        };
        let plain = Facts {
            memory: scan(region(0x1000)),
            ..quiet()
        };
        let key = "generated-code";
        assert_eq!(severity_of(&build(&plain), key), Some(Severity::Review));
        let jit = Facts {
            jit: Some(".NET"),
            ..plain
        };
        assert_eq!(severity_of(&build(&jit), key), Some(Severity::Info));
        // A PE header is no product of a JIT compiler.
        let hidden = Facts {
            memory: scan(UnbackedRegionInfo {
                has_pe_header: true,
                ..region(0x1000)
            }),
            ..jit
        };
        assert_eq!(
            severity_of(&build(&hidden), "hidden-pe"),
            Some(Severity::High)
        );
    }

    #[test]
    fn a_thread_counts_only_where_there_is_code() {
        let facts = Facts {
            memory: Ok(MemoryScan {
                regions: vec![region(0x1000)],
                unlisted_images: vec![UnlistedImageInfo {
                    base_address: 0x9000,
                    path: None,
                }],
                truncated: false,
            }),
            threads: Ok(ThreadStarts {
                outside: vec![
                    ThreadStartIssue {
                        tid: 1,
                        start_address: 0x1800,
                    },
                    ThreadStartIssue {
                        tid: 2,
                        start_address: 0x5000,
                    },
                ],
                unknown: 0,
            }),
            ..quiet()
        };
        let report = build(&facts);
        assert_eq!(severity_of(&report, "thread-start"), Some(Severity::High));
        assert_eq!(severity_of(&report, "thread-gone"), Some(Severity::Info));
        assert_eq!(severity_of(&report, "unlisted"), Some(Severity::Review));
        assert_eq!(report.worst(), Some(Severity::High));
        assert!(
            report.findings.is_sorted_by_key(|finding| finding.severity),
            "the most serious findings come first"
        );
    }

    #[test]
    fn the_launcher_holding_a_handle_is_not_an_intruder() {
        let holder = |pid, path: &str, access| HandleHolderInfo {
            pid,
            name: "x.exe".into(),
            path: Some(path.into()),
            access,
        };
        let facts = Facts {
            parent: Some(InfluenceParentInfo {
                pid: 10,
                name: "launcher.exe".into(),
                path: None,
            }),
            handles: Ok(HandleAudit {
                holders: vec![
                    holder(10, r"C:\Launcher\l.exe", 0x1F_FFFF),
                    holder(11, r"c:\apps\app\helper.exe", 0x1F_FFFF),
                    holder(12, r"C:\Else\x.exe", 0x0010),
                    holder(13, r"C:\Else\y.exe", 0x0020),
                ],
                unchecked: 0,
            }),
            ..quiet()
        };
        let report = build(&facts);
        assert_eq!(report.count(Severity::Review), 1);
        assert_eq!(severity_of(&report, "handle-13"), Some(Severity::Review));
        let own = report.findings.iter().find(|f| f.key == "handle-own");
        assert_eq!(own.map(|finding| finding.rows.len()), Some(2));
        assert_eq!(severity_of(&report, "handle-read"), Some(Severity::Info));
    }

    #[test]
    fn patches_are_grouped_by_where_they_lead() {
        let patch = |target| CodePatchInfo {
            module: "ntdll.dll".into(),
            address: 0x7000,
            function: Some(("NtClose".into(), 0)),
            target,
        };
        let facts = Facts {
            own_modules: HashSet::from([r"c:\apps\app\own.dll".to_string()]),
            patches: Ok(CodePatchScan {
                patches: vec![
                    patch(PatchTarget::Module(r"C:\Apps\App\own.dll".into())),
                    patch(PatchTarget::Module(r"D:\RTSSHooks64.dll".into())),
                    patch(PatchTarget::Module(r"D:\RTSSHooks64.dll".into())),
                    patch(PatchTarget::Outside(0x1234)),
                ],
                compared: 1,
                ..Default::default()
            }),
            ..quiet()
        };
        let report = build(&facts);
        assert_eq!(severity_of(&report, "patch-own"), Some(Severity::Info));
        assert_eq!(
            severity_of(&report, "patch-outside"),
            Some(Severity::Review)
        );
        let foreign = report
            .findings
            .iter()
            .find(|finding| finding.key == r"patch-D:\RTSSHooks64.dll")
            .expect("one finding per target");
        assert_eq!(foreign.rows.len(), 3, "the path and both functions");
        assert!(foreign.title.contains("RivaTuner"));
    }

    #[test]
    fn modules_split_by_signature_and_lead_to_the_modules_page() {
        let module = |base, signed, reasons| InjectedModuleInfo {
            name: "a.dll".into(),
            path: r"D:\x\a.dll".into(),
            base_address: base,
            size_bytes: 1,
            reasons,
            signed,
        };
        let outside = InfluenceReason::ExternalDirectory;
        let facts = Facts {
            modules: Ok(vec![
                module(1, true, vec![outside]),
                module(2, true, vec![outside, InfluenceReason::NoOriginThreads]),
                module(3, false, vec![outside, InfluenceReason::Unsigned]),
            ]),
            ..quiet()
        };
        let report = build(&facts);
        assert_eq!(severity_of(&report, "module-3"), Some(Severity::Review));
        assert_eq!(severity_of(&report, "modules-signed"), Some(Severity::Info));
        assert_eq!(
            report.findings.len(),
            2,
            "no own threads is no reason alone"
        );
        assert!(
            report.findings[0].rows[0]
                .actions
                .contains(&Action::ShowModule(3))
        );
    }

    #[test]
    fn exit_monitoring_needs_its_global_flag() {
        let entry = SilentProcessExitInfo {
            exe_name: "app.exe".into(),
            reporting_mode: Some(1),
            monitor_process: Some(r"C:\m.exe".into()),
            local_dump_folder: None,
            dump_type: None,
        };
        let with = |ifeo| {
            severity_of(
                &build(&Facts {
                    silent_exit: Ok(Some(entry.clone())),
                    ifeo,
                    ..quiet()
                }),
                "silent-exit",
            )
        };
        assert_eq!(with(Ok(None)), Some(Severity::Info));
        assert_eq!(with(Err("denied".into())), Some(Severity::Review));
        assert_eq!(
            with(Ok(Some(IfeoEntry {
                global_flag: Some(0x200),
                ..Default::default()
            }))),
            Some(Severity::Review)
        );
    }
}
