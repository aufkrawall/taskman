//! Details tab: dense process table with stable column ids and an optional
//! System Informer-style literal parent/child tree.
//!
//! Sorting is keyed by [`ColumnId`], never by positional index. Missing
//! telemetry renders as "—"/"Unknown", never as a fabricated zero.

use eframe::egui;
use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tm_core::format;
use tm_core::i18n::{self, K};
use tm_core::model::{
    DumpType, PriorityClass, ProcStatus, ProcessEntry, UacVirtualization, is_plausible_parent,
};
use tm_core::settings::{ChildCoreTypePolicy, ChildPriorityPolicy, CoreTypePreference};

use crate::app::TaskManApp;
use crate::icons::Icon;
use crate::search;
use crate::tabs::value_columns;
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, TmColumn};

type AffinityLoadResult = Arc<Mutex<Option<std::result::Result<(u64, u64), String>>>>;
#[cfg(target_os = "windows")]
type ProcessSecurityLoadResult =
    Arc<Mutex<Option<std::result::Result<tm_platform::win::ProcessSecurityInfo, String>>>>;
#[cfg(target_os = "linux")]
type ProcessEvidenceLoadResult = Arc<
    Mutex<Option<std::result::Result<tm_platform::linux_core_service::ProcessEvidence, String>>>,
>;

#[derive(Debug, Clone)]
pub struct AffinityDialog {
    pub identity: crate::app::ProcessIdentity,
    pub targets: Vec<crate::app::ProcessIdentity>,
    pub mask: Option<u64>,
    pub system_mask: Option<u64>,
    pub error: Option<String>,
    pub load_result: AffinityLoadResult,
    pub save_for_program: bool,
    pub rule_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub enum ProcessPropertiesTab {
    General,
    Statistics,
    Threads,
    Modules,
    Network,
    Services,
    Io,
    Security,
    Influences,
}

pub struct ProcessPropertiesDialog {
    pub identity: crate::app::ProcessIdentity,
    tab: ProcessPropertiesTab,
    // The list pages query only while they are shown; their state lives as
    // long as the dialog so switching pages keeps selection and history.
    threads: crate::tabs::threads::State,
    modules: crate::tabs::modules::State,
    network: crate::tabs::connections::State,
    services: crate::tabs::hosted_services::State,
    io: crate::tabs::process_io::State,
    influences: crate::tabs::influences::State,
    #[cfg(target_os = "windows")]
    security: Option<tm_platform::win::ProcessSecurityInfo>,
    #[cfg(target_os = "windows")]
    security_error: Option<String>,
    #[cfg(target_os = "windows")]
    security_load_result: ProcessSecurityLoadResult,
    #[cfg(target_os = "windows")]
    security_started: bool,
    #[cfg(target_os = "linux")]
    evidence: Option<tm_platform::linux_core_service::ProcessEvidence>,
    #[cfg(target_os = "linux")]
    evidence_error: Option<String>,
    #[cfg(target_os = "linux")]
    evidence_load_result: ProcessEvidenceLoadResult,
    #[cfg(target_os = "linux")]
    evidence_started: bool,
}

pub fn open_process_properties(app: &mut TaskManApp, identity: crate::app::ProcessIdentity) {
    let process_name = app
        .latest_snapshot()
        .and_then(|snapshot| {
            process_properties_target(&snapshot, &identity)
                .map(|process| process.shown_name().to_string())
        })
        .unwrap_or_else(|| identity.pid.to_string());
    let threads = crate::tabs::threads::State::new(app);
    let modules = crate::tabs::modules::State::for_process(app, identity.clone(), process_name);
    app.proc_props = Some(ProcessPropertiesDialog {
        identity,
        tab: ProcessPropertiesTab::General,
        threads,
        modules,
        network: Default::default(),
        services: Default::default(),
        io: Default::default(),
        influences: Default::default(),
        #[cfg(target_os = "windows")]
        security: None,
        #[cfg(target_os = "windows")]
        security_error: None,
        #[cfg(target_os = "windows")]
        security_load_result: Arc::new(Mutex::new(None)),
        #[cfg(target_os = "windows")]
        security_started: false,
        #[cfg(target_os = "linux")]
        evidence: None,
        #[cfg(target_os = "linux")]
        evidence_error: None,
        #[cfg(target_os = "linux")]
        evidence_load_result: Arc::new(Mutex::new(None)),
        #[cfg(target_os = "linux")]
        evidence_started: false,
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColumnId {
    Name,
    Pid,
    Status,
    User,
    UserSid,
    Cpu,
    Memory,
    Network,
    NetworkReceive,
    NetworkSend,
    Platform,
    Elevated,
    Uac,
    GpuUtil,
    GpuEngine,
    Priority,
    Threads,
    Handles,
    CpuTime,
    Commit,
    PeakMemory,
    WorkingSet,
    SharedWorkingSet,
    GpuDedicated,
    GpuShared,
    Description,
    Publisher,
    ParentPid,
    SessionId,
    ImagePath,
    PageFaults,
    IoTotal,
    IoRead,
    IoWrite,
    DiskActivity,
    IoOps,
    HardFaults,
    CommandLine,
}

impl ColumnId {
    pub fn compare(self, a: &ProcessEntry, b: &ProcessEntry) -> CmpOrdering {
        match self {
            // Sorts by what `detail_name` renders: the image name.
            ColumnId::Name => tablekit::cmp_ignore_case(&a.name, &b.name),
            ColumnId::Pid => a.pid.cmp(&b.pid),
            ColumnId::Status => status_rank(a.status).cmp(&status_rank(b.status)),
            ColumnId::User => cmp_option_str(a.user.as_deref(), b.user.as_deref()),
            ColumnId::UserSid => cmp_option_str(a.user_sid.as_deref(), b.user_sid.as_deref()),
            ColumnId::Cpu => a
                .cpu_pct
                .partial_cmp(&b.cpu_pct)
                .unwrap_or(CmpOrdering::Equal),
            ColumnId::Memory => a.mem_bytes.cmp(&b.mem_bytes),
            ColumnId::Network => cmp_option_f64(process_network_rate(a), process_network_rate(b)),
            ColumnId::NetworkReceive => cmp_option_f64(a.net_recv_bps, b.net_recv_bps),
            ColumnId::NetworkSend => cmp_option_f64(a.net_sent_bps, b.net_sent_bps),
            ColumnId::Platform => a.wow64.cmp(&b.wow64),
            ColumnId::Elevated => a.elevated.cmp(&b.elevated),
            ColumnId::Uac => uac_rank(a.uac_virtualization).cmp(&uac_rank(b.uac_virtualization)),
            ColumnId::GpuUtil => a
                .gpu_util_pct
                .partial_cmp(&b.gpu_util_pct)
                .unwrap_or(CmpOrdering::Equal),
            ColumnId::GpuEngine => {
                cmp_option_str(a.gpu_engine_label.as_deref(), b.gpu_engine_label.as_deref())
            }
            ColumnId::Priority => a.priority.cmp(&b.priority),
            ColumnId::Threads => a.threads.cmp(&b.threads),
            ColumnId::Handles => a.handles.cmp(&b.handles),
            ColumnId::CpuTime => cmp_option_f64(a.cpu_time_s, b.cpu_time_s),
            ColumnId::Commit => a.commit_bytes.cmp(&b.commit_bytes),
            ColumnId::PeakMemory => a.peak_mem_bytes.cmp(&b.peak_mem_bytes),
            ColumnId::WorkingSet => a.working_set_bytes.cmp(&b.working_set_bytes),
            ColumnId::SharedWorkingSet => a
                .shared_working_set_bytes()
                .cmp(&b.shared_working_set_bytes()),
            ColumnId::GpuDedicated => a.gpu_dedicated_bytes.cmp(&b.gpu_dedicated_bytes),
            ColumnId::GpuShared => a.gpu_shared_bytes.cmp(&b.gpu_shared_bytes),
            ColumnId::Description => cmp_option_str(
                a.description.as_deref().or(Some(a.display.as_str())),
                b.description.as_deref().or(Some(b.display.as_str())),
            ),
            ColumnId::Publisher => cmp_option_str(a.company.as_deref(), b.company.as_deref()),
            ColumnId::ParentPid => a.ppid.cmp(&b.ppid),
            ColumnId::SessionId => a.session_id.cmp(&b.session_id),
            ColumnId::ImagePath => cmp_option_str(
                a.exe_path.as_ref().and_then(|path| path.to_str()),
                b.exe_path.as_ref().and_then(|path| path.to_str()),
            ),
            ColumnId::PageFaults => a.page_faults_per_s.cmp(&b.page_faults_per_s),
            ColumnId::IoTotal => process_io_total_rate(a)
                .partial_cmp(&process_io_total_rate(b))
                .unwrap_or(CmpOrdering::Equal),
            ColumnId::IoRead => a.disk_read_total.cmp(&b.disk_read_total),
            ColumnId::IoWrite => a.disk_write_total.cmp(&b.disk_write_total),
            ColumnId::DiskActivity => cmp_option_f64(
                a.disk_active_pct.map(f64::from),
                b.disk_active_pct.map(f64::from),
            ),
            ColumnId::IoOps => cmp_option_f64(a.io_ops_per_s, b.io_ops_per_s),
            ColumnId::HardFaults => cmp_option_f64(a.hard_faults_per_s, b.hard_faults_per_s),
            ColumnId::CommandLine => {
                cmp_option_str(a.command_line.as_deref(), b.command_line.as_deref())
            }
        }
    }
}

/// Order the Details list is presented in.
///
/// The Name column has a third state that no direction flag can express:
/// children strictly under their parent in creation order, with no
/// alphabetical (or any other) reordering at all. That state IS the process
/// tree — there is no separate tree switch. System Informer works the same
/// way: click Name until the arrow disappears and the hierarchy appears, and
/// click any other column to leave it and sort by that column alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortOrder {
    Ascending,
    Descending,
    /// No column sort at all — the literal parent/child tree. Reachable only
    /// from [`ColumnId::Name`]; every other column is a plain flat list, so
    /// clicking one leaves the tree.
    Hierarchical,
}

impl SortOrder {
    /// Direction to sort in. Hierarchical order sorts nothing, but siblings
    /// still need a deterministic tie-break, and ascending creation order is
    /// what "hierarchical" means.
    pub fn ascending(self) -> bool {
        !matches!(self, SortOrder::Descending)
    }

    /// Arrow the header should draw, or `None` when no column is sorted.
    pub fn arrow(self) -> Option<bool> {
        match self {
            SortOrder::Ascending => Some(true),
            SortOrder::Descending => Some(false),
            SortOrder::Hierarchical => None,
        }
    }

    /// Next state when the user clicks the column that is ALREADY sorted.
    /// `offers_hierarchy` is true only for the Name column.
    fn next(self, offers_hierarchy: bool) -> Self {
        match (self, offers_hierarchy) {
            (SortOrder::Ascending, _) => SortOrder::Descending,
            (SortOrder::Descending, true) => SortOrder::Hierarchical,
            (SortOrder::Descending, false) => SortOrder::Ascending,
            (SortOrder::Hierarchical, _) => SortOrder::Ascending,
        }
    }

    /// Whether `cid` can reach [`SortOrder::Hierarchical`] at all.
    fn offered_by(cid: ColumnId) -> bool {
        cid == ColumnId::Name
    }

    /// Persisted form. The hierarchy flag is only honored for the column
    /// that can produce it, so a hand-edited config cannot leave the table
    /// unsorted under, say, the CPU column.
    pub fn from_saved(cid: ColumnId, ascending: bool, hierarchical: bool) -> Self {
        match (hierarchical && Self::offered_by(cid), ascending) {
            (true, _) => SortOrder::Hierarchical,
            (false, true) => SortOrder::Ascending,
            (false, false) => SortOrder::Descending,
        }
    }
}

fn status_rank(s: ProcStatus) -> u8 {
    match s {
        ProcStatus::Running => 0,
        ProcStatus::Suspended => 1,
        ProcStatus::NotResponding => 2,
    }
}

fn uac_rank(v: Option<UacVirtualization>) -> u8 {
    match v {
        None => 3,
        Some(UacVirtualization::Disabled) => 0,
        Some(UacVirtualization::Enabled) => 1,
        Some(UacVirtualization::NotAllowed) => 2,
        Some(UacVirtualization::Unknown) => 3,
    }
}

fn cmp_option_str(a: Option<&str>, b: Option<&str>) -> CmpOrdering {
    match (a, b) {
        (Some(x), Some(y)) => tablekit::cmp_ignore_case(x, y),
        (Some(_), None) => CmpOrdering::Less,
        (None, Some(_)) => CmpOrdering::Greater,
        (None, None) => CmpOrdering::Equal,
    }
}

fn cmp_option_f64(a: Option<f64>, b: Option<f64>) -> CmpOrdering {
    match (a, b) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(CmpOrdering::Equal),
        (Some(_), None) => CmpOrdering::Less,
        (None, Some(_)) => CmpOrdering::Greater,
        (None, None) => CmpOrdering::Equal,
    }
}

/// Combined current network rate without turning missing telemetry into zero.
/// A measured zero in either/both directions remains a real measurement.
fn process_network_rate(process: &ProcessEntry) -> Option<f64> {
    match (process.net_recv_bps, process.net_sent_bps) {
        (None, None) => None,
        (recv, sent) => Some(recv.unwrap_or(0.0) + sent.unwrap_or(0.0)),
    }
}

/// Combined current disk I/O throughput (read + write), in bytes per second.
fn process_io_total_rate(process: &ProcessEntry) -> f64 {
    process.disk_read_bps + process.disk_write_bps
}

fn io_total_label() -> &'static str {
    match i18n::lang() {
        i18n::Lang::De => "E/A gesamt",
        i18n::Lang::En => "I/O total",
    }
}

#[derive(Clone, Copy)]
struct ColSpec {
    cid: ColumnId,
    col: fn() -> TmColumn,
    default_visible: bool,
}

impl ColSpec {
    /// Stable schema id (the `TmColumn` id widths are persisted under).
    fn id(self) -> &'static str {
        (self.col)().id
    }

    fn label(self) -> &'static str {
        (self.col)().label
    }
}

/// Attach a measurement note the platform alone can justify: the Linux data
/// behind a column means something else than the Windows data, so the header
/// says so only there and a Windows user reads no disclaimer.
fn with_linux_note(col: TmColumn, note: K) -> TmColumn {
    if cfg!(target_os = "linux") {
        col.with_tooltip(i18n::tr(note))
    } else {
        col
    }
}

const COLUMNS: &[ColSpec] = &[
    ColSpec {
        cid: ColumnId::Name,
        col: || {
            TmColumn::text("name", i18n::tr(K::ColName), 340.0)
                .with_tooltip(i18n::tr(K::NameColumnTreeHint))
        },
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::Pid,
        col: || TmColumn::text("pid", i18n::tr(K::ColPid), 90.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::Status,
        col: || TmColumn::text("status", i18n::tr(K::ColStatus), 150.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::User,
        col: || TmColumn::text("user", i18n::tr(K::ColUsername), 120.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::UserSid,
        col: || TmColumn::text("usersid", i18n::tr(K::PropUserSid), 150.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::Cpu,
        col: || TmColumn::num("cpu", i18n::tr(K::ColCpu), 64.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::Memory,
        col: || {
            // Linux reads the private working set from smaps_rollup and falls
            // back to RSS where it cannot, so the header names both.
            let (label, tip) = if cfg!(target_os = "linux") {
                (K::ColMemoryPrivateWs, K::TipMemoryLinuxFallback)
            } else if cfg!(target_os = "windows") {
                (K::ColMemoryPrivateWs, K::TipMemoryWsPrivate)
            } else {
                (K::ColMemoryRss, K::TipMemoryRss)
            };
            TmColumn::num("mem", i18n::tr(label), 160.0).with_tooltip(i18n::tr(tip))
        },
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::Network,
        col: || {
            with_linux_note(
                TmColumn::num("net", i18n::tr(K::ColNetwork), 115.0),
                K::TipNetLinuxTcpOnly,
            )
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::NetworkReceive,
        col: || {
            with_linux_note(
                TmColumn::num("netrecv", i18n::tr(K::PropNetworkReceive), 140.0),
                K::TipNetLinuxTcpOnly,
            )
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::NetworkSend,
        col: || {
            with_linux_note(
                TmColumn::num("netsend", i18n::tr(K::PropNetworkSend), 130.0),
                K::TipNetLinuxTcpOnly,
            )
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::Platform,
        col: || TmColumn::text("platform", i18n::tr(K::ColPlatform), 90.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::Elevated,
        col: || TmColumn::text("elevated", i18n::tr(K::ColElevated), 110.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::Uac,
        col: || TmColumn::text("uac", i18n::tr(K::ColUac), 160.0),
        // UAC file/registry virtualization exists only on Windows; elsewhere
        // every row would read "Unknown". Still selectable from the menu.
        default_visible: cfg!(target_os = "windows"),
    },
    ColSpec {
        cid: ColumnId::GpuUtil,
        col: || TmColumn::num("gpu", i18n::tr(K::ColGpu), 80.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::GpuEngine,
        col: || TmColumn::text("gpuengine", i18n::tr(K::ColGpuEngine), 170.0),
        default_visible: true,
    },
    ColSpec {
        cid: ColumnId::Priority,
        col: || TmColumn::text("priority", i18n::tr(K::Priority), 130.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::Threads,
        col: || TmColumn::num("threads", i18n::tr(K::StatThreads), 90.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::Handles,
        // Linux counts open file descriptors here, not the kernel handles the
        // column is named after; the id and label stay shared.
        col: || {
            with_linux_note(
                TmColumn::num("handles", i18n::tr(K::StatHandles), 90.0),
                K::TipHandlesLinuxFds,
            )
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::CpuTime,
        col: || TmColumn::num("cputime", i18n::tr(K::ColCpuTime), 110.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::Commit,
        col: || {
            TmColumn::num("commit", i18n::tr(K::ColCommitSize), 130.0)
                .with_tooltip(i18n::tr(K::TipCommitSize))
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::PeakMemory,
        col: || {
            TmColumn::num("peakmem", i18n::tr(K::ColPeakWorkingSet), 145.0)
                .with_tooltip(i18n::tr(K::TipPeakWorkingSet))
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::WorkingSet,
        col: || {
            TmColumn::num("workingset", i18n::tr(K::ColWorkingSet), 130.0)
                .with_tooltip(i18n::tr(K::TipWorkingSet))
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::SharedWorkingSet,
        col: || {
            TmColumn::num("sharedworkingset", i18n::tr(K::ColSharedWorkingSet), 140.0)
                .with_tooltip(i18n::tr(K::TipSharedWorkingSet))
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::GpuDedicated,
        col: || TmColumn::num("gpudedicated", i18n::tr(K::PropGpuDedicated), 165.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::GpuShared,
        col: || TmColumn::num("gpushared", i18n::tr(K::PropGpuShared), 155.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::Description,
        col: || TmColumn::text("description", i18n::tr(K::ColDescription), 260.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::Publisher,
        col: || TmColumn::text("publisher", i18n::tr(K::ColPublisher), 220.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::ParentPid,
        col: || TmColumn::num("ppid", i18n::tr(K::ColParentPid), 110.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::SessionId,
        col: || TmColumn::num("session", i18n::tr(K::ColSessionId), 100.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::ImagePath,
        col: || TmColumn::text("imagepath", i18n::tr(K::ColImagePath), 360.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::PageFaults,
        col: || TmColumn::num("pagefaults", i18n::tr(K::ColPageFaults), 120.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::IoTotal,
        col: || TmColumn::num("iototal", io_total_label(), 145.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::IoRead,
        col: || TmColumn::num("ioread", i18n::tr(K::ColIoRead), 145.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::IoWrite,
        col: || TmColumn::num("iowrite", i18n::tr(K::ColIoWrite), 155.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::DiskActivity,
        col: || {
            with_linux_note(
                TmColumn::num("diskactivity", i18n::tr(K::ColDiskActivity), 150.0),
                K::TipDiskActiveLinuxEstimate,
            )
        },
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::IoOps,
        col: || TmColumn::num("ioops", i18n::tr(K::ColIoOps), 140.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::HardFaults,
        col: || TmColumn::num("hardfaults", i18n::tr(K::ColHardFaults), 150.0),
        default_visible: false,
    },
    ColSpec {
        cid: ColumnId::CommandLine,
        col: || TmColumn::text("commandline", i18n::tr(K::PropCommandLine), 360.0),
        default_visible: false,
    },
];

fn spec_for(cid: ColumnId) -> ColSpec {
    *COLUMNS
        .iter()
        .find(|spec| spec.cid == cid)
        .expect("known Details column")
}

fn id_of(cid: ColumnId) -> &'static str {
    spec_for(cid).id()
}

fn cid_from_id(id: &str) -> Option<ColumnId> {
    COLUMNS
        .iter()
        .find(|spec| spec.id() == id)
        .map(|spec| spec.cid)
}

/// Built-in display order, for order-persistence diffing.
fn default_order_ids() -> Vec<String> {
    COLUMNS.iter().map(|spec| spec.id().to_string()).collect()
}

pub struct State {
    pub sort_col: ColumnId,
    pub sort_order: SortOrder,
    pub filter: String,
    pub cache: Option<Cache>,
    pub visible: BTreeSet<ColumnId>,
    /// Stable display order. Hidden columns remain here so toggling them back
    /// on never destroys the user's relative ordering of active columns.
    pub order: Vec<ColumnId>,
    pub select_columns_open: bool,
    /// Expanded process identities for the literal Details tree.
    /// Pids the user explicitly COLLAPSED. Everything else is expanded, so
    /// the tree always shows the complete parent/child hierarchy — including
    /// processes that started after the page was first opened. Tracking the
    /// exceptions instead of the expansions is what keeps it that way.
    pub collapsed: HashSet<u32>,
    view_generation: u64,
    /// Where the selection sat last frame (see the Processes page's field of
    /// the same name).
    last_selected_pos: Option<usize>,
}

impl State {
    pub fn requires_gpu_telemetry(&self) -> bool {
        self.visible.iter().any(|cid| {
            matches!(
                cid,
                ColumnId::GpuUtil
                    | ColumnId::GpuEngine
                    | ColumnId::GpuDedicated
                    | ColumnId::GpuShared
            )
        })
    }

    /// The per-process disk ETW session is as expensive as the network one,
    /// so Details asks for it only while the column that needs it is visible.
    pub fn requires_disk_telemetry(&self) -> bool {
        self.visible.contains(&ColumnId::DiskActivity)
    }

    /// Per-process network ETW is relatively expensive, so Details requests
    /// it only when a network-rate column is actually visible.
    pub fn requires_network_telemetry(&self) -> bool {
        self.visible.iter().any(|cid| {
            matches!(
                cid,
                ColumnId::Network | ColumnId::NetworkReceive | ColumnId::NetworkSend
            )
        })
    }

    pub fn is_visible(&self, cid: ColumnId) -> bool {
        self.visible.contains(&cid)
    }

    pub fn set_visible(&mut self, cid: ColumnId, on: bool) {
        if !on && self.visible.len() <= 1 && self.visible.contains(&cid) {
            return;
        }
        if on {
            self.visible.insert(cid);
        } else {
            self.visible.remove(&cid);
            if self.sort_col == cid {
                self.sort_col = self
                    .order
                    .iter()
                    .copied()
                    .find(|candidate| self.visible.contains(candidate))
                    .unwrap_or(ColumnId::Name);
                self.sort_order = SortOrder::Ascending;
            }
        }
        self.invalidate();
    }

    /// Restore persisted user preferences: visibility overrides
    /// (`column id -> on`; absent ids keep their built-in default) and
    /// display order (ids unknown to this build are skipped; columns missing
    /// from the file keep their built-in position). Guards keep the table
    /// usable even for a hand-edited file: at least one column stays visible
    /// and the sort column is always visible.
    pub fn apply_saved_prefs(
        &mut self,
        visible: Option<&BTreeMap<String, bool>>,
        order: Option<&[String]>,
    ) {
        if let Some(order) = order {
            let mut next: Vec<ColumnId> = Vec::with_capacity(order.len());
            for id in order {
                if let Some(cid) = cid_from_id(id)
                    && !next.contains(&cid)
                {
                    next.push(cid);
                }
            }
            for spec in COLUMNS {
                if !next.contains(&spec.cid) {
                    next.push(spec.cid);
                }
            }
            self.order = next;
        }
        if let Some(visible) = visible {
            let mut next: BTreeSet<ColumnId> = COLUMNS
                .iter()
                .filter(|c| c.default_visible)
                .map(|c| c.cid)
                .collect();
            for (id, on) in visible {
                match cid_from_id(id) {
                    Some(cid) if *on => {
                        next.insert(cid);
                    }
                    Some(cid) => {
                        next.remove(&cid);
                    }
                    None => {}
                }
            }
            // A hand-edited file may hide everything; keep the defaults
            // rather than rendering an empty table.
            if !next.is_empty() {
                self.visible = next;
            }
        }
        if !self.visible.contains(&self.sort_col) {
            self.sort_col = self
                .order
                .iter()
                .copied()
                .find(|candidate| self.visible.contains(candidate))
                .unwrap_or(ColumnId::Name);
            self.sort_order = SortOrder::Ascending;
        }
        self.invalidate();
    }

    /// Visibility entries that differ from the built-in defaults, for
    /// persistence (empty = nothing to store).
    pub fn saved_visibility(&self) -> BTreeMap<String, bool> {
        COLUMNS
            .iter()
            .filter(|c| self.visible.contains(&c.cid) != c.default_visible)
            .map(|c| (c.id().to_string(), self.visible.contains(&c.cid)))
            .collect()
    }

    /// Current display order as stable ids (for persistence).
    pub fn saved_order(&self) -> Vec<String> {
        self.order
            .iter()
            .copied()
            .map(id_of)
            .map(str::to_string)
            .collect()
    }

    fn ordered_visible(&self) -> Vec<ColSpec> {
        self.order
            .iter()
            .copied()
            .filter(|cid| self.visible.contains(cid))
            .map(spec_for)
            .collect()
    }

    fn visible_rank(&self, cid: ColumnId) -> Option<usize> {
        self.order
            .iter()
            .copied()
            .filter(|candidate| self.visible.contains(candidate))
            .position(|candidate| candidate == cid)
    }

    fn visible_count(&self) -> usize {
        self.order
            .iter()
            .filter(|candidate| self.visible.contains(candidate))
            .count()
    }

    fn move_visible(&mut self, cid: ColumnId, delta: isize) -> bool {
        let visible: Vec<ColumnId> = self
            .order
            .iter()
            .copied()
            .filter(|candidate| self.visible.contains(candidate))
            .collect();
        let Some(pos) = visible.iter().position(|candidate| *candidate == cid) else {
            return false;
        };
        let target = pos as isize + delta;
        if target < 0 || target >= visible.len() as isize {
            return false;
        }
        let other = visible[target as usize];
        let (Some(a), Some(b)) = (
            self.order.iter().position(|candidate| *candidate == cid),
            self.order.iter().position(|candidate| *candidate == other),
        ) else {
            return false;
        };
        self.order.swap(a, b);
        self.invalidate();
        true
    }

    /// A header drag: the visible column at display slot `from` lands at slot
    /// `to`, shifting the ones between. Hidden columns keep their place
    /// relative to their visible neighbours' old positions, so showing one
    /// again does not scatter the user's order.
    fn drag_visible(&mut self, from: usize, to: usize) -> bool {
        let visible: Vec<ColumnId> = self
            .order
            .iter()
            .copied()
            .filter(|candidate| self.visible.contains(candidate))
            .collect();
        if from == to || from >= visible.len() || to >= visible.len() {
            return false;
        }
        let moved = visible[from];
        let anchor = visible[to];
        self.order.retain(|candidate| *candidate != moved);
        let Some(at) = self.order.iter().position(|candidate| *candidate == anchor) else {
            return false;
        };
        // Moving right lands after the anchor, moving left before it.
        let at = if to > from { at + 1 } else { at };
        self.order.insert(at, moved);
        self.invalidate();
        true
    }

    pub fn lang_generation(&self) -> u64 {
        i18n::lang() as u64
    }

    pub fn invalidate(&mut self) {
        self.cache = None;
    }

    pub fn is_expanded(&self, pid: u32) -> bool {
        !self.collapsed.contains(&pid)
    }

    pub fn toggle_expanded(&mut self, pid: u32) {
        if !self.collapsed.remove(&pid) {
            self.collapsed.insert(pid);
        }
        self.view_generation = self.view_generation.wrapping_add(1);
        self.invalidate();
    }

    pub fn apply_saved_sort(&mut self, column: &str, ascending: bool, hierarchical: bool) {
        if let Some(cid) = cid_from_id(column)
            && self.visible.contains(&cid)
        {
            self.sort_col = cid;
            self.sort_order = SortOrder::from_saved(cid, ascending, hierarchical);
            self.invalidate();
        }
    }

    /// Whether the page currently shows the parent/child tree. There is no
    /// separate switch: the tree IS the Name column's third sort state.
    pub fn is_tree(&self) -> bool {
        self.sort_order == SortOrder::Hierarchical
    }

    /// Apply a header click on `cid` and report the resulting order.
    ///
    /// Clicking any column other than Name always lands on a plain
    /// direction, which is what leaves the tree: the user asked for an
    /// ordering by THAT column, and a tree would keep children pinned under
    /// parents instead.
    pub fn clicked_column(&mut self, cid: ColumnId) -> SortOrder {
        if self.sort_col == cid {
            self.sort_order = self.sort_order.next(SortOrder::offered_by(cid));
        } else {
            self.sort_col = cid;
            self.sort_order = if cid_is_numeric(cid) {
                SortOrder::Descending
            } else {
                SortOrder::Ascending
            };
        }
        self.invalidate();
        self.sort_order
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            sort_col: ColumnId::Name,
            sort_order: SortOrder::Ascending,
            filter: String::new(),
            cache: None,
            visible: COLUMNS
                .iter()
                .filter(|c| c.default_visible)
                .map(|c| c.cid)
                .collect(),
            order: COLUMNS.iter().map(|c| c.cid).collect(),
            select_columns_open: false,
            collapsed: HashSet::new(),
            view_generation: 0,
            last_selected_pos: None,
        }
    }
}

pub struct Cache {
    pub key: (u64, u64, String, ColumnId, SortOrder, u64),
    pub snap: Arc<tm_core::model::Snapshot>,
    pub rows: Vec<Row>,
    /// Lazy per-snapshot formatted strings for allocating numeric cells of
    /// painted rows, avoiding both full-table formatting on tick and repeated
    /// per-frame formatting on idle/hover repaints.
    cells: HashMap<(usize, ColumnId), String>,
}

/// Lightweight display entry referencing a process in [`Cache::snap`].
///
/// Cell strings are formatted lazily for visible columns of visible rows via
/// [`format_field`] instead of allocating ~39 `String`s for every process on
/// every tick.
pub struct Row {
    pub pid: u32,
    pub start_epoch_s: Option<i64>,
    pub proc_idx: usize,
    pub depth: usize,
    pub children: bool,
}

impl Row {
    #[inline]
    fn process<'a>(&self, snap: &'a tm_core::model::Snapshot) -> &'a ProcessEntry {
        &snap.processes[self.proc_idx]
    }
}

/// Format a single column cell directly from `p`, borrowing from `p` or static
/// strings wherever possible so non-numeric columns and missing telemetry
/// allocate nothing.
fn format_field<'a>(p: &'a ProcessEntry, cid: ColumnId) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    match cid {
        ColumnId::Name => Cow::Borrowed(detail_name(p)),
        ColumnId::Pid => Cow::Owned(p.pid.to_string()),
        ColumnId::Status => process_status_text(p),
        ColumnId::User => Cow::Borrowed(p.user.as_deref().unwrap_or("—")),
        ColumnId::UserSid => Cow::Borrowed(p.user_sid.as_deref().unwrap_or("—")),
        ColumnId::Cpu => p.cpu_pct.map_or(Cow::Borrowed("—"), |v| {
            Cow::Owned(format::format_cpu_detail(v))
        }),
        ColumnId::Memory => Cow::Owned(format::format_k(p.mem_bytes)),
        ColumnId::Network => option_rate_cow(process_network_rate(p)),
        ColumnId::NetworkReceive => option_rate_cow(p.net_recv_bps),
        ColumnId::NetworkSend => option_rate_cow(p.net_sent_bps),
        ColumnId::Platform => Cow::Borrowed(match p.wow64 {
            Some(true) => i18n::tr(K::Bit32),
            Some(false) => i18n::tr(K::Bit64),
            None => "—",
        }),
        ColumnId::Elevated => Cow::Borrowed(match p.elevated {
            Some(true) => i18n::tr(K::Yes),
            Some(false) => i18n::tr(K::No),
            None => i18n::tr(K::UacUnknown),
        }),
        ColumnId::Uac => Cow::Borrowed(match p.uac_virtualization {
            Some(UacVirtualization::Enabled) => i18n::tr(K::EnabledWord),
            Some(UacVirtualization::Disabled) => i18n::tr(K::DisabledWord),
            Some(UacVirtualization::NotAllowed) => i18n::tr(K::NotAllowed),
            _ => i18n::tr(K::UacUnknown),
        }),
        ColumnId::GpuUtil => p.gpu_util_pct.map_or(Cow::Borrowed("—"), |v| {
            Cow::Owned(format::format_pct_cell(v))
        }),
        ColumnId::GpuEngine => Cow::Borrowed(p.gpu_engine_label.as_deref().unwrap_or("—")),
        ColumnId::Priority => Cow::Borrowed(priority_label(p.priority)),
        ColumnId::Threads => p
            .threads
            .map_or(Cow::Borrowed("—"), |v| Cow::Owned(v.to_string())),
        ColumnId::Handles => p
            .handles
            .map_or(Cow::Borrowed("—"), |v| Cow::Owned(v.to_string())),
        ColumnId::CpuTime => p
            .cpu_time_s
            .map_or(Cow::Borrowed("—"), |v| Cow::Owned(format!("{v:.2} s"))),
        ColumnId::Commit => opt_u64_bytes_cow(p.commit_bytes),
        ColumnId::PeakMemory => opt_u64_bytes_cow(p.peak_mem_bytes),
        ColumnId::WorkingSet => opt_u64_bytes_cow(p.working_set_bytes),
        ColumnId::SharedWorkingSet => opt_u64_bytes_cow(p.shared_working_set_bytes()),
        ColumnId::GpuDedicated => opt_u64_bytes_cow(p.gpu_dedicated_bytes),
        ColumnId::GpuShared => opt_u64_bytes_cow(p.gpu_shared_bytes),
        ColumnId::Description => Cow::Borrowed(
            p.description
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(p.display.as_str()),
        ),
        ColumnId::Publisher => Cow::Borrowed(p.company.as_deref().unwrap_or("—")),
        ColumnId::ParentPid => p
            .ppid
            .map_or(Cow::Borrowed("—"), |v| Cow::Owned(v.to_string())),
        ColumnId::SessionId => p
            .session_id
            .map_or(Cow::Borrowed("—"), |v| Cow::Owned(v.to_string())),
        ColumnId::ImagePath => p
            .exe_path
            .as_deref()
            .map_or(Cow::Borrowed("—"), |path| path.to_string_lossy()),
        ColumnId::PageFaults => p.page_faults_per_s.map_or(Cow::Borrowed("—"), |v| {
            Cow::Owned(format::format_thousands(v.into()))
        }),
        ColumnId::IoTotal => Cow::Owned(format::format_rate(process_io_total_rate(p))),
        ColumnId::IoRead => Cow::Owned(format::format_bytes_loc(p.disk_read_total)),
        ColumnId::IoWrite => Cow::Owned(format::format_bytes_loc(p.disk_write_total)),
        ColumnId::DiskActivity => p.disk_active_pct.map_or(Cow::Borrowed("—"), |v| {
            Cow::Owned(format::format_pct_cell(v))
        }),
        ColumnId::IoOps => opt_per_second_cow(p.io_ops_per_s),
        ColumnId::HardFaults => opt_per_second_cow(p.hard_faults_per_s),
        ColumnId::CommandLine => Cow::Borrowed(p.command_line.as_deref().unwrap_or("—")),
    }
}

/// Format `cid` for `proc_idx`, memoizing allocated strings inside `cells`
/// while returning borrowed process/static slices directly with zero lookups.
fn cached_field<'a>(
    cells: &'a mut HashMap<(usize, ColumnId), String>,
    proc_idx: usize,
    p: &'a ProcessEntry,
    cid: ColumnId,
) -> &'a str {
    // Non-allocating columns borrow straight from `p` or static i18n tables.
    match cid {
        ColumnId::Name => return detail_name(p),
        ColumnId::User => return p.user.as_deref().unwrap_or("—"),
        ColumnId::UserSid => return p.user_sid.as_deref().unwrap_or("—"),
        ColumnId::Platform => {
            return match p.wow64 {
                Some(true) => i18n::tr(K::Bit32),
                Some(false) => i18n::tr(K::Bit64),
                None => "—",
            };
        }
        ColumnId::Elevated => {
            return match p.elevated {
                Some(true) => i18n::tr(K::Yes),
                Some(false) => i18n::tr(K::No),
                None => i18n::tr(K::UacUnknown),
            };
        }
        ColumnId::Uac => {
            return match p.uac_virtualization {
                Some(UacVirtualization::Enabled) => i18n::tr(K::EnabledWord),
                Some(UacVirtualization::Disabled) => i18n::tr(K::DisabledWord),
                Some(UacVirtualization::NotAllowed) => i18n::tr(K::NotAllowed),
                _ => i18n::tr(K::UacUnknown),
            };
        }
        ColumnId::GpuEngine => return p.gpu_engine_label.as_deref().unwrap_or("—"),
        ColumnId::Priority => return priority_label(p.priority),
        ColumnId::Description => {
            return p
                .description
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(p.display.as_str());
        }
        ColumnId::Publisher => return p.company.as_deref().unwrap_or("—"),
        ColumnId::CommandLine => return p.command_line.as_deref().unwrap_or("—"),
        _ => {}
    }
    match cells.entry((proc_idx, cid)) {
        std::collections::hash_map::Entry::Occupied(e) => e.into_mut().as_str(),
        std::collections::hash_map::Entry::Vacant(e) => match format_field(p, cid) {
            std::borrow::Cow::Borrowed(s) => s,
            std::borrow::Cow::Owned(s) => e.insert(s).as_str(),
        },
    }
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let Some(snap) = app.latest_snapshot() else {
        ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
        return;
    };
    crate::app_ui::tab_header(
        app,
        ui,
        &pal,
        |app: &mut TaskManApp, ui| {
            let ctx = ui.ctx().clone();
            let caps = app.actions.capabilities();
            let suspended = app.primary_suspended();
            let (suspend_icon, suspend_label) = if suspended {
                (Icon::Play, i18n::tr(K::ResumeProc))
            } else {
                (Icon::Pause, i18n::tr(K::SuspendProc))
            };
            if crate::app_ui::header_cmd_button(
                ui,
                &pal,
                suspend_icon,
                suspend_label,
                caps.suspend_resume && !app.selection.is_empty(),
            ) {
                let targets = app
                    .live_selection_targets()
                    .into_iter()
                    .map(|(identity, _)| identity)
                    .collect();
                app.set_suspended_batch(&ctx, targets, !suspended);
            }
            if crate::app_ui::header_cmd_button(
                ui,
                &pal,
                Icon::Close,
                i18n::tr(K::EndTask),
                caps.end_process && !app.selection.is_empty(),
            ) {
                app.end_selected(&ctx);
            }
        },
        |app, ui| {
            // The process tree has no switch of its own: it is the Name
            // column's third sort state. This entry is the discoverable way
            // in and out of it, and it names the gesture so the header click
            // does not have to be guessed.
            let hierarchical = app.details_state.is_tree();
            if menu::check(ui, i18n::tr(K::ProcessTreeView), hierarchical).clicked() {
                let order = if hierarchical {
                    app.details_state.sort_col = ColumnId::Name;
                    SortOrder::Ascending
                } else {
                    app.details_state.sort_col = ColumnId::Name;
                    SortOrder::Hierarchical
                };
                app.details_state.sort_order = order;
                app.details_state.invalidate();
                persist_sort_pref(app, ColumnId::Name, order);
                ui.close();
            }
            if app.details_state.is_tree() {
                if menu::item(ui, i18n::tr(K::ExpandAll)).clicked() {
                    app.details_state.collapsed.clear();
                    app.details_state.view_generation =
                        app.details_state.view_generation.wrapping_add(1);
                    app.details_state.invalidate();
                    ui.close();
                }
                if menu::item(ui, i18n::tr(K::CollapseAll)).clicked() {
                    if let Some(snapshot) = app.latest_snapshot() {
                        app.details_state
                            .collapsed
                            .extend(snapshot.processes.iter().map(|process| process.pid));
                    }
                    app.details_state.view_generation =
                        app.details_state.view_generation.wrapping_add(1);
                    app.details_state.invalidate();
                    ui.close();
                }
            }
            menu::separator(ui);
            if menu::item(ui, i18n::tr(K::SelectAll)).clicked() {
                app.select_all_requested = true;
                ui.close();
            }
            if menu::item(ui, i18n::tr(K::RefreshNow)).clicked() {
                app.refresh_all();
                ui.close();
            }
            if menu::item(ui, i18n::tr(K::SelectColumns)).clicked() {
                app.details_state.select_columns_open = true;
                ui.close();
            }
            crate::app_ui::row_spacing_menu(app, ui, "details");
        },
    );

    let mut clear_filter = None;
    if !app.details_state.filter.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(
                egui::RichText::new(format!("\"{}\"", app.details_state.filter))
                    .size(13.0)
                    .color(pal.accent),
            );
            // `×` (U+00D7) rather than `✕`: the dingbat is missing from
            // several UI fonts and renders as a tofu box.
            let clear = ui.add(
                egui::Button::new(egui::RichText::new("×").size(13.0).color(pal.text_dim))
                    .frame(false),
            );
            if clear.clicked() {
                app.details_state.filter.clear();
            }
            clear_filter = Some(clear);
        });
    }
    if ui.is_enabled() {
        crate::app_ui::finish_page_controls(ui, app.tab, clear_filter.as_slice());
    }

    if let Some(focus) = app.pending_details_focus.take() {
        app.selection.select_exact(&focus.0);
        app.search.clear();
        app.details_state.filter.clear();
        app.scroll_to_pid = focus.0.first().map(|identity| identity.pid);
    }

    let visible_cols = app.details_state.ordered_visible();
    let cols_rendered: Vec<TmColumn> = visible_cols.iter().map(|c| (c.col)()).collect();
    let row_h = app.row_height("details");
    // Every visible column can be dragged, as in native Task Manager's
    // Details list; the Select-columns dialog's arrows are the keyboard route.
    let visible_count = visible_cols.len();
    let mut table = app
        .make_table("details", cols_rendered)
        .with_row_height(row_h)
        .reorderable(0..visible_count);

    let key = (
        snap.timestamp_ms,
        app.details_state.lang_generation(),
        effective_search(app),
        app.details_state.sort_col,
        app.details_state.sort_order,
        app.details_state.view_generation,
    );
    let mut cache = app.details_state.cache.take();
    let stale = cache
        .as_ref()
        .is_none_or(|c| c.key != key || !Arc::ptr_eq(&c.snap, &snap));
    if stale {
        let reuse_cells = cache
            .as_mut()
            .filter(|c| Arc::ptr_eq(&c.snap, &snap) && c.key.1 == key.1)
            .map(|c| std::mem::take(&mut c.cells))
            .unwrap_or_default();
        let rows = build_rows(&snap, &key.2, key.3, key.4, &app.details_state.collapsed);
        // Warm every icon the rebuilt rows will ask for, once, before their
        // first paint: the paint path may only ask for the rows it shows, and
        // a row whose icon is still pending paints an empty cell.
        app.prefetch_icon_paths(
            rows.iter()
                .filter_map(|row| row.process(&snap).exe_path.as_deref()),
        );
        cache = Some(Cache {
            key: key.clone(),
            snap: snap.clone(),
            rows,
            cells: reuse_cells,
        });
        app.note_table_model_rebuild();
    }
    let (cached_snap, rows, cached_cells) = match cache.as_mut() {
        Some(cache) => (&cache.snap, &cache.rows, &mut cache.cells),
        None => return,
    };

    // Native-style type navigation follows the current filtered/sorted list,
    // accumulates fast keystrokes into one word, cycles repeated initials,
    // and scrolls the virtual row into view. While a dialog is up it owns
    // the keyboard: the page's nav, type-ahead, row keys and menu key all
    // stand down (`TaskManApp::modal_open`, which also parks the local
    // select-columns dialog).
    let dialog_open = app.modal_open();
    if !dialog_open {
        if search::content_has_focus(ui.ctx()) && app.selection.is_empty() && !rows.is_empty() {
            let at = crate::tabs::processes::selection_fallback_index(
                app.details_state.last_selected_pos,
                rows.len(),
            );
            select_detail_row(app, &rows[at]);
        }
        let primary = app.selection.primary().map(|p| p.pid);
        app.details_state.last_selected_pos =
            primary.and_then(|pid| rows.iter().position(|row| row.pid == pid));
        if let Some(typed) = search::list_type_ahead(ui.ctx(), "details", dialog_open) {
            let selected = app.selection.primary().map(|p| p.pid);
            let candidates = rows
                .iter()
                .map(|row| (row.pid, row.process(cached_snap).name.as_str()))
                .collect::<Vec<_>>();
            if let Some(pid) = search::type_ahead_match(candidates, selected, &typed)
                && let Some(row) = rows.iter().find(|row| row.pid == pid)
            {
                select_detail_row(app, row);
            }
        }

        handle_keyboard_navigation(app, ui.ctx(), rows, dialog_open);
    }

    prepare_auto_fit_widths(ui, &mut table, &visible_cols, cached_snap, rows);

    let avail = tablekit::table_avail(ui);
    let sorted_pos = visible_cols
        .iter()
        .position(|c| c.cid == app.details_state.sort_col);

    // Capture the on-screen header bounds before the table consumes the body.
    // Secondary-click in this area opens the same visibility dialog as the
    // overflow command, matching Task Manager's column-header affordance.
    let header_min = ui.cursor().min;
    let header_rect = egui::Rect::from_min_size(
        header_min,
        egui::vec2(avail.min(table.total_width()), tablekit::HEADER_H1),
    );

    // Consume any pending scroll request (type-ahead or cross-tab focus) as
    // a row index for the table's vertical-only scroll-to-row.
    let focus_row = app
        .scroll_to_pid
        .take()
        .and_then(|pid| rows.iter().position(|row| row.pid == pid));

    // The tree is rebuilt every sample and spawns/exits insert rows above the
    // viewport, which used to shove the visible rows around. Anchor the top
    // visible process by identity across rebuilds, preferring the selected
    // row while it is on screen so a new process cannot push it out of view.
    let selected_key = app
        .selection
        .primary()
        .map(|id| tablekit::stable_key((id.pid, id.start_epoch_s)));
    let key_of = |i: usize| {
        rows.get(i).map_or(u64::MAX, |row| {
            tablekit::stable_key((row.pid, row.start_epoch_s))
        })
    };
    let anchor = tablekit::ScrollAnchor {
        model_changed: stale,
        prefer_key: selected_key,
        key_of: &key_of,
    };

    let clicked = tablekit::scrolled_rows(
        "details",
        ui,
        &pal,
        &mut table,
        avail,
        sorted_pos.and_then(|p| app.details_state.sort_order.arrow().map(|asc| (p, asc))),
        None,
        rows.len(),
        (!(app.search.is_empty() && app.details_state.filter.is_empty()))
            .then_some(i18n::tr(K::NoMatches)),
        focus_row,
        Some(anchor),
        |ui, table, _avail, _content_w, range| {
            let pointer = ui.input(|input| input.pointer.hover_pos());
            for i in range {
                let Some(row) = rows.get(i) else { continue };
                let proc = row.process(cached_snap);
                let selected = app.selection.contains_pid(row.pid);
                let (rect, resp) = table.row(ui, &pal, selected, (row.pid, row.start_epoch_s));
                table.describe_row(ui, &resp, &proc.name, i);
                // A clipped cell cannot show its content; the full value
                // becomes the row tooltip when that cell is under the pointer.
                let mut truncated_tip: Option<String> = None;

                // Name decorations follow the Name column even after it has
                // been moved away from the first position.
                for (pos, spec) in visible_cols.iter().enumerate() {
                    let cid = spec.cid;
                    if cid == ColumnId::Name {
                        let cell = table.col_rect(pos, rect);
                        let indented_cell =
                            cell.translate(egui::vec2(row.depth as f32 * TREE_INDENT, 0.0));
                        let expanded = app.details_state.is_expanded(row.pid);
                        let seed = egui::Id::unique((
                            "details-chev",
                            row.pid,
                            row.start_epoch_s.unwrap_or(0),
                        ));
                        if row.children
                            && table.chevron(ui, indented_cell, expanded, true, &pal, seed)
                        {
                            app.details_state.toggle_expanded(row.pid);
                        }
                        // One lookup per distinct image per frame, not per row
                        // (see `TmTable::row_icon`).
                        let icon_path = proc.exe_path.as_deref().map(|p| p.to_string_lossy());
                        let icon_key = icon_path
                            .as_deref()
                            .and_then(crate::icon_cache::usable_icon_path);
                        let tex =
                            table.row_icon(ui.ctx(), &app.shared.icons, &app.actions, icon_key);
                        table.icon_cell(ui, indented_cell, tex.as_ref());
                        let name_x = cell.left() + 56.0 + row.depth as f32 * TREE_INDENT;
                        if pointer.is_some_and(|pos| cell.contains(pos))
                            && tablekit::text_width(ui, &proc.name, tablekit::FONT_ROW) + 10.0
                                > cell.right() - name_x
                        {
                            truncated_tip = Some(proc.name.clone());
                        }
                        ui.painter_at(cell).text(
                            egui::Pos2::new(name_x, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &proc.name,
                            egui::FontId::proportional(tablekit::FONT_ROW),
                            pal.text,
                        );
                    } else if cid == ColumnId::Status {
                        let text = cached_field(cached_cells, row.proc_idx, proc, cid);
                        let cell = table.col_rect(pos, rect);
                        let mut x = cell.left() + 10.0;
                        if proc.status == ProcStatus::Suspended {
                            let r = egui::Rect::from_center_size(
                                egui::Pos2::new(x + 8.0, rect.center().y),
                                egui::vec2(16.0, 16.0),
                            );
                            crate::icons::draw_at(ui, r, Icon::Pause, pal.warn_orange);
                            x += 20.0;
                        }
                        if proc.power_throttled == Some(true) {
                            let r = egui::Rect::from_center_size(
                                egui::Pos2::new(x + 8.0, rect.center().y),
                                egui::vec2(16.0, 16.0),
                            );
                            crate::icons::draw_at(ui, r, Icon::Leaf, pal.ok_green);
                            x += 20.0;
                        }
                        let text_color = if proc.status == ProcStatus::Suspended {
                            pal.warn_orange
                        } else if proc.status == ProcStatus::NotResponding {
                            pal.heat_high
                        } else {
                            pal.text
                        };
                        ui.painter_at(cell).text(
                            egui::Pos2::new(x, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            text,
                            egui::FontId::proportional(tablekit::FONT_ROW),
                            text_color,
                        );
                    } else if cid_is_numeric(cid) {
                        let text = cached_field(cached_cells, row.proc_idx, proc, cid);
                        let cell = table.col_rect(pos, rect);
                        ui.painter_at(cell).text(
                            egui::Pos2::new(cell.right() - 10.0, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            text,
                            egui::FontId::proportional(tablekit::FONT_ROW),
                            pal.text,
                        );
                    } else if pointer
                        .is_some_and(|pointer| table.col_rect(pos, rect).contains(pointer))
                    {
                        let text = cached_field(cached_cells, row.proc_idx, proc, cid);
                        // The clipped-text answer is only consumed for the cell
                        // under the pointer, so only that one is measured; the
                        // rest are painted without a text layout each.
                        if table.text_cell(ui, rect, pos, text, &pal, false) {
                            truncated_tip = Some(text.to_owned());
                        }
                    } else {
                        let text = cached_field(cached_cells, row.proc_idx, proc, cid);
                        table.text_cell_unmeasured(ui, rect, pos, text, &pal, false);
                    }
                }

                // A cell whose "—" comes from a stopped source — and one whose
                // Memory number is the RSS fallback — explains itself under the
                // pointer; then a clipped cell shows its full value.
                // on_hover_text consumes the response, so both attach before
                // the context menu does.
                let unknown_tip = cell_note_tip(ui, table, rect, &visible_cols, proc);
                let hovering_cmd_target = pointer.is_some_and(|pt| {
                    visible_cols.iter().enumerate().any(|(pos, col)| {
                        matches!(col.cid, ColumnId::Name | ColumnId::CommandLine)
                            && table.col_rect(pos, rect).contains(pt)
                    })
                });
                let fallback_tip = match (
                    truncated_tip,
                    hovering_cmd_target
                        .then(|| command_line_tip(proc))
                        .flatten(),
                ) {
                    (Some(trunc), Some(cmd)) if trunc != cmd.as_ref() => {
                        Some(format!("{trunc}\n{cmd}"))
                    }
                    (Some(trunc), _) => Some(trunc),
                    (None, Some(cmd)) => Some(cmd.into_owned()),
                    (None, None) => None,
                };
                if resp.hovered() {
                    table.set_hovered_cell_stable_rect(ui.ctx(), rect);
                }
                let resp = match (unknown_tip, fallback_tip) {
                    (Some(tip), _) => tablekit::hover_text_at_fixed_pointer(resp, tip),
                    (None, Some(tip)) => tablekit::hover_text_at_fixed_pointer(resp, tip),
                    (None, None) => resp,
                };

                if resp.clicked() {
                    let kind = crate::selection::ClickKind::from_modifiers(
                        &ui.input(|input| input.modifiers),
                    );
                    app.selection
                        .click(kind, identity_of(row), &row_identities(rows));
                }
                // A right-click INSIDE an existing multi-selection keeps it
                // (native list-view behavior); outside it, the menu applies
                // to the row it was opened on, so the selection follows.
                if resp.secondary_clicked() && !app.selection.contains_pid(row.pid) {
                    app.selection.select_single(identity_of(row));
                }
                // Skipped while a popup is already open (re-arming underneath
                // it would only fight the open menu) and while a dialog is up
                // (a menu opened over a dialog would strand there once the
                // dialog contract consumes Escape).
                let keyboard_open = !dialog_open
                    && !egui::Popup::is_any_open(ui.ctx())
                    && !ui.ctx().any_popup_open()
                    && (crate::search::content_has_focus(ui.ctx())
                        || ui.ctx().memory(|m| m.focused().is_none()))
                    && menu::keyboard_menu_requested(ui.ctx())
                    && app.selection.primary().is_some_and(|primary| {
                        primary.pid == row.pid && primary.start_epoch_s == row.start_epoch_s
                    });
                menu::context_menu_kb(&resp, keyboard_open, |ui| {
                    if let Some(p) = snap.process(row.pid) {
                        context_menu(app, ui, p, row.children);
                    }
                });
            }
        },
    );
    let (icon_memo_hits, icon_lookups) = table.icon_memo_counts();
    app.note_icon_work(icon_memo_hits, icon_lookups);
    app.note_text_measures(table.text_measure_count());

    let header_secondary = ui.ctx().input(|i| {
        i.pointer.button_clicked(egui::PointerButton::Secondary)
            && i.pointer
                .interact_pos()
                .is_some_and(|p| header_rect.contains(p))
    });
    // The keyboard route to the same affordance: the Menu/Application key (or
    // Shift+F10) on a focused header cell opens the column chooser. Enter on
    // a focused cell already sorts through egui's focused-click activation.
    // Stands down while a dialog is up, like the rest of the page layer.
    let header_menu_key = !dialog_open
        && !ui.ctx().any_popup_open()
        && ui.ctx().input(|i| {
            i.key_pressed(egui::Key::Menu) || (i.key_pressed(egui::Key::F10) && i.modifiers.shift)
        })
        && tablekit::header_has_focus(ui.ctx(), "details");
    if header_secondary || header_menu_key {
        app.details_state.select_columns_open = true;
    }

    // Hierarchical is a sort state with no direction, so the header shows no
    // caret — which used to leave the page's tree mode with no indicator at
    // all. Draw a branch glyph where the caret would sit, in the Name column
    // (or wherever the user moved it).
    if app.details_state.sort_order == SortOrder::Hierarchical
        && let Some(name_pos) = visible_cols
            .iter()
            .position(|spec| spec.cid == ColumnId::Name)
    {
        let cell = table.col_rect(name_pos, header_rect);
        crate::icons::draw_at(
            ui,
            egui::Rect::from_center_size(
                egui::Pos2::new(cell.right() - 14.0, cell.center().y),
                egui::vec2(14.0, 14.0),
            ),
            Icon::Hierarchy,
            pal.text_dim,
        );
    }

    if let Some(display_idx) = clicked
        && let Some(spec) = visible_cols.get(display_idx)
    {
        let cid = spec.cid;
        let order = app.details_state.clicked_column(cid);
        persist_sort_pref(app, cid, order);
    }
    if let Some((from, to)) = table.take_reorder()
        && app.details_state.drag_visible(from, to)
    {
        // Widths are stored per column id, so they follow their column.
        persist_column_prefs(app);
    }
    app.persist_table(&table);
    app.details_state.cache = cache;

    select_columns_dialog(app, &ctx_from(ui), &pal);
}

fn command_line_tip(p: &ProcessEntry) -> Option<std::borrow::Cow<'_, str>> {
    if let Some(value) = p.command_line.as_deref()
        && !value.trim().is_empty()
        && value != "—"
    {
        return Some(std::borrow::Cow::Borrowed(value));
    }
    if let Some(path) = p.exe_path.as_deref() {
        let image = path.to_string_lossy();
        if !image.trim().is_empty() && image != "—" {
            return Some(image);
        }
    }
    if !p.name.trim().is_empty() {
        return Some(std::borrow::Cow::Borrowed(p.name.as_str()));
    }
    None
}

fn identity_of(row: &Row) -> crate::app::ProcessIdentity {
    crate::app::ProcessIdentity {
        pid: row.pid,
        start_epoch_s: row.start_epoch_s,
    }
}

/// Every displayed row as an identity, in display order — the order a
/// Shift-click range is taken in.
fn row_identities(rows: &[Row]) -> Vec<crate::app::ProcessIdentity> {
    rows.iter().map(identity_of).collect()
}

fn select_detail_row(app: &mut TaskManApp, row: &Row) {
    app.selection.select_single(identity_of(row));
    app.scroll_to_pid = Some(row.pid);
}

/// Keyboard range extension: Shift+arrow grows the selection from the anchor
/// instead of replacing it, like every native list view.
fn extend_detail_selection(app: &mut TaskManApp, row: &Row, rows: &[Row]) {
    app.selection
        .select_range(identity_of(row), &row_identities(rows));
    app.scroll_to_pid = Some(row.pid);
}

/// Native list navigation plus tree-aware Left/Right movement. The flattened
/// rows remain virtualized, so selection also records a one-shot scroll target.
fn handle_keyboard_navigation(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    rows: &[Row],
    dialog_open: bool,
) {
    let selected_pos = app
        .selection
        .primary()
        .and_then(|selected| rows.iter().position(|row| row.pid == selected.pid));
    // Page movement must count the rows this page actually renders. The
    // table's own viewport measurement is one frame stale but stable; the
    // content-rect fallback covers the very first frame.
    let row_h = app.row_height("details");
    let page_rows = tablekit::page_rows(ctx, "details", row_h)
        .unwrap_or_else(|| (ctx.content_rect().height() / row_h).floor().max(1.0) as usize);
    let select_all = std::mem::take(&mut app.select_all_requested)
        || (!ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)));
    if select_all {
        app.selection.select_all(&row_identities(rows));
    }
    // While a header cell or resize handle owns the arrows, egui's spatial
    // navigation moves between header widgets; the selection must not also
    // move (see `tablekit::header_has_focus`).
    if let Some(nav) =
        search::list_nav(ctx, dialog_open).filter(|_| !tablekit::header_has_focus(ctx, "details"))
        && let Some(index) = search::moved_index(rows.len(), selected_pos, nav, page_rows)
        && let Some(row) = rows.get(index)
    {
        if ctx.input(|i| i.modifiers.shift) {
            extend_detail_selection(app, row, rows);
        } else {
            select_detail_row(app, row);
        }
    }

    // Enter/Space belong to the row layer only while nothing else can claim
    // them (a focused widget would activate itself on the same keypress).
    if search::row_action_gate(ctx, dialog_open) {
        let (space, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::Enter),
            )
        });
        let primary = app.selection.primary().cloned().and_then(|primary| {
            rows.iter()
                .find(|row| row.pid == primary.pid)
                .map(identity_of)
        });
        if let Some(identity) = primary {
            if space {
                // The focused row of a multi-select list toggles in and out.
                app.selection.toggle(identity, &row_identities(rows));
            } else if enter {
                open_process_properties(app, identity);
            }
        }
    }

    if !app.details_state.is_tree()
        || !search::nav_gate(ctx, dialog_open)
        || tablekit::header_has_focus(ctx, "details")
    {
        return;
    }
    let (left, right) = ctx.input(|input| {
        (
            input.key_pressed(egui::Key::ArrowLeft),
            input.key_pressed(egui::Key::ArrowRight),
        )
    });
    let Some(index) = app
        .selection
        .primary()
        .and_then(|selected| rows.iter().position(|row| row.pid == selected.pid))
    else {
        return;
    };
    let row = &rows[index];
    if right && row.children {
        if !app.details_state.is_expanded(row.pid) {
            app.details_state.toggle_expanded(row.pid);
        } else if let Some(child) = rows.get(index + 1)
            && child.depth > row.depth
        {
            select_detail_row(app, child);
        }
    } else if left {
        if row.children && app.details_state.is_expanded(row.pid) {
            app.details_state.toggle_expanded(row.pid);
        } else if row.depth > 0
            && let Some(parent) = rows[..index]
                .iter()
                .rev()
                .find(|candidate| candidate.depth < row.depth)
        {
            select_detail_row(app, parent);
        }
    }
}

fn prepare_auto_fit_widths(
    ui: &egui::Ui,
    table: &mut tablekit::TmTable,
    visible_cols: &[ColSpec],
    snap: &tm_core::model::Snapshot,
    rows: &[Row],
) {
    if !tablekit::auto_fit_wanted(ui) {
        return;
    }
    let mut widths = Vec::with_capacity(visible_cols.len());
    for spec in visible_cols {
        let mut width = tablekit::text_width(ui, spec.label(), tablekit::FONT_HDR_LABEL) + 28.0;
        for row in rows {
            let proc = row.process(snap);
            let extra = if spec.cid == ColumnId::Name {
                66.0 + row.depth as f32 * TREE_INDENT
            } else if spec.cid == ColumnId::Status {
                let glyphs = u8::from(proc.status == ProcStatus::Suspended)
                    + u8::from(proc.power_throttled == Some(true));
                22.0 + f32::from(glyphs) * 20.0
            } else {
                22.0
            };
            let text = format_field(proc, spec.cid);
            width = width.max(tablekit::text_width(ui, text.as_ref(), tablekit::FONT_ROW) + extra);
        }
        widths.push(width);
    }
    table.apply_auto_fit(widths);
}

fn ctx_from(ui: &egui::Ui) -> egui::Context {
    ui.ctx().clone()
}

/// Copy the current details column preferences into the settings snapshot
/// and queue a debounced autosave — the same path as column widths. The
/// order is only stored while it differs from the built-in order, and
/// visibility entries matching the defaults are dropped, so fresh installs
/// and never-touched tables keep following schema changes.
/// Room the Process Properties window needs around a page's content: the
/// window frame, the page margins and a vertical scroll bar.
const PROPERTIES_CHROME_WIDTH: f32 = 64.0;
/// Default width of the Process Properties window: wide enough that the I/O
/// page's file list shows its Size and Last I/O columns without scrolling.
/// Too wide for the screen, egui clamps it to the viewport.
const PROPERTIES_DEFAULT_WIDTH: f32 =
    crate::tabs::process_io::FILE_TABLE_WIDTH + PROPERTIES_CHROME_WIDTH;

fn persist_column_prefs(app: &mut TaskManApp) {
    const TABLE: &str = "details";
    let visibility = app.details_state.saved_visibility();
    if visibility.is_empty() {
        app.shared.settings.col_visible.remove(TABLE);
    } else {
        app.shared
            .settings
            .col_visible
            .insert(TABLE.to_string(), visibility);
    }
    if app.details_state.saved_order() == default_order_ids() {
        app.shared.settings.col_order.remove(TABLE);
    } else {
        let order = app.details_state.saved_order();
        app.shared
            .settings
            .col_order
            .insert(TABLE.to_string(), order);
    }
    app.save_settings();
}

fn select_columns_dialog(app: &mut TaskManApp, ctx: &egui::Context, pal: &theme::Palette) {
    if !app.details_state.select_columns_open {
        return;
    }
    let mut open = true;
    // A tab-through dialog (same contract as the settings dialog): Tab is NOT
    // consumed, so checkboxes, reorder buttons and Close are reached with
    // egui's own focus traversal; Enter closes only while nothing activatable
    // holds focus — egui turns Enter into a click for whatever holds focus,
    // and a focused checkbox must toggle, never close the dialog out from
    // under itself. Esc closes as before, and the arrows are consumed so they
    // cannot walk the table behind the dialog through egui's spatial focus.
    let restore_id = egui::Id::unique("select-columns-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        // Remember what held focus before the dialog took over, so closing
        // can hand it back.
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }
    let keys = crate::app_ui::consume_dialog_keys_tab_through(ctx, false);
    let close_now = keys.escape || keys.enter;
    // Bound the list by the space the window actually has. A fixed 330 pt
    // list plus this dialog's title and Close row is taller than a high-zoom
    // or small viewport, and a modal whose Close button sits below the
    // bottom edge cannot be dismissed with the mouse at all.
    let viewport_height = ctx.input(|i| {
        i.viewport()
            .inner_rect
            .map_or(f32::INFINITY, |r| r.height())
    });
    let list_max_height = (viewport_height - 190.0).clamp(120.0, 330.0);
    egui::Window::new(i18n::tr(K::SelectColumns))
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_min_width(330.0);
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut first_checkbox: Option<egui::Response> = None;
            egui::ScrollArea::vertical()
                .max_height(list_max_height)
                .show(ui, |ui| {
                    // Iterate a snapshot because arrow clicks mutate the live
                    // ordering. The updated order is visible next frame.
                    let order = app.details_state.order.clone();
                    for (index, cid) in order.into_iter().enumerate() {
                        let spec = spec_for(cid);
                        let mut on = app.details_state.is_visible(cid);
                        let rank = app.details_state.visible_rank(cid);
                        let count = app.details_state.visible_count();
                        ui.horizontal(|ui| {
                            let checkbox =
                                crate::widgets::controls::checkbox(ui, &mut on, spec.label(), pal);
                            if index == 0 {
                                first_checkbox = Some(checkbox.clone());
                            }
                            // Keyboard focus inside the scrolling list must
                            // bring its row into view.
                            if checkbox.gained_focus() {
                                checkbox.scroll_to_me(None);
                            }
                            if checkbox.changed() {
                                app.details_state.set_visible(cid, on);
                                persist_column_prefs(app);
                                let sort_col = app.details_state.sort_col;
                                let order = app.details_state.sort_order;
                                persist_sort_pref(app, sort_col, order);
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if on {
                                        let can_down = rank.is_some_and(|r| r + 1 < count);
                                        let can_up = rank.is_some_and(|r| r > 0);
                                        ui.add_space(4.0);
                                        let down = crate::widgets::controls::icon_button(
                                            ui,
                                            egui::Id::unique(("detail-column-move", cid, "down")),
                                            crate::icons::Icon::ChevronDown,
                                            i18n::tr(K::MoveColumnDown),
                                            can_down,
                                            pal,
                                        )
                                        .on_hover_text(i18n::tr(K::MoveColumnDown));
                                        if down.gained_focus() {
                                            down.scroll_to_me(None);
                                        }
                                        if down.clicked() {
                                            app.details_state.move_visible(cid, 1);
                                            persist_column_prefs(app);
                                        }
                                        let up = crate::widgets::controls::icon_button(
                                            ui,
                                            egui::Id::unique(("detail-column-move", cid, "up")),
                                            crate::icons::Icon::ChevronUp,
                                            i18n::tr(K::MoveColumnUp),
                                            can_up,
                                            pal,
                                        )
                                        .on_hover_text(i18n::tr(K::MoveColumnUp));
                                        if up.gained_focus() {
                                            up.scroll_to_me(None);
                                        }
                                        if up.clicked() {
                                            app.details_state.move_visible(cid, -1);
                                            persist_column_prefs(app);
                                        }
                                    }
                                },
                            );
                        });
                    }
                });
            // The keyboard anchor of the dialog: the first checkbox, focused
            // once on the opening frame (an egui Window runs its content once
            // per frame — there is no separate sizing pass to wait out), from
            // where egui's own Tab traversal takes over.
            if first_frame
                && let Some(checkbox) = first_checkbox.as_ref().filter(|resp| resp.enabled())
            {
                checkbox.request_focus();
            }
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(i18n::tr(K::Close)).clicked() {
                    app.details_state.select_columns_open = false;
                }
            });
        });
    if !open || close_now {
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        app.details_state.select_columns_open = false;
    }
}

/// Persist the Details sort.
///
/// The strict-hierarchy state is not expressible as an ascending flag, so it
/// rides in `[general]` beside the tree-view switch rather than corrupting
/// the `[sort]` line format every other table shares.
fn persist_sort_pref(app: &mut TaskManApp, cid: ColumnId, order: SortOrder) {
    let hierarchical = order == SortOrder::Hierarchical;
    if app.shared.settings.details_tree_hierarchical != hierarchical {
        app.shared.settings.details_tree_hierarchical = hierarchical;
        app.save_settings();
    }
    app.persist_sort("details", id_of(cid), order.ascending());
}

fn cid_is_numeric(cid: ColumnId) -> bool {
    matches!(
        cid,
        ColumnId::Pid
            | ColumnId::Cpu
            | ColumnId::Memory
            | ColumnId::Network
            | ColumnId::NetworkReceive
            | ColumnId::NetworkSend
            | ColumnId::GpuUtil
            | ColumnId::Threads
            | ColumnId::Handles
            | ColumnId::CpuTime
            | ColumnId::Commit
            | ColumnId::PeakMemory
            | ColumnId::WorkingSet
            | ColumnId::SharedWorkingSet
            | ColumnId::GpuDedicated
            | ColumnId::GpuShared
            | ColumnId::ParentPid
            | ColumnId::SessionId
            | ColumnId::PageFaults
            | ColumnId::IoTotal
            | ColumnId::IoRead
            | ColumnId::IoWrite
            | ColumnId::DiskActivity
            | ColumnId::IoOps
            | ColumnId::HardFaults
    )
}

pub(crate) fn effective_search(app: &TaskManApp) -> String {
    if !app.details_state.filter.is_empty() {
        app.details_state.filter.clone()
    } else {
        app.search.clone()
    }
}

/// The process the global search commits to on the Details page: the FIRST
/// row of the table's current model — filtered by the effective query (the
/// page's own filter wins over the global box, exactly like the visible
/// table), sorted by the live sort, the tree's collapsed state honored — i.e.
/// exactly what type-ahead's first match would be. All rows `build_rows`
/// yields are concrete processes, so the first one is selectable. Pure over
/// snapshot + state so it stays testable without a window.
pub(crate) fn first_search_match_in_display_order(
    snap: &tm_core::model::Snapshot,
    raw_search: &str,
    state: &State,
) -> Option<crate::app::ProcessIdentity> {
    build_rows(
        snap,
        raw_search,
        state.sort_col,
        state.sort_order,
        &state.collapsed,
    )
    .first()
    .map(identity_of)
}

fn priority_label(p: PriorityClass) -> &'static str {
    match p {
        PriorityClass::Realtime => i18n::tr(K::PrioRealtime),
        PriorityClass::High => i18n::tr(K::PrioHigh),
        PriorityClass::AboveNormal => i18n::tr(K::PrioAboveNormal),
        PriorityClass::Normal => i18n::tr(K::PrioNormal),
        PriorityClass::BelowNormal => i18n::tr(K::PrioBelowNormal),
        PriorityClass::Low => i18n::tr(K::PrioLow),
        PriorityClass::Unknown => "—",
    }
}

fn opt_u64_bytes_cow(v: Option<u64>) -> std::borrow::Cow<'static, str> {
    v.map_or(std::borrow::Cow::Borrowed("—"), |b| {
        std::borrow::Cow::Owned(format::format_k(b))
    })
}

/// The Details Name column always shows the image name, never the description.
fn detail_name(p: &ProcessEntry) -> &str {
    p.name.as_str()
}

/// A per-second count: grouped integer above one, one decimal below, and an
/// em dash when the platform could not measure it at all.
fn opt_per_second(v: Option<f64>) -> String {
    opt_per_second_cow(v).into_owned()
}

/// A per-second count: grouped integer above one, one decimal below, and an
/// em dash when the platform could not measure it at all.
fn opt_per_second_cow(v: Option<f64>) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    let Some(v) = v.filter(|v| v.is_finite()) else {
        return Cow::Borrowed("—");
    };
    let v = v.max(0.0);
    if v >= 1.0 {
        Cow::Owned(format::format_thousands(v.round() as u64))
    } else if v > 0.0 {
        Cow::Owned(format::num_fixed(v, 1))
    } else {
        Cow::Borrowed("0")
    }
}

fn option_rate_cow(value: Option<f64>) -> std::borrow::Cow<'static, str> {
    value.map_or(std::borrow::Cow::Borrowed("—"), |v| {
        std::borrow::Cow::Owned(format::format_rate(v))
    })
}

fn build_rows(
    snap: &tm_core::model::Snapshot,
    raw_search: &str,
    sort_col: ColumnId,
    order: SortOrder,
    collapsed: &HashSet<u32>,
) -> Vec<Row> {
    let q = search::Query::new(raw_search);
    // The tree is not a mode: it is exactly the Name column's unsorted
    // state. Any other order is a plain flat list.
    if order != SortOrder::Hierarchical {
        let mut list: Vec<(usize, &ProcessEntry)> = snap
            .processes
            .iter()
            .enumerate()
            .filter(|(_, process)| !process.synthetic && q.matches_process(process))
            .collect();
        sort_indexed_processes(&mut list, sort_col, order);
        return list
            .into_iter()
            .map(|(proc_idx, process)| row_from_process(proc_idx, process, 0, false))
            .collect();
    }

    let all: Vec<(usize, &ProcessEntry)> = snap
        .processes
        .iter()
        .enumerate()
        .filter(|(_, process)| !process.synthetic)
        .collect();
    let by_pid: HashMap<u32, (usize, &ProcessEntry)> = all
        .iter()
        .map(|&(idx, process)| (process.pid, (idx, process)))
        .collect();
    let mut visible: HashSet<u32> = all
        .iter()
        .filter(|(_, process)| q.matches_process(process))
        .map(|(_, process)| process.pid)
        .collect();
    if !q.is_empty() {
        for matched in visible.clone() {
            let mut cursor = matched;
            let mut seen = HashSet::new();
            while seen.insert(cursor) {
                let Some((_, current)) = by_pid.get(&cursor).copied() else {
                    break;
                };
                let Some((_, parent)) = current
                    .ppid
                    .and_then(|pid| by_pid.get(&pid).copied())
                    .filter(|(_, parent)| tm_core::model::is_plausible_parent(parent, current))
                else {
                    break;
                };
                visible.insert(parent.pid);
                cursor = parent.pid;
            }
        }
    }

    let members: Vec<(usize, &ProcessEntry)> = all
        .into_iter()
        .filter(|(_, process)| visible.contains(&process.pid))
        .collect();
    let mut children: HashMap<u32, Vec<(usize, &ProcessEntry)>> = HashMap::new();
    for &(idx, process) in &members {
        if let Some(parent) = process.ppid
            && parent != process.pid
            && visible.contains(&parent)
            && by_pid
                .get(&parent)
                .is_some_and(|(_, parent)| is_plausible_parent(parent, process))
        {
            children.entry(parent).or_default().push((idx, process));
        }
    }
    for siblings in children.values_mut() {
        sort_indexed_processes(siblings, sort_col, order);
    }

    let attached: HashSet<u32> = children
        .values()
        .flatten()
        .map(|(_, child)| child.pid)
        .collect();
    let mut roots: Vec<(usize, &ProcessEntry)> = members
        .iter()
        .copied()
        .filter(|(_, process)| !attached.contains(&process.pid))
        .collect();
    // Malformed/cyclic parent graphs can have no natural root. Pick one
    // representative per still-uncovered component so every process remains
    // reachable while the render walk's visited set prevents loops.
    let mut covered = HashSet::new();
    for &(_, root) in &roots {
        mark_tree_component(root.pid, &children, &mut covered);
    }
    for &(idx, process) in &members {
        if !covered.contains(&process.pid) {
            roots.push((idx, process));
            mark_tree_component(process.pid, &children, &mut covered);
        }
    }
    sort_indexed_processes(&mut roots, sort_col, order);

    let mut rows = Vec::with_capacity(members.len());
    let mut visited = HashSet::with_capacity(members.len());
    let mut stack: Vec<(usize, &ProcessEntry, usize)> = roots
        .into_iter()
        .rev()
        .map(|(idx, root)| (idx, root, 0))
        .collect();
    while let Some((proc_idx, process, depth)) = stack.pop() {
        if !visited.insert(process.pid) {
            continue;
        }
        let kids = children
            .get(&process.pid)
            .into_iter()
            .flatten()
            .copied()
            .filter(|(_, child)| !visited.contains(&child.pid))
            .collect::<Vec<_>>();
        let has_children = !kids.is_empty();
        rows.push(row_from_process(proc_idx, process, depth, has_children));
        if has_children && (!collapsed.contains(&process.pid) || !q.is_empty()) {
            stack.extend(
                kids.into_iter()
                    .rev()
                    .map(|(idx, child)| (idx, child, depth + 1)),
            );
        }
    }
    rows
}

/// Horizontal step per tree level, shared by rendering and auto-fit. Matched
/// to System Informer's compact indentation so deep trees stay on screen.
const TREE_INDENT: f32 = 18.0;

/// Order one sibling list.
///
/// [`SortOrder::Hierarchical`] deliberately ignores `sort_col` entirely and
/// falls back to CREATION order. It cannot fall back to the snapshot's own
/// order: processes come out of a hash map, so "unsorted" would reshuffle
/// the whole tree on every tick. Start time plus PID is stable, and it is
/// the order the OS actually created the children in.
fn sort_indexed_processes(
    list: &mut [(usize, &ProcessEntry)],
    sort_col: ColumnId,
    order: SortOrder,
) {
    if order == SortOrder::Hierarchical {
        list.sort_by(|(_, a), (_, b)| {
            a.start_epoch_s
                .cmp(&b.start_epoch_s)
                .then_with(|| a.pid.cmp(&b.pid))
        });
        return;
    }
    let ascending = order.ascending();
    list.sort_by(|(_, a), (_, b)| {
        let ordering = sort_col.compare(a, b).then_with(|| a.pid.cmp(&b.pid));
        if ascending {
            ordering
        } else {
            ordering.reverse()
        }
    });
}

fn mark_tree_component(
    root: u32,
    children: &HashMap<u32, Vec<(usize, &ProcessEntry)>>,
    covered: &mut HashSet<u32>,
) {
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if !covered.insert(pid) {
            continue;
        }
        stack.extend(
            children
                .get(&pid)
                .into_iter()
                .flatten()
                .map(|(_, child)| child.pid),
        );
    }
}

fn process_status_text(process: &ProcessEntry) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    let base = match process.status {
        ProcStatus::Running => "",
        ProcStatus::Suspended => i18n::tr(K::StSuspended),
        ProcStatus::NotResponding => i18n::tr(K::StNotResponding),
    };
    if process.power_throttled == Some(true) {
        if base.is_empty() {
            Cow::Borrowed(i18n::tr(K::StEfficiencyMode))
        } else {
            Cow::Owned(format!("{base}, {}", i18n::tr(K::StEfficiencyMode)))
        }
    } else {
        Cow::Borrowed(base)
    }
}

fn row_from_process(proc_idx: usize, p: &ProcessEntry, depth: usize, children: bool) -> Row {
    Row {
        pid: p.pid,
        start_epoch_s: p.creation_identity(),
        proc_idx,
        depth,
        children,
    }
}

/// Identity gate shared by every destructive context-menu action (audit:
/// End Task and Efficiency mode had one; priority/suspend/affinity did not).
/// The rendered row can be stale — especially while sampling is paused — so
/// re-check the start time against the latest snapshot before dispatching.
fn identity_still_live(app: &TaskManApp, p: &ProcessEntry) -> bool {
    app.identity_is_live(&crate::app::ProcessIdentity {
        pid: p.pid,
        start_epoch_s: p.creation_identity(),
    })
}

fn action_targets(
    app: &TaskManApp,
    p: &ProcessEntry,
    batch: bool,
) -> Vec<crate::app::ProcessIdentity> {
    if batch {
        app.live_selection_targets()
            .into_iter()
            .map(|(identity, _)| identity)
            .collect()
    } else if identity_still_live(app, p) {
        vec![crate::app::ProcessIdentity {
            pid: p.pid,
            start_epoch_s: p.creation_identity(),
        }]
    } else {
        Vec::new()
    }
}

/// The core-type preference every target is already known to share, for a
/// batch menu: `None` when any target is unknown or differs, so no radio
/// ticks rather than a guessed one.
pub(crate) fn shared_core_type(
    app: &TaskManApp,
    targets: &[crate::app::ProcessIdentity],
) -> Option<CoreTypePreference> {
    let mut preferences = targets.iter().map(|target| app.core_type_of(target));
    let first = preferences.next()??;
    preferences
        .all(|preference| preference == Some(first))
        .then_some(first)
}

fn set_priority_for_targets(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    targets: Vec<crate::app::ProcessIdentity>,
    cls: PriorityClass,
    key: K,
) {
    let total = targets.len();
    if total == 0 {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    app.record_manual_priority_overrides(&targets, cls);
    let actions = app.actions.clone();
    let completed = Arc::new(AtomicUsize::new(0));
    let completed_for_msg = completed.clone();
    let completed_for_job = completed.clone();
    let msg = move || {
        let base = i18n::trf(K::PrioritySetMsg, &[i18n::tr(key)]);
        if total > 1 {
            format!(
                "{base} ({}/{total})",
                completed_for_msg.load(Ordering::Relaxed)
            )
        } else {
            base
        }
    };
    app.run_action_refreshing(ctx, msg, move || {
        crate::action_executor::apply_batch(targets, &completed_for_job, |identity| {
            actions.set_priority_checked(identity.pid, identity.start_epoch_s, cls)
        })
    });
}

fn set_affinity_for_targets(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    targets: Vec<crate::app::ProcessIdentity>,
    mask: u64,
) {
    let total = targets.len();
    if total == 0 {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    let actions = app.actions.clone();
    let completed = Arc::new(AtomicUsize::new(0));
    let completed_for_msg = completed.clone();
    let completed_for_job = completed.clone();
    let msg = move || {
        let base = i18n::tr(K::AffinitySet).to_string();
        if total > 1 {
            format!(
                "{base} ({}/{total})",
                completed_for_msg.load(Ordering::Relaxed)
            )
        } else {
            base
        }
    };
    app.run_action_refreshing(ctx, msg, move || {
        crate::action_executor::apply_batch(targets, &completed_for_job, |identity| {
            actions.set_affinity_mask_checked(identity.pid, identity.start_epoch_s, mask)
        })
    });
}

pub(crate) fn scheduling_rule_key(process: &ProcessEntry) -> Option<String> {
    process
        .exe_path
        .as_deref()
        .map(tm_core::settings::process_rule_key)
}

fn update_saved_priority(app: &mut TaskManApp, key: &str, priority: Option<PriorityClass>) {
    let empty = {
        let rule = app
            .shared
            .settings
            .process_rules
            .entry(key.to_string())
            .or_default();
        rule.priority = priority;
        rule.is_empty()
    };
    if empty {
        app.shared.settings.process_rules.remove(key);
    }
    app.save_settings();
}

fn update_saved_child_priority(
    app: &mut TaskManApp,
    key: &str,
    policy: Option<ChildPriorityPolicy>,
) {
    let empty = {
        let rule = app
            .shared
            .settings
            .process_rules
            .entry(key.to_string())
            .or_default();
        rule.child_priority = policy;
        rule.is_empty()
    };
    if empty {
        app.shared.settings.process_rules.remove(key);
    }
    app.save_settings();
}

fn update_saved_child_core_type(
    app: &mut TaskManApp,
    key: &str,
    policy: Option<ChildCoreTypePolicy>,
) {
    let empty = {
        let rule = app
            .shared
            .settings
            .process_rules
            .entry(key.to_string())
            .or_default();
        rule.child_core_type = policy;
        rule.is_empty()
    };
    if empty {
        app.shared.settings.process_rules.remove(key);
    }
    app.save_settings();
}

fn update_saved_affinity(app: &mut TaskManApp, key: &str, affinity_mask: Option<u64>) {
    let empty = {
        let rule = app
            .shared
            .settings
            .process_rules
            .entry(key.to_string())
            .or_default();
        rule.affinity_mask = affinity_mask;
        rule.is_empty()
    };
    if empty {
        app.shared.settings.process_rules.remove(key);
    }
    app.save_settings();
}

fn update_saved_core_type(app: &mut TaskManApp, key: &str, core_type: Option<CoreTypePreference>) {
    let empty = {
        let rule = app
            .shared
            .settings
            .process_rules
            .entry(key.to_string())
            .or_default();
        rule.core_type = core_type;
        rule.is_empty()
    };
    if empty {
        app.shared.settings.process_rules.remove(key);
    }
    app.save_settings();
}

/// Apply a core-type choice to `targets`, recording it optimistically so the
/// menu radios reflect it on the next frame (a failed action toasts, like
/// priority does).
fn set_core_type_for_targets(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    targets: Vec<crate::app::ProcessIdentity>,
    preference: CoreTypePreference,
    key: K,
) {
    let total = targets.len();
    if total == 0 {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    app.record_core_type_overrides(&targets, preference);
    let actions = app.actions.clone();
    let completed = Arc::new(AtomicUsize::new(0));
    let completed_for_msg = completed.clone();
    let completed_for_job = completed.clone();
    let msg = move || {
        let base = i18n::trf(K::CoreTypeSetMsg, &[i18n::tr(key)]);
        if total > 1 {
            format!(
                "{base} ({}/{total})",
                completed_for_msg.load(Ordering::Relaxed)
            )
        } else {
            base
        }
    };
    app.run_action_refreshing(ctx, msg, move || {
        crate::action_executor::apply_batch(targets, &completed_for_job, |identity| {
            actions.set_core_type_checked(identity.pid, identity.start_epoch_s, preference)
        })
    });
}

/// The Processor-cores submenu shared by the Details and Processes context
/// menus, offered only on a hybrid CPU whose backend supports core types.
///
/// `current` ticks the preference every target shares (`None` when they
/// differ or the on-open query has not answered yet — no radio ticks rather
/// than a guessed one). `save_rule` is `None` for a batch, which offers no
/// saved rule at all, and `Some(None)` for a single target whose program
/// cannot be keyed (no path). Targets are resolved at click time, so a
/// process that died while the menu was open is never acted on.
pub(crate) fn core_type_submenu(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    label: &str,
    current: Option<CoreTypePreference>,
    save_rule: Option<Option<String>>,
    targets: &dyn Fn(&TaskManApp) -> Vec<crate::app::ProcessIdentity>,
) {
    menu::submenu(ui, label, |ui| {
        let rule_key = save_rule.clone().flatten();
        let mut save_core_type = rule_key.as_ref().is_some_and(|key| {
            app.shared
                .settings
                .process_rules
                .get(key)
                .is_some_and(|rule| rule.core_type.is_some())
        });
        for (preference, key) in [
            (CoreTypePreference::Both, K::CoreTypeBoth),
            (CoreTypePreference::Performance, K::CoreTypePerformance),
            (CoreTypePreference::Efficiency, K::CoreTypeEfficiency),
            (CoreTypePreference::ForceAll, K::CoreTypeForceAll),
        ] {
            if menu::check(ui, i18n::tr(key), current == Some(preference)).clicked() {
                let targets = targets(app);
                if targets.is_empty() {
                    app.shared.toast(i18n::tr(K::ProcessExited));
                    ui.close();
                    return;
                }
                set_core_type_for_targets(app, ctx, targets, preference, key);
                if save_core_type && let Some(rule_key) = rule_key.as_deref() {
                    update_saved_core_type(app, rule_key, Some(preference));
                }
                ui.close();
            }
        }
        if save_rule.is_some() {
            menu::separator(ui);
            let save = menu::toggle_enabled(
                ui,
                i18n::tr(K::SaveCoreTypeForProgram),
                &mut save_core_type,
                rule_key.is_some() && current.is_some(),
            )
            .on_disabled_hover_text(i18n::tr(K::SaveRuleNeedsPath));
            if save.changed()
                && let Some(rule_key) = rule_key.as_deref()
            {
                update_saved_core_type(app, rule_key, save_core_type.then_some(current).flatten());
            }
            if let Some(rule_key) = rule_key.as_deref() {
                menu::separator(ui);
                child_core_type_submenu(app, ui, rule_key);
            }
        }
    });
}

fn child_priority_submenu(app: &mut TaskManApp, ui: &mut egui::Ui, rule_key: &str) {
    menu::submenu(ui, i18n::tr(K::ChildProcessPriority), |ui| {
        let current = app
            .shared
            .settings
            .process_rules
            .get(rule_key)
            .and_then(|rule| rule.child_priority);
        for (policy, key) in [
            (ChildPriorityPolicy::Inherit, K::ChildPriorityInherit),
            (ChildPriorityPolicy::NoInherit, K::ChildPriorityReset),
        ] {
            if menu::check(ui, i18n::tr(key), current == Some(policy)).clicked() {
                let next = (current != Some(policy)).then_some(policy);
                update_saved_child_priority(app, rule_key, next);
                ui.close();
            }
        }
        menu::submenu(ui, i18n::tr(K::ChildPriorityOverride), |ui| {
            for (cls, key) in [
                (PriorityClass::Realtime, K::PrioRealtime),
                (PriorityClass::High, K::PrioHigh),
                (PriorityClass::AboveNormal, K::PrioAboveNormal),
                (PriorityClass::Normal, K::PrioNormal),
                (PriorityClass::BelowNormal, K::PrioBelowNormal),
                (PriorityClass::Low, K::PrioLow),
            ] {
                let policy = ChildPriorityPolicy::Override(cls);
                if menu::check(ui, i18n::tr(key), current == Some(policy)).clicked() {
                    update_saved_child_priority(app, rule_key, Some(policy));
                    ui.close();
                }
            }
        });
        menu::separator(ui);
        if menu::check(ui, i18n::tr(K::ChildPriorityNone), current.is_none()).clicked() {
            update_saved_child_priority(app, rule_key, None);
            ui.close();
        }
    });
}

/// The Child-core-type submenu of the Processor-cores menu: which core type
/// future children of this program get. Mirrors [`child_priority_submenu`].
fn child_core_type_submenu(app: &mut TaskManApp, ui: &mut egui::Ui, rule_key: &str) {
    menu::submenu(ui, i18n::tr(K::ChildProcessCoreType), |ui| {
        let current = app
            .shared
            .settings
            .process_rules
            .get(rule_key)
            .and_then(|rule| rule.child_core_type);
        for (policy, key) in [
            (ChildCoreTypePolicy::Inherit, K::ChildCoreTypeInherit),
            (ChildCoreTypePolicy::NoInherit, K::ChildCoreTypeReset),
        ] {
            if menu::check(ui, i18n::tr(key), current == Some(policy)).clicked() {
                let next = (current != Some(policy)).then_some(policy);
                update_saved_child_core_type(app, rule_key, next);
                ui.close();
            }
        }
        menu::submenu(ui, i18n::tr(K::ChildCoreTypeOverride), |ui| {
            for (preference, key) in [
                (CoreTypePreference::Both, K::CoreTypeBoth),
                (CoreTypePreference::Performance, K::CoreTypePerformance),
                (CoreTypePreference::Efficiency, K::CoreTypeEfficiency),
                (CoreTypePreference::ForceAll, K::CoreTypeForceAll),
            ] {
                let policy = ChildCoreTypePolicy::Override(preference);
                if menu::check(ui, i18n::tr(key), current == Some(policy)).clicked() {
                    update_saved_child_core_type(app, rule_key, Some(policy));
                    ui.close();
                }
            }
        });
        menu::separator(ui);
        if menu::check(ui, i18n::tr(K::ChildCoreTypeNone), current.is_none()).clicked() {
            update_saved_child_core_type(app, rule_key, None);
            ui.close();
        }
    });
}

/// The Priority submenu shared by the Details and Processes context menus.
///
/// `current` ticks the class every target has (`None` when they differ).
/// `save_rule` is `None` for a batch, which offers no saved rule at all, and
/// `Some(None)` for a single target whose program cannot be keyed (no path).
/// Targets are resolved at click time, so a process that died while the menu
/// was open is never acted on.
pub(crate) fn priority_submenu(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    label: &str,
    current: Option<PriorityClass>,
    save_rule: Option<Option<String>>,
    targets: &dyn Fn(&TaskManApp) -> Vec<crate::app::ProcessIdentity>,
) {
    menu::submenu(ui, label, |ui| {
        let rule_key = save_rule.clone().flatten();
        let mut save_priority = rule_key.as_ref().is_some_and(|key| {
            app.shared
                .settings
                .process_rules
                .get(key)
                .is_some_and(|rule| rule.priority.is_some())
        });
        for (cls, key) in [
            (PriorityClass::Realtime, K::PrioRealtime),
            (PriorityClass::High, K::PrioHigh),
            (PriorityClass::AboveNormal, K::PrioAboveNormal),
            (PriorityClass::Normal, K::PrioNormal),
            (PriorityClass::BelowNormal, K::PrioBelowNormal),
            (PriorityClass::Low, K::PrioLow),
        ] {
            if menu::check(ui, i18n::tr(key), current == Some(cls)).clicked() {
                let targets = targets(app);
                if targets.is_empty() {
                    app.shared.toast(i18n::tr(K::ProcessExited));
                    ui.close();
                    return;
                }
                set_priority_for_targets(app, ctx, targets, cls, key);
                if save_priority && let Some(rule_key) = rule_key.as_deref() {
                    update_saved_priority(app, rule_key, Some(cls));
                }
                ui.close();
            }
        }
        if save_rule.is_some() {
            menu::separator(ui);
            let known = current.filter(|class| *class != PriorityClass::Unknown);
            let save = menu::toggle_enabled(
                ui,
                i18n::tr(K::SavePriorityForProgram),
                &mut save_priority,
                rule_key.is_some() && known.is_some(),
            )
            .on_disabled_hover_text(i18n::tr(K::SaveRuleNeedsPath));
            if save.changed()
                && let Some(rule_key) = rule_key.as_deref()
            {
                update_saved_priority(app, rule_key, save_priority.then_some(known).flatten());
            }
            if app.actions.capabilities().set_priority
                && let Some(rule_key) = rule_key.as_deref()
            {
                menu::separator(ui);
                child_priority_submenu(app, ui, rule_key);
            }
        }
    });
}

/// Open the affinity dialog for `targets`, pre-loaded from `identity`'s
/// current mask. `rule_key` offers the saved per-program rule (single
/// targets only).
pub(crate) fn open_affinity_dialog(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    identity: crate::app::ProcessIdentity,
    targets: Vec<crate::app::ProcessIdentity>,
    rule_key: Option<String>,
) {
    if targets.is_empty() {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    let rule_key = if targets.len() == 1 { rule_key } else { None };
    let save_for_program = rule_key.as_ref().is_some_and(|key| {
        app.shared
            .settings
            .process_rules
            .get(key)
            .is_some_and(|rule| rule.affinity_mask.is_some())
    });
    let load_result = Arc::new(Mutex::new(None));
    app.affinity_dialog = Some(AffinityDialog {
        identity: identity.clone(),
        targets,
        mask: None,
        system_mask: None,
        error: None,
        load_result: load_result.clone(),
        save_for_program,
        rule_key,
    });
    let actions = app.actions.clone();
    let worker_result = load_result.clone();
    let job = move || {
        let result = actions
            .get_affinity_mask_checked(identity.pid, identity.start_epoch_s)
            .and_then(|mask| {
                actions
                    .system_affinity_mask()
                    .map(|system_mask| (mask, system_mask))
            })
            .map_err(|error| error.to_string());
        *tm_core::sync::lock(&worker_result) = Some(result);
    };
    let wake = {
        let ctx = ctx.clone();
        move || ctx.request_repaint()
    };
    match &app.shared.executor {
        Some(executor) => {
            if !executor.run_quiet(wake, job) {
                *tm_core::sync::lock(&load_result) =
                    Some(Err(i18n::tr(K::ActionQueueFull).to_string()));
                ctx.request_repaint();
            }
        }
        None => {
            drop(job);
            *tm_core::sync::lock(&load_result) = Some(Err(i18n::tr(K::ActionFailed).to_string()));
            ctx.request_repaint();
        }
    }
}

/// Context menu mirroring the Win11 TM Details tab.
pub fn context_menu(app: &mut TaskManApp, ui: &mut egui::Ui, p: &ProcessEntry, has_children: bool) {
    let ctx = ui.ctx().clone();
    ui.set_min_width(230.0);
    menu::title(ui, p.shown_name());
    menu::separator(ui);

    if app.details_state.is_tree() && has_children {
        let expanded = app.details_state.is_expanded(p.pid);
        let label = if expanded {
            i18n::tr(K::Collapse)
        } else {
            i18n::tr(K::Expand)
        };
        if menu::item(ui, label).clicked() {
            app.details_state.toggle_expanded(p.pid);
            ui.close();
        }
        menu::separator(ui);
    }

    if menu::item(ui, i18n::tr(K::CopyName)).clicked() {
        ui.ctx().copy_text(p.shown_name().to_string());
        app.shared.toast(i18n::tr(K::Copied));
        ui.close();
    }
    if menu::item(ui, i18n::tr(K::OnlineSearch)).clicked() {
        let url = search::online_search_url(p.shown_name());
        let actions = app.actions.clone();
        app.run_shell_action(ui.ctx(), move || actions.open_url(&url));
        ui.close();
    }
    // With several rows selected the menu was opened on one of them, so the
    // repeatable commands apply to the whole selection — the point of having
    // selected them. The label says how many, so it is never a surprise.
    let batch = app.selection.len() > 1 && app.selection.contains_pid(p.pid);
    let selected_count = app.selection.len();
    let can_end_tree = app.actions.capabilities().end_process_tree;
    let batch_label = move |base: &str| {
        if batch {
            format!("{base} ({selected_count})")
        } else {
            base.to_string()
        }
    };
    if menu::item(ui, &batch_label(i18n::tr(K::EndTask))).clicked() {
        if batch {
            let ctx = ctx.clone();
            app.end_selected(&ctx);
        } else {
            end_process(
                app,
                &ctx,
                p.pid,
                p.creation_identity(),
                false,
                false,
                p.shown_name(),
            );
        }
        ui.close();
    }
    if can_end_tree && menu::item(ui, &batch_label(i18n::tr(K::EndTree))).clicked() {
        if batch {
            let targets = app.live_selection_targets();
            app.pending_process_end = Some(crate::app::PendingProcessEnd {
                targets,
                tree: true,
                force: false,
            });
        } else {
            end_process(
                app,
                &ctx,
                p.pid,
                p.creation_identity(),
                true,
                false,
                p.shown_name(),
            );
        }
        ui.close();
    }
    // Offered only where a graceful phase exists to skip (Linux): on a backend
    // whose termination is already forceful, a second entry would do exactly
    // what "End task" does.
    if app.actions.capabilities().force_kill
        && menu::item(ui, &batch_label(i18n::tr(K::ForceKill))).clicked()
    {
        if batch {
            app.pending_process_end = Some(crate::app::PendingProcessEnd {
                targets: app.live_selection_targets(),
                tree: false,
                force: true,
            });
        } else {
            end_process(
                app,
                &ctx,
                p.pid,
                p.creation_identity(),
                false,
                true,
                p.shown_name(),
            );
        }
        ui.close();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = p.name.as_str();
    }
    // Restarting the shell is a singleton operation on the clicked row, never
    // a batch command, so it is offered whenever that row is a live
    // explorer.exe — same entry the top bar shows for this selection.
    #[cfg(target_os = "windows")]
    if let Some(target) = crate::app_ui::explorer_restart_identity(
        app,
        crate::app::ProcessIdentity {
            pid: p.pid,
            start_epoch_s: p.creation_identity(),
        },
        p.synthetic,
    ) && menu::item(ui, i18n::tr(K::RestartService)).clicked()
    {
        crate::app_ui::restart_explorer(app, &ctx, target);
        ui.close();
    }

    // Saved scheduling rules are program-scoped, not selection-scoped. Hide
    // that control for a batch so changing several processes cannot silently
    // persist a rule only for the row that opened the menu.
    let rule_key = if batch { None } else { scheduling_rule_key(p) };
    let targets = |app: &TaskManApp| action_targets(app, p, batch);
    priority_submenu(
        app,
        ui,
        &ctx,
        &batch_label(i18n::tr(K::Priority)),
        Some(p.priority),
        (!batch).then_some(rule_key.clone()),
        &targets,
    );
    if app.actions.capabilities().set_affinity
        && menu::item(ui, &batch_label(i18n::tr(K::SetAffinity))).clicked()
    {
        let targets = targets(app);
        let identity = crate::app::ProcessIdentity {
            pid: p.pid,
            start_epoch_s: p.creation_identity(),
        };
        open_affinity_dialog(app, &ctx, identity, targets, rule_key.clone());
        ui.close();
    }
    // Core-type restriction exists only on a hybrid CPU; on a uniform one
    // there is nothing to choose between, so the entry stays hidden.
    if app.actions.capabilities().set_core_type
        && app
            .latest_snapshot()
            .is_some_and(|snapshot| snapshot.cpu.is_hybrid)
    {
        let identity = crate::app::ProcessIdentity {
            pid: p.pid,
            start_epoch_s: p.creation_identity(),
        };
        let current = if batch {
            // No per-target queries for a batch: tick only a preference
            // every target is already known to share.
            shared_core_type(app, &targets(app))
        } else {
            // Read the process's CURRENT setting once per generation; the
            // answer lands in core_type_state on a later frame.
            app.query_core_type_once(&identity, &ctx);
            app.core_type_of(&identity)
        };
        core_type_submenu(
            app,
            ui,
            &ctx,
            &batch_label(i18n::tr(K::ProcessorCores)),
            current,
            (!batch).then_some(rule_key.clone()),
            &targets,
        );
    }

    let suspended = p.status == ProcStatus::Suspended;
    let suspend_label = if suspended {
        i18n::tr(K::ResumeProc)
    } else {
        i18n::tr(K::SuspendProc)
    };
    let suspend_text = batch_label(suspend_label);
    if menu::item(ui, &suspend_text).clicked() {
        let target_suspended = !suspended;
        if batch {
            let targets = app
                .live_selection_targets()
                .into_iter()
                .map(|(identity, _)| identity)
                .collect();
            app.set_suspended_batch(&ctx, targets, target_suspended);
        } else {
            if !identity_still_live(app, p) {
                app.shared.toast(i18n::tr(K::ProcessExited));
                ui.close();
                return;
            }
            let target = crate::app::ProcessIdentity {
                pid: p.pid,
                start_epoch_s: p.creation_identity(),
            };
            app.set_suspended_batch(&ctx, vec![target], target_suspended);
        }
        ui.close();
    }

    menu::separator(ui);

    if app.actions.capabilities().efficiency_mode {
        let eco_on = p.power_throttled == Some(true);
        // A tick on one "Efficiency mode" entry, not two opposite verbs:
        // the menu shows the process's CURRENT state, the way Task Manager
        // and every other Windows menu toggle does.
        if menu::check_enabled(
            ui,
            i18n::tr(K::EfficiencyMode),
            eco_on,
            p.power_throttled.is_some(),
        )
        .on_disabled_hover_text(i18n::tr(K::NotAllowed))
        .clicked()
        {
            crate::tabs::processes::toggle_efficiency_mode(
                app,
                &ctx,
                &crate::app::ProcessIdentity {
                    pid: p.pid,
                    start_epoch_s: p.creation_identity(),
                },
            );
            ui.close();
        }
    }

    #[cfg(target_os = "windows")]
    {
        let uac_enabled = p.uac_virtualization == Some(UacVirtualization::Enabled);
        let uac_changeable = matches!(
            p.uac_virtualization,
            Some(UacVirtualization::Enabled | UacVirtualization::Disabled)
        );
        if menu::check_enabled(
            ui,
            i18n::tr(K::UacVirtualization),
            uac_enabled,
            uac_changeable,
        )
        .on_disabled_hover_text(i18n::tr(K::NotAllowed))
        .clicked()
        {
            if !identity_still_live(app, p) {
                app.shared.toast(i18n::tr(K::ProcessExited));
            } else {
                app.pending_uac_virtualization = Some(crate::app::PendingUacVirtualization {
                    identity: crate::app::ProcessIdentity {
                        pid: p.pid,
                        start_epoch_s: p.creation_identity(),
                    },
                    name: p.shown_name().to_string(),
                    enabled: !uac_enabled,
                });
            }
            ui.close();
        }
    }
    if app.actions.capabilities().services_list
        && menu::item(ui, i18n::tr(K::GoToServices)).clicked()
    {
        app.goto_services_for_pid(p.pid, &ctx);
        ui.close();
    }

    // A kernel pseudo-process's `exe_path` is a bare name ("Registry",
    // "Memory Compression"), not a file: enabling Explorer actions for it
    // opens nothing or the current directory. `row_icon_key` applies the
    // same "this can name an image" rule the icon column uses.
    let image_path = crate::icon_cache::row_icon_key(p.exe_path.as_deref());
    if let Some(path) = image_path.as_deref()
        && menu::item(ui, i18n::tr(K::OpenFileLocation)).clicked()
    {
        let actions = app.actions.clone();
        let path2 = path.to_string();
        app.run_action(&ctx, String::new, move || {
            actions.open_file_location(&path2)
        });
        ui.close();
    }
    #[cfg(target_os = "windows")]
    let is_system_kernel = !batch && p.pid == 4;
    #[cfg(not(target_os = "windows"))]
    let is_system_kernel = false;
    #[cfg(target_os = "windows")]
    if is_system_kernel
        && menu::item(ui, i18n::tr(K::CreateLiveKernelDump))
            .on_hover_text(i18n::tr(K::CreateLiveKernelDumpTip))
            .clicked()
    {
        create_live_kernel_dump(app, &ctx, p.clone());
        ui.close();
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if !is_system_kernel {
        menu::submenu(ui, &batch_label(i18n::tr(K::CreateDumpFile)), |ui| {
            for (dump_type, key, tip_key) in [
                (DumpType::Minimal, K::DumpMinimal, K::DumpMinimalTip),
                (DumpType::Limited, K::DumpLimited, K::DumpLimitedTip),
                (DumpType::Normal, K::DumpNormal, K::DumpNormalTip),
                (DumpType::Full, K::DumpFull, K::DumpFullTip),
            ] {
                if menu::item(ui, i18n::tr(key))
                    .on_hover_text(i18n::tr(tip_key))
                    .clicked()
                {
                    if batch {
                        let targets: Vec<ProcessEntry> = app
                            .latest_snapshot()
                            .map(|snap| {
                                app.selection
                                    .all()
                                    .iter()
                                    .filter_map(|id| snap.process(id.pid).cloned())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if targets.is_empty() {
                            app.shared.toast(i18n::tr(K::ProcessExited));
                        } else {
                            create_dumps(app, &ctx, targets, dump_type);
                        }
                    } else {
                        create_dumps(app, &ctx, vec![p.clone()], dump_type);
                    }
                    ui.close();
                }
            }
        });
    }

    menu::separator(ui);
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let file_properties =
            menu::item_enabled(ui, i18n::tr(K::FileProperties), image_path.is_some())
                .on_disabled_hover_text(i18n::tr(K::NoFileForProcess));
        if file_properties.clicked() {
            if let Some(path) = image_path.as_deref() {
                let actions = app.actions.clone();
                let path = path.to_owned();
                app.run_shell_action(ui.ctx(), move || actions.open_properties(&path));
            }
            ui.close();
        }
    }
    if menu::item(ui, i18n::tr(K::ProcessProperties)).clicked() {
        open_process_properties(
            app,
            crate::app::ProcessIdentity {
                pid: p.pid,
                start_epoch_s: p.creation_identity(),
            },
        );
        ui.close();
    }
}

pub fn uac_virtualization_dialog(app: &mut TaskManApp, ctx: &egui::Context) {
    let Some(pending) = app.pending_uac_virtualization.clone() else {
        return;
    };
    let focus_id = egui::Id::unique("uac-dialog-focus-primary");
    let restore_id = egui::Id::unique("uac-dialog-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        // Remember what held focus before the dialog took over, so closing
        // can hand it back.
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }
    let mut open = true;
    // Consume before the window so egui's built-in focused-button activation
    // cannot double-fire, and let the SAFE action own the default: Enter and
    // Escape both cancel until focus deliberately moves to Apply.
    let keys = crate::app_ui::consume_dialog_keys(ctx, true);
    let mut focused: bool = ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false);
    focused = crate::app_ui::update_end_task_dialog_focus(
        focused,
        keys.tab,
        keys.shift_tab,
        keys.left,
        keys.right,
    );
    let mut decision = crate::app_ui::dialog_key_decision(keys, focused, true)
        .map(|d| matches!(d, crate::app_ui::DialogDecision::Primary));
    let pal = crate::theme::palette_ctx(ctx);
    egui::Window::new(i18n::tr(K::UacVirtualization))
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(crate::app_ui::CONFIRM_DIALOG_SIZE)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(i18n::trf(K::UacVirtualizationConfirm, &[&pending.name]));
            ui.add_space(10.0);
            match crate::app_ui::dialog_button_row(
                ui,
                ctx,
                &pal,
                i18n::tr(K::Cancel),
                Some((i18n::tr(K::Apply), true)),
                &mut focused,
            ) {
                crate::app_ui::DialogButtonClick::Safe => decision = Some(false),
                crate::app_ui::DialogButtonClick::Primary => decision = Some(true),
                crate::app_ui::DialogButtonClick::None => {}
            }
        });
    ctx.data_mut(|d| d.insert_temp(focus_id, focused));
    if !open {
        decision = Some(false);
    }
    if let Some(confirm) = decision {
        // The dialog is done whichever way it resolved; hand keyboard focus
        // back to what held it before the dialog took it.
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
        app.pending_uac_virtualization = None;
        if confirm {
            if !app.identity_is_live(&pending.identity) {
                app.shared.toast(i18n::tr(K::ProcessExited));
                return;
            }
            let actions = app.actions.clone();
            let identity = pending.identity;
            let enabled = pending.enabled;
            app.run_action_refreshing(
                ctx,
                || i18n::tr(K::UacVirtualizationChanged).to_string(),
                move || {
                    actions.set_uac_virtualization_checked(
                        identity.pid,
                        identity.start_epoch_s,
                        enabled,
                    )
                },
            );
        }
    }
}

fn end_process(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    pid: u32,
    start: Option<i64>,
    tree: bool,
    force: bool,
    name: &str,
) {
    app.end_process_identity(
        ctx,
        crate::app::ProcessIdentity {
            pid,
            start_epoch_s: start,
        },
        tree,
        force,
        name.to_string(),
    );
}

/// `YYYYMMDD-HHMMSS` (UTC) for a dump file name.
///
/// UTC rather than local time because the only jobs this has are ordering and
/// uniqueness, and UTC does both without a DST fold. Built from the wall clock
/// rather than a formatting crate because it must never fail: a dump the user
/// just waited for cannot be lost to a name.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn local_timestamp_for_filename() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = now / 86_400;
    let seconds = now % 86_400;
    // Civil-from-days (Howard Hinnant's algorithm), which is exact and has no
    // table to get wrong.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn estimate_dump_bytes(p: &ProcessEntry, dump_type: DumpType) -> Option<u64> {
    match dump_type {
        DumpType::Minimal => None,
        DumpType::Limited | DumpType::Normal | DumpType::Full => {
            let commit = p.commit_bytes.unwrap_or(0);
            let mem = p.mem_bytes;
            let est = commit.max(mem);
            if est > 0 { Some(est) } else { None }
        }
    }
}

pub(crate) fn dump_filename_for_process(p: &ProcessEntry, timestamp: &str) -> String {
    let raw_stem = p.name.trim_end_matches(".exe").trim_end_matches(".EXE");
    let stem: String = raw_stem
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c => c,
        })
        .collect();
    let stem = if stem.is_empty() { "process" } else { &stem };
    #[cfg(target_os = "linux")]
    let ext = "core";
    #[cfg(not(target_os = "linux"))]
    let ext = "dmp";
    format!("{stem}_{}_{timestamp}.{ext}", p.pid)
}

#[allow(dead_code)]
pub(crate) fn create_dump(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    p: &ProcessEntry,
    dump_type: DumpType,
) {
    create_dumps(app, ctx, vec![p.clone()], dump_type);
}

#[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
pub(crate) fn create_dumps(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    processes: Vec<ProcessEntry>,
    dump_type: DumpType,
) {
    let live_processes: Vec<ProcessEntry> = processes
        .into_iter()
        .filter(|p| identity_still_live(app, p))
        .collect();
    if live_processes.is_empty() {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    if !app.shared.dump_write.begin() {
        app.shared.toast_alert(i18n::tr(K::DumpAlreadyRunning));
        return;
    }

    let timestamp = local_timestamp_for_filename();
    // The file/folder picker is a blocking system dialog. It runs on its own
    // thread so the UI keeps painting and answering input (a modal dialog on
    // the UI thread starves WM_PAINT and the whole window goes stale while it
    // is open). `poll_dump_picker` picks the answer up on a later frame.
    let (tx, rx) = std::sync::mpsc::channel::<Option<std::path::PathBuf>>();
    let single_default_name = (live_processes.len() == 1)
        .then(|| dump_filename_for_process(&live_processes[0], &timestamp));
    // The dialog's owner is resolved here, on the UI thread, while the window
    // handle is known: an unowned system dialog can end up behind our window.
    #[cfg(target_os = "windows")]
    let parent = crate::dialogs::main_window_parent();
    let wake = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("tm-dump-picker".into())
        .spawn(move || {
            #[cfg(target_os = "windows")]
            let parent = parent.as_ref();
            let dialog = rfd::FileDialog::new();
            #[cfg(target_os = "windows")]
            let dialog = match parent {
                Some(parent) => dialog.set_parent(parent),
                None => dialog,
            };
            let picked = if let Some(default_name) = single_default_name {
                dialog.set_file_name(&default_name).save_file()
            } else {
                dialog
                    .set_title(i18n::tr(K::SelectDumpFolder))
                    .pick_folder()
            };
            let _ = tx.send(picked);
            wake.request_repaint();
        });
    if spawned.is_err() {
        app.shared.dump_write.end();
        app.shared.toast_alert(i18n::tr(K::ActionFailed));
        return;
    }
    app.pending_dump_pick = Some(PendingDumpPick {
        rx,
        processes: live_processes,
        dump_type,
        live_kernel: None,
        timestamp,
    });
}

/// Start a Windows live kernel memory dump on the System process (PID 4),
/// opening the save-file dialog on a background thread and honoring the user's
/// `Settings::live_kernel_dump` options.
#[cfg(target_os = "windows")]
pub(crate) fn create_live_kernel_dump(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    system_process: ProcessEntry,
) {
    if !app.shared.dump_write.begin() {
        app.shared.toast_alert(i18n::tr(K::DumpAlreadyRunning));
        return;
    }
    let timestamp = local_timestamp_for_filename();
    let default_name = format!("System-live-kernel-{timestamp}.dmp");
    let (tx, rx) = std::sync::mpsc::channel::<Option<std::path::PathBuf>>();
    let parent = crate::dialogs::main_window_parent();
    let wake = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("tm-dump-picker".into())
        .spawn(move || {
            let dialog = rfd::FileDialog::new();
            let dialog = match parent.as_ref() {
                Some(parent) => dialog.set_parent(parent),
                None => dialog,
            };
            let picked = dialog.set_file_name(&default_name).save_file();
            let _ = tx.send(picked);
            wake.request_repaint();
        });
    if spawned.is_err() {
        app.shared.dump_write.end();
        app.shared.toast_alert(i18n::tr(K::ActionFailed));
        return;
    }
    app.pending_dump_pick = Some(PendingDumpPick {
        rx,
        processes: vec![system_process],
        dump_type: DumpType::Full,
        live_kernel: Some(app.shared.settings.live_kernel_dump),
        timestamp,
    });
}

/// A dump whose destination is still being chosen in the system dialog.
pub(crate) struct PendingDumpPick {
    rx: std::sync::mpsc::Receiver<Option<std::path::PathBuf>>,
    processes: Vec<ProcessEntry>,
    dump_type: DumpType,
    live_kernel: Option<tm_core::model::LiveKernelDumpOptions>,
    timestamp: String,
}

/// Collect the answer of the dump destination dialog (see [`create_dumps`])
/// and start the dump job. Cheap when nothing is pending; call every frame.
pub(crate) fn poll_dump_picker(app: &mut TaskManApp, ctx: &egui::Context) {
    use std::sync::mpsc::TryRecvError;

    let Some(pending) = app.pending_dump_pick.as_ref() else {
        return;
    };
    let picked = match pending.rx.try_recv() {
        Ok(picked) => picked,
        Err(TryRecvError::Empty) => return,
        // The picker thread died without answering: treat as cancelled.
        Err(TryRecvError::Disconnected) => None,
    };
    let Some(PendingDumpPick {
        processes,
        dump_type,
        live_kernel,
        timestamp,
        ..
    }) = app.pending_dump_pick.take()
    else {
        return;
    };
    let Some(picked) = picked else {
        app.shared.dump_write.end();
        return;
    };
    let targets: Vec<(ProcessEntry, std::path::PathBuf)> = if processes.len() == 1 {
        processes.into_iter().map(|p| (p, picked.clone())).collect()
    } else {
        processes
            .into_iter()
            .map(|p| {
                let name = dump_filename_for_process(&p, &timestamp);
                let path = picked.join(name);
                (p, path)
            })
            .collect()
    };
    start_dump_job(app, ctx, targets, dump_type, live_kernel);
}

fn start_dump_job(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    targets: Vec<(ProcessEntry, std::path::PathBuf)>,
    dump_type: DumpType,
    live_kernel: Option<tm_core::model::LiveKernelDumpOptions>,
) {
    let count = targets.len();
    if count == 0 {
        app.shared.dump_write.end();
        return;
    }

    let first = &targets[0];
    let first_path_s = first.1.to_string_lossy().into_owned();
    let folder_s = if count > 1 {
        first
            .1
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };

    let actions = app.actions.clone();
    let toasts = app.shared.toasts.clone();
    let in_flight = app.shared.dump_write.clone();
    let wake = ctx.clone();

    let tracker = Arc::new(tm_core::model::DumpProgressTracker::new());
    let outcome = Arc::new(Mutex::new(None));

    let first_est = if live_kernel.is_some() {
        None
    } else {
        estimate_dump_bytes(&first.0, dump_type)
    };
    let current = Arc::new(Mutex::new(crate::app::ActiveDumpTargetInfo {
        index: 1,
        total: count,
        pid: first.0.pid,
        process_name: first.0.name.clone(),
        path: first.1.clone(),
        total_bytes_estimate: first_est,
    }));

    app.active_dump = Some(crate::app::ActiveDump {
        dump_type,
        is_live_kernel: live_kernel.is_some(),
        tracker: tracker.clone(),
        started_at: std::time::Instant::now(),
        current: current.clone(),
        outcome: outcome.clone(),
    });

    let tracker_worker = tracker.clone();
    let current_worker = current.clone();
    let spawned = std::thread::Builder::new()
        .name("tm-dump".into())
        .spawn(move || {
            let mut succeeded: usize = 0;
            let mut failed: usize = 0;
            let mut last_err: Option<tm_core::TmError> = None;
            let mut cancelled = false;

            for (idx, (p, path)) in targets.into_iter().enumerate() {
                if tracker_worker.is_cancelled() {
                    cancelled = true;
                    break;
                }

                let est = if live_kernel.is_some() {
                    None
                } else {
                    estimate_dump_bytes(&p, dump_type)
                };
                {
                    let mut cur = tm_core::sync::lock(&current_worker);
                    cur.index = idx + 1;
                    cur.pid = p.pid;
                    cur.process_name = p.name.clone();
                    cur.path = path.clone();
                    cur.total_bytes_estimate = est;
                }
                tracker_worker.set_bytes_written(0);
                wake.request_repaint();

                let res = if let Some(options) = live_kernel {
                    actions.create_live_kernel_dump(&path, options, Some(tracker_worker.clone()))
                } else {
                    actions.create_dump_file_with_progress(
                        p.pid,
                        p.creation_identity(),
                        &path,
                        dump_type,
                        Some(tracker_worker.clone()),
                    )
                };

                match res {
                    Ok(()) => {
                        succeeded += 1;
                    }
                    Err(tm_core::TmError::Canceled) => {
                        cancelled = true;
                        break;
                    }
                    Err(err) => {
                        failed += 1;
                        last_err = Some(err);
                    }
                }
            }

            let fallback_err = || tm_core::TmError::Platform {
                context: "create_dump",
                detail: "dump creation failed".into(),
            };
            let final_res = if cancelled {
                crate::app::toast_from(&toasts, i18n::tr(K::DumpCancelled));
                Err(tm_core::TmError::Canceled)
            } else if count == 1 {
                if succeeded == 1 {
                    crate::app::toast_from(&toasts, i18n::trf(K::DumpWrittenMsg, &[&first_path_s]));
                    Ok(())
                } else {
                    let err = last_err.unwrap_or_else(fallback_err);
                    crate::app::toast_alert_from(
                        &toasts,
                        i18n::trf(K::ErrMsg, &[&err.to_string()]),
                    );
                    Err(err)
                }
            } else {
                if failed == 0 {
                    crate::app::toast_from(
                        &toasts,
                        i18n::trf(K::DumpBatchWrittenMsg, &[&succeeded.to_string(), &folder_s]),
                    );
                    Ok(())
                } else if succeeded > 0 {
                    crate::app::toast_alert_from(
                        &toasts,
                        i18n::trf(
                            K::DumpBatchPartialMsg,
                            &[
                                &succeeded.to_string(),
                                &count.to_string(),
                                &failed.to_string(),
                            ],
                        ),
                    );
                    Ok(())
                } else {
                    let err_msg = last_err
                        .as_ref()
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| i18n::tr(K::ActionFailed).to_string());
                    crate::app::toast_alert_from(&toasts, i18n::trf(K::ErrMsg, &[&err_msg]));
                    Err(last_err.unwrap_or_else(fallback_err))
                }
            };

            *tm_core::sync::lock(&outcome) = Some(final_res);
            in_flight.end();
            wake.request_repaint();
        });
    if spawned.is_err() {
        app.active_dump = None;
        app.shared.dump_write.end();
        app.shared.toast_alert(i18n::tr(K::ActionFailed));
    }
}

/// Width the painter will give `text` at `font`. Layout arithmetic that has
/// to reserve room beside a label must not guess at glyph advances, and the
/// name in the dump dialog is set in the semibold family, which the
/// proportional helper in tablekit cannot measure.
fn measure_text(ui: &egui::Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x
}

/// Ellipsize `s` so it fits `max_w` at `font`. Painter text is drawn
/// unclipped, so a string sharing a row with a right-aligned group must be
/// trimmed before it is laid out or it runs underneath that group.
fn ellipsize(ui: &egui::Ui, s: &str, font: &egui::FontId, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    let fits = |t: &str| measure_text(ui, t, font) <= max_w;
    if fits(s) {
        return s.to_owned();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "…";
        if fits(&t) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 && !fits("…") {
        // Not even the bare ellipsis fits: painting it would overshoot the
        // budget, which is the single thing this function must never do. When
        // the ellipsis alone does fit, lo == 0 is a real answer and the code
        // below builds it from the empty prefix.
        return String::new();
    }
    let mut t: String = chars[..lo].iter().collect();
    while t.ends_with(' ') {
        t.pop();
    }
    t.push('…');
    t
}

/// Width of the dump dialog's content column. `fixed_size` is the OUTER
/// window size, frame and its stroke included, so the column is set explicitly
/// inside it — this constant, not the frame arithmetic, is what the row is
/// laid out to.
const DUMP_ROW_W: f32 = 440.0;

/// Space the process name may use in the dump dialog's target row. The type
/// tag sits in a right_to_left group, which egui anchors at the row's right
/// edge and never clamps, so the tag and the two short labels beside it are
/// reserved before the free-text name is laid out.
fn dump_name_budget(
    ui: &egui::Ui,
    tag: &str,
    pid_text: &str,
    batch_text: Option<&str>,
    row_w: f32,
) -> f32 {
    // Measured in the fonts the row paints in: the PID and batch labels are
    // body text, so they resolve from the style exactly as their labels do,
    // and the tag takes Body's family at an explicit 12 pt because .size()
    // overrides only the size and leaves the family to the style.
    let small_font = egui::TextStyle::Body.resolve(ui.style());
    let tag_font = egui::FontId::new(12.0, small_font.family.clone());
    // Only three separators sit between the four widgets: left-to-right
    // advances by each widget's width plus item_spacing, and the tag sits
    // flush at the row's right edge. The fourth gap is one spare gap that
    // absorbs sub-pixel rounding between measuring and painting: item_spacing.x
    // is 8.0 in tm-ui/src/theme.rs, so that margin is 8 px today, and a
    // margin expressed as a fraction of item_spacing would vanish if the
    // spacing ever became 0.
    let reserved = measure_text(ui, tag, &tag_font)
        + measure_text(ui, pid_text, &small_font)
        + batch_text.map_or(0.0, |text| measure_text(ui, text, &small_font))
        + 4.0 * ui.spacing().item_spacing.x;
    row_w - reserved
}

pub fn dump_progress_dialog(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    pal: &crate::theme::Palette,
) {
    let Some(active) = app.active_dump.clone() else {
        return;
    };
    // The only close path: the dump finished (or aborted) and the outcome
    // arrived. Hand keyboard focus back to what held it before the dialog
    // took it, then close.
    if tm_core::sync::lock(&active.outcome).is_some() {
        let restore_id = egui::Id::unique("dump-progress-restore-focus");
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        app.active_dump = None;
        return;
    }
    // First frame pre-show: remember what held focus before the progress
    // dialog took it over.
    let restore_id = egui::Id::unique("dump-progress-restore-focus");
    if ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none()
    {
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }

    let current = active.current_info();
    let mut open = true;
    let title = if current.total > 1 {
        format!(
            "{} ({}/{})",
            i18n::tr(K::CreateDumpFile),
            current.index,
            current.total
        )
    } else {
        i18n::tr(K::CreateDumpFile).to_string()
    };
    let bytes = active.tracker.bytes_written();
    let is_cancelling = active.tracker.is_cancelled();
    let elapsed = active.started_at.elapsed();
    let secs = elapsed.as_secs_f64();
    let speed_mb_s = if secs > 0.2 {
        (bytes as f64 / (1024.0 * 1024.0)) / secs
    } else {
        0.0
    };

    if ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::Escape)) && !is_cancelling {
        active.tracker.request_cancel();
        ctx.request_repaint();
    }

    egui::Window::new(title)
        .modal(true)
        .id(egui::Id::unique("dump-progress-dialog"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size([460.0, 190.0])
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(DUMP_ROW_W);
            ui.add_space(4.0);

            // Target header
            ui.horizontal(|ui| {
                let type_label = if active.is_live_kernel {
                    i18n::tr(K::DumpLiveKernel)
                } else {
                    match active.dump_type {
                        DumpType::Minimal => i18n::tr(K::DumpMinimal),
                        DumpType::Limited => i18n::tr(K::DumpLimited),
                        DumpType::Normal => i18n::tr(K::DumpNormal),
                        DumpType::Full => i18n::tr(K::DumpFull),
                    }
                };
                let pid_text = format!("(PID {})", current.pid);
                let batch_text =
                    (current.total > 1).then(|| format!("[{}/{}]", current.index, current.total));
                // The type tag sits in a right_to_left group, which egui
                // anchors at the row's right edge and never clamps: this row
                // has a fixed width (DUMP_ROW_W), so the tag and the two short
                // labels before it have their width reserved here and the
                // free-text process name is trimmed to what is left over.
                let small_font = egui::TextStyle::Body.resolve(ui.style());
                let tag_family = small_font.family.clone();
                let name_font = crate::theme::font_semibold_in(ui, 15.0);
                let name = ellipsize(
                    ui,
                    &current.process_name,
                    &name_font,
                    dump_name_budget(ui, type_label, &pid_text, batch_text.as_deref(), DUMP_ROW_W),
                );
                let name_label =
                    ui.label(egui::RichText::new(&name).font(name_font).color(pal.text));
                if name != current.process_name {
                    name_label.on_hover_text(&current.process_name);
                }
                ui.label(
                    egui::RichText::new(pid_text)
                        .font(small_font.clone())
                        .color(pal.text_dim),
                );
                if let Some(batch) = batch_text {
                    ui.label(
                        egui::RichText::new(batch)
                            .font(small_font)
                            .color(pal.accent),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Painted with the same font the budget measured the tag
                    // in: RichText::size alone would leave the family to the
                    // style, so a themed family could silently diverge from
                    // the measurement.
                    ui.label(
                        egui::RichText::new(type_label)
                            .font(egui::FontId::new(12.0, tag_family.clone()))
                            .color(pal.text_dim),
                    );
                });
            });

            // Path
            ui.add_space(2.0);
            let path_str = current.path.to_string_lossy();
            ui.label(
                egui::RichText::new(path_str.as_ref())
                    .size(11.5)
                    .color(pal.text_dim),
            )
            .on_hover_text(path_str.as_ref());

            ui.add_space(8.0);

            // Progress bar & metrics
            let bytes_str = tm_core::format::format_bytes_loc(bytes);
            let speed_str = if speed_mb_s >= 0.05 {
                format!(" · {:.1} MB/s", speed_mb_s)
            } else {
                String::new()
            };

            match current.total_bytes_estimate {
                Some(est) if est > 0 => {
                    let pct = (bytes as f32 / est as f32).clamp(0.0, 0.99);
                    ui.add(
                        egui::ProgressBar::new(pct)
                            .show_percentage()
                            .animate(!is_cancelling),
                    );
                    let est_str = tm_core::format::format_bytes_loc(est);
                    ui.label(
                        egui::RichText::new(format!("{} / ~{}{}", bytes_str, est_str, speed_str))
                            .size(12.0)
                            .color(pal.text_dim),
                    );
                }
                _ => {
                    ui.add(egui::ProgressBar::new(0.0).animate(!is_cancelling));
                    ui.label(
                        egui::RichText::new(format!("{}{}", bytes_str, speed_str))
                            .size(12.0)
                            .color(pal.text_dim),
                    );
                }
            }

            ui.add_space(6.0);

            // Status and elapsed time
            ui.horizontal(|ui| {
                let status_text = if is_cancelling {
                    egui::RichText::new(i18n::tr(K::DumpCancelling)).color(pal.warn_orange)
                } else if current.total > 1 {
                    egui::RichText::new(i18n::trf(
                        K::DumpBatchProgress,
                        &[&current.index.to_string(), &current.total.to_string()],
                    ))
                    .color(pal.text_dim)
                } else {
                    egui::RichText::new(i18n::tr(K::DumpCreating)).color(pal.text_dim)
                };
                ui.label(status_text);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let elapsed_secs = elapsed.as_secs();
                    ui.label(
                        egui::RichText::new(format!(
                            "{} {:02}:{:02}",
                            i18n::tr(K::DumpElapsed),
                            elapsed_secs / 60,
                            elapsed_secs % 60
                        ))
                        .size(11.5)
                        .color(pal.text_dim),
                    );
                });
            });

            ui.add_space(10.0);

            // Cancel button
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let cancel_label = if is_cancelling {
                        i18n::tr(K::DumpCancelling)
                    } else {
                        i18n::tr(K::Cancel)
                    };
                    let btn = egui::Button::new(cancel_label).min_size(egui::vec2(80.0, 24.0));
                    if ui.add_enabled(!is_cancelling, btn).clicked() {
                        active.tracker.request_cancel();
                        ctx.request_repaint();
                    }
                });
            });
        });

    if !open && !is_cancelling {
        active.tracker.request_cancel();
        ctx.request_repaint();
    }
}

pub(crate) fn process_properties_target<'a>(
    snapshot: &'a tm_core::model::Snapshot,
    identity: &crate::app::ProcessIdentity,
) -> Option<&'a ProcessEntry> {
    let process = snapshot.process(identity.pid)?;
    (!process.synthetic
        && (process.creation_identity().is_none()
            || process.creation_identity() == identity.start_epoch_s))
        .then_some(process)
}

fn process_properties_started(start_epoch_s: Option<i64>) -> String {
    let Some(epoch_s) = start_epoch_s.map(tm_core::model::epoch_timestamp_to_unix_seconds) else {
        return "—".into();
    };
    let seconds = epoch_s.rem_euclid(86_400);
    format!(
        "{} {:02}:{:02}:{:02} UTC",
        format::format_date(epoch_s),
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

fn clean_label(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

/// What the snapshot and the names seen earlier say about a parent PID.
struct KnownParent<'a> {
    /// Image name and display name.
    names: Option<(&'a str, &'a str)>,
    alive: Option<bool>,
}

/// Look up the parent of `child`. Its PID may belong to an unrelated process by
/// now, one that started after the child; the real parent has exited then, and
/// nothing known about the PID describes it.
fn known_parent<'a>(
    snapshot: &'a tm_core::Snapshot,
    history: &'a std::collections::HashMap<u32, (String, String)>,
    child: &ProcessEntry,
    pid: u32,
) -> KnownParent<'a> {
    match snapshot.process(pid) {
        Some(parent) if is_plausible_parent(parent, child) => KnownParent {
            names: Some((&parent.name, &parent.display)),
            alive: Some(true),
        },
        Some(_) => KnownParent {
            names: None,
            alive: Some(false),
        },
        None => {
            let names = history
                .get(&pid)
                .map(|(name, display)| (name.as_str(), display.as_str()));
            KnownParent {
                names,
                alive: names.map(|_| false),
            }
        }
    }
}

pub(crate) fn format_parent_process(
    parent_display: Option<&str>,
    parent_name: Option<&str>,
    parent_pid: u32,
    alive: Option<bool>,
) -> String {
    if parent_pid == 0 {
        return "—".into();
    }

    let display = clean_label(parent_display);
    let name = clean_label(parent_name);

    match (display, name) {
        (Some(disp), Some(bin)) if !disp.eq_ignore_ascii_case(bin) => {
            if alive == Some(false) {
                format!(
                    "{disp} ({bin}) ({parent_pid}) ({})",
                    i18n::tr(K::NonExistentProcess)
                )
            } else {
                format!("{disp} ({bin}) ({parent_pid})")
            }
        }
        (Some(disp), _) => {
            if alive == Some(false) {
                format!(
                    "{disp} ({parent_pid}) ({})",
                    i18n::tr(K::NonExistentProcess)
                )
            } else {
                format!("{disp} ({parent_pid})")
            }
        }
        (_, Some(bin)) => {
            if alive == Some(false) {
                format!("{bin} ({parent_pid}) ({})", i18n::tr(K::NonExistentProcess))
            } else {
                format!("{bin} ({parent_pid})")
            }
        }
        _ => {
            if alive == Some(false) {
                format!("{parent_pid} ({})", i18n::tr(K::NonExistentProcess))
            } else {
                parent_pid.to_string()
            }
        }
    }
}

fn selectable_text_context_menu(resp: &egui::Response, fallback_text: &str) {
    menu::context_menu(resp, |ui| {
        let active_sel = egui::text_selection::LabelSelectionState::active_selection(ui.ctx());
        if menu::item(ui, i18n::tr(K::Copy)).clicked() {
            if let Some(sel) = active_sel {
                ui.ctx().copy_text(sel);
            } else {
                ui.ctx().copy_text(fallback_text.to_owned());
            }
            if let Some(queue) = ui.ctx().data(|d| {
                d.get_temp::<Arc<crate::app::ToastQueue>>(egui::Id::unique("app-toast-queue"))
            }) {
                crate::app::toast_from(&queue, i18n::tr(K::Copied));
            }
            ui.close();
        }
        if menu::item(ui, i18n::tr(K::SelectAll)).clicked() {
            egui::text_selection::LabelSelectionState::select_all_in_widget(
                ui.ctx(),
                resp.layer_id,
                resp.id,
            );
            ui.close();
        }
    });
}

/// Keyboard cursor over the read-only values of a property page: ONE Tab stop
/// that Up/Down/Home/End move from value to value, where Ctrl+C copies the
/// value and the Menu key opens the Copy menu the pointer has on each of them.
#[derive(Clone, Copy, Default)]
struct ValueCursor {
    scope: Option<egui::Id>,
    row: usize,
    /// Where an arrow moved the cursor to, taken over by the next frame so two
    /// values never carry it in one.
    next_row: Option<usize>,
    /// Values drawn so far this frame.
    drawn: usize,
    /// Values the previous frame drew.
    count: usize,
    reveal: bool,
}

fn value_cursor_key() -> egui::Id {
    egui::Id::unique("tm-value-cursor")
}

/// Start a frame of copyable values. `scope` names the page: another one starts
/// at its first value.
pub(crate) fn begin_values(ctx: &egui::Context, scope: egui::Id) {
    ctx.data_mut(|data| {
        let cursor = data.get_temp_mut_or_default::<ValueCursor>(value_cursor_key());
        if cursor.scope != Some(scope) {
            *cursor = ValueCursor {
                scope: Some(scope),
                ..Default::default()
            };
        }
        cursor.count = std::mem::take(&mut cursor.drawn);
        if let Some(row) = cursor.next_row.take() {
            cursor.row = row;
        }
        if cursor.count > 0 {
            cursor.row = cursor.row.min(cursor.count - 1);
        }
    });
}

fn copy_value(ctx: &egui::Context, value: &str) {
    ctx.copy_text(value.to_owned());
    if let Some(queue) =
        ctx.data(|d| d.get_temp::<Arc<crate::app::ToastQueue>>(egui::Id::unique("app-toast-queue")))
    {
        crate::app::toast_from(&queue, i18n::tr(K::Copied));
    }
}

/// Register one painted value with the page's keyboard cursor.
pub(crate) fn keyboard_value(
    ui: &mut egui::Ui,
    response: &egui::Response,
    name: &str,
    value: &str,
) {
    let ctx = ui.ctx().clone();
    let mut state = ctx
        .data(|d| d.get_temp::<ValueCursor>(value_cursor_key()))
        .unwrap_or_default();
    let index = state.drawn;
    state.drawn += 1;
    if index == state.row {
        let cursor = ui.interact(
            response.rect,
            egui::Id::unique("tm-value-cursor-stop"),
            egui::Sense::focusable_noninteractive(),
        );
        cursor.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Unknown, true, format!("{name}: {value}"))
        });
        if std::mem::take(&mut state.reveal) {
            response.scroll_to_me(None);
        }
        let mut keyboard_open = false;
        if cursor.has_focus() {
            ctx.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    cursor.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
            let accent = theme::palette(ui).accent;
            ui.painter().rect_stroke(
                response.rect.expand(3.0),
                3.0,
                egui::Stroke::new(1.5, accent),
                egui::StrokeKind::Outside,
            );
            let last = state.count.saturating_sub(1);
            let (target, copy) = ctx.input_mut(|input| {
                let mut target = None;
                for (key, row) in [
                    (egui::Key::ArrowUp, index.saturating_sub(1)),
                    (egui::Key::ArrowDown, (index + 1).min(last)),
                    (egui::Key::Home, 0),
                    (egui::Key::End, last),
                ] {
                    if input.consume_key(egui::Modifiers::NONE, key) {
                        target = Some(row);
                    }
                }
                let copy = input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Copy));
                (target, copy)
            });
            if let Some(row) = target {
                state.next_row = Some(row);
                state.reveal = true;
                ctx.request_repaint();
            }
            // Selected text is the label selection's to copy.
            if copy && egui::text_selection::LabelSelectionState::active_selection(&ctx).is_none() {
                copy_value(&ctx, value);
            }
            keyboard_open = menu::keyboard_menu_requested(&ctx);
        }
        menu::context_menu_kb(&cursor, keyboard_open, |ui| {
            if menu::item(ui, i18n::tr(K::Copy)).clicked() {
                copy_value(ui.ctx(), value);
                ui.close();
            }
        });
    }
    ctx.data_mut(|d| d.insert_temp(value_cursor_key(), state));
}

/// Scroll the enclosing area to a control the keyboard just moved onto. Call at
/// the end of the area's content.
fn reveal_focused(ui: &egui::Ui) {
    if let Some(id) = ui.ctx().memory(|memory| memory.focused())
        && let Some(response) = ui.ctx().read_response(id)
        && response.gained_focus()
    {
        response.scroll_to_me(None);
    }
}

/// One "label: value" row of the properties grid. The returned response is the
/// value label, so a caller can explain a value the platform could not measure.
fn property_row(
    ui: &mut egui::Ui,
    label: &str,
    value: impl Into<String>,
    monospace: bool,
) -> egui::Response {
    let lbl_resp = ui.weak(format!("{label}:"));
    selectable_text_context_menu(&lbl_resp, label);
    let value = value.into();
    let text = if monospace {
        egui::RichText::new(&value).size(12.5).monospace()
    } else {
        egui::RichText::new(&value).size(13.0)
    };
    let val_resp = ui.add(egui::Label::new(text).wrap());
    selectable_text_context_menu(&val_resp, &value);
    keyboard_value(ui, &val_resp, label, &value);
    ui.end_row();
    val_resp
}

/// Attach a platform note to a property row: Linux publishes a different kind
/// of number for this field, so the row is the only place that can say so. A
/// no-op elsewhere, where the plain value is the whole truth.
fn linux_hover(resp: egui::Response, note: K) {
    if cfg!(target_os = "linux") {
        resp.on_hover_text(i18n::tr(note));
    }
}

fn option_bytes(value: Option<u64>) -> String {
    value
        .map(format::format_bytes_loc)
        .unwrap_or_else(|| "—".into())
}

/// Why this column reads "—" on a row where that column could not be measured.
///
/// Not all of them are a source that is down: the per-process CPU accountant
/// runs, it just attributed no share to this process in the sampled window.
/// `None` means the same dash would be a bug, not a limitation — the same
/// contract `value_columns::unavailable_tip` documents for the shared numeric
/// catalogue (this page's typed columns are a separate catalogue).
fn unavailable_column_tip(cid: ColumnId) -> Option<&'static str> {
    match cid {
        ColumnId::Cpu => Some(i18n::tr(K::CpuPerProcessUnavailable)),
        ColumnId::Network | ColumnId::NetworkReceive | ColumnId::NetworkSend => {
            Some(i18n::tr(K::NetPerProcessUnavailable))
        }
        ColumnId::DiskActivity => Some(i18n::tr(K::DiskPerProcessUnavailable)),
        ColumnId::GpuUtil | ColumnId::GpuEngine | ColumnId::GpuDedicated | ColumnId::GpuShared => {
            Some(i18n::tr(K::GpuPerProcessUnavailable))
        }
        _ => None,
    }
}

/// Whether this process's cell for `cid` is unknown because its source is down.
fn column_value_unknown(p: &ProcessEntry, cid: ColumnId) -> bool {
    match cid {
        ColumnId::Cpu => p.cpu_pct.is_none(),
        ColumnId::Network | ColumnId::NetworkReceive | ColumnId::NetworkSend => {
            p.net_recv_bps.is_none()
                && p.net_sent_bps.is_none()
                && process_network_rate(p).is_none()
        }
        ColumnId::DiskActivity => p.disk_active_pct.is_none(),
        ColumnId::GpuUtil | ColumnId::GpuEngine | ColumnId::GpuDedicated | ColumnId::GpuShared => {
            p.gpu_util_pct.is_none()
        }
        _ => false,
    }
}

/// Why this process's cell for `cid` needs explaining: a "—" from a source that is
/// down, or a Memory number that is the RSS fallback instead of the private
/// working set its header names. `None` where the cell is exactly what the
/// header promises.
fn cell_note(p: &ProcessEntry, cid: ColumnId) -> Option<&'static str> {
    if cid == ColumnId::Memory {
        return value_columns::mem_is_rss(p).then_some(i18n::tr(K::TipMemoryRssFallback));
    }
    unavailable_column_tip(cid).filter(|_| column_value_unknown(p, cid))
}

/// The hover tip for the cell under the pointer, if it is one that needs
/// explaining. Cells are painted, not widgets, so the row response is the only
/// handle: the pointer is tested against each column's rect, exactly like the
/// Processes page does.
fn cell_note_tip(
    ui: &egui::Ui,
    table: &tablekit::TmTable,
    rect: egui::Rect,
    visible_cols: &[ColSpec],
    p: &ProcessEntry,
) -> Option<&'static str> {
    let pointer = ui.ctx().pointer_latest_pos()?;
    visible_cols.iter().enumerate().find_map(|(pos, spec)| {
        let note = cell_note(p, spec.cid)?;
        table.col_rect(pos, rect).contains(pointer).then_some(note)
    })
}

fn option_rate(value: Option<f64>) -> String {
    value.map(format::format_rate).unwrap_or_else(|| "—".into())
}

fn option_count(value: Option<u32>) -> String {
    value.map_or_else(
        || "—".into(),
        |value| format::format_thousands(value.into()),
    )
}

fn option_count_u64(value: Option<u64>) -> String {
    value.map_or_else(|| "—".into(), format::format_thousands)
}

#[derive(Default)]
struct ProcessSecuritySummary {
    image_type: String,
    protection: String,
    critical: String,
    mitigations: String,
    #[cfg(target_os = "windows")]
    parent: Option<tm_platform::win::ProcessParentInfo>,
}

fn process_properties_body_height(available_height: f32, viewport_height: f32) -> f32 {
    // Track the USER-RESIZED window height, not the content's desired height.
    // The viewport-derived upper bound only protects the initial sizing pass
    // (where egui may report an unbounded available height); it does not impose
    // an arbitrary 680 px outer-window ceiling.
    let viewport_limit = (viewport_height - 150.0).max(180.0);
    (available_height - 48.0).clamp(180.0, viewport_limit)
}

#[cfg(target_os = "windows")]
fn protection_label(level: Option<tm_platform::win::ProcessProtectionLevel>) -> String {
    use tm_platform::win::ProcessProtectionLevel as Level;
    match level {
        Some(Level::None) => i18n::tr(K::NoneWord).to_string(),
        Some(Level::Authenticode) => "Authenticode".into(),
        Some(Level::CodeGenLight) => "CodeGen Light".into(),
        Some(Level::AntimalwareLight) => "Antimalware Light (PPL)".into(),
        Some(Level::LsaLight) => "LSA Light (PPL)".into(),
        Some(Level::WindowsLight) => "Windows Light (PPL)".into(),
        Some(Level::Windows) => "Windows".into(),
        Some(Level::WinTcbLight) => "WinTcb Light (PPL)".into(),
        Some(Level::WinTcb) => "WinTcb".into(),
        Some(Level::PplApp) => "PPL App".into(),
        Some(Level::Unknown(raw)) => format!("{} (0x{raw:08X})", i18n::tr(K::UacUnknown)),
        None => i18n::tr(K::UacUnknown).to_string(),
    }
}

#[cfg(target_os = "windows")]
fn machine_type_label(machine: Option<tm_platform::win::ProcessMachineType>) -> String {
    use tm_platform::win::ProcessMachineType as Machine;
    match machine {
        Some(Machine::X86) => "x86 (32-bit)".into(),
        Some(Machine::X64) => "AMD64 (64-bit)".into(),
        Some(Machine::Arm32) => "ARM (32-bit)".into(),
        Some(Machine::Arm64) => "ARM64 (64-bit)".into(),
        Some(Machine::Unknown(raw)) => format!("0x{raw:04X}"),
        None => i18n::tr(K::UacUnknown).to_string(),
    }
}

#[cfg(target_os = "windows")]
fn active_mitigation_summary(info: &tm_platform::win::ProcessSecurityInfo) -> String {
    let mut active = Vec::<String>::new();
    if info.dep.is_some_and(|flags| flags & 0x1 != 0) {
        active.push(if info.dep_permanent == Some(true) {
            "DEP (permanent)".into()
        } else {
            "DEP".into()
        });
    }
    if let Some(flags) = info.aslr.filter(|flags| flags & 0x7 != 0) {
        active.push(if flags & 0x4 != 0 {
            "ASLR (high entropy)".into()
        } else if flags & 0x2 != 0 {
            "ASLR (forced relocation)".into()
        } else {
            "ASLR".into()
        });
    }
    if info.dynamic_code.is_some_and(|flags| flags & 0x1 != 0) {
        active.push("Dynamic code prohibited".into());
    }
    if info.strict_handle.is_some_and(|flags| flags & 0x1 != 0) {
        active.push("Strict handle checks".into());
    }
    if info.extension_point.is_some_and(|flags| flags & 0x1 != 0) {
        active.push("Extension points disabled".into());
    }
    if let Some(flags) = info.control_flow_guard.filter(|flags| flags & 0x1 != 0) {
        active.push(if flags & 0x4 != 0 {
            "CF Guard (strict)".into()
        } else {
            "CF Guard".into()
        });
    }
    if info.system_call.is_some_and(|flags| flags & 0x1 != 0) {
        active.push("Win32k system calls disabled".into());
    }
    if let Some(flags) = info.signature {
        if flags & 0x1 != 0 {
            active.push("Microsoft-signed images only".into());
        }
        if flags & 0x2 != 0 {
            active.push("Store-signed images only".into());
        }
    }
    if info.font.is_some_and(|flags| flags & 0x1 != 0) {
        active.push("Non-system fonts disabled".into());
    }
    if let Some(flags) = info.image_load {
        if flags & 0x1 != 0 {
            active.push("Remote images blocked".into());
        }
        if flags & 0x2 != 0 {
            active.push("Low-integrity images blocked".into());
        }
        if flags & 0x4 != 0 {
            active.push("Prefer System32 images".into());
        }
    }
    if info.child_process.is_some_and(|flags| flags & 0x1 != 0) {
        active.push("Child process creation blocked".into());
    }
    if let Some(flags) = info.user_shadow_stack.filter(|flags| flags & 0x1 != 0) {
        active.push(if flags & 0x10 != 0 {
            "Stack protection (strict)".into()
        } else {
            "Stack protection".into()
        });
    }
    if info.sehop.is_some_and(|flags| flags & 0x1 != 0) {
        active.push("SEHOP".into());
    }
    if info.side_channel.is_some_and(|flags| flags & 0x1f != 0) {
        active.push("Side-channel isolation".into());
    }
    if info
        .payload_restriction
        .is_some_and(|flags| flags & 0x555 != 0)
    {
        active.push("Exploit payload restrictions".into());
    }
    if active.is_empty() {
        i18n::tr(K::NoneWord).to_string()
    } else {
        active.join("; ")
    }
}

#[cfg(target_os = "windows")]
fn process_security_summary(dialog: &ProcessPropertiesDialog) -> ProcessSecuritySummary {
    if let Some(info) = dialog.security.as_ref() {
        return ProcessSecuritySummary {
            image_type: machine_type_label(info.machine),
            protection: protection_label(info.protection),
            critical: info
                .critical
                .map(|value| i18n::tr(if value { K::Yes } else { K::No }).to_string())
                .unwrap_or_else(|| i18n::tr(K::UacUnknown).to_string()),
            mitigations: active_mitigation_summary(info),
            parent: info.parent.clone(),
        };
    }
    let pending = if dialog.security_error.is_some() {
        i18n::tr(K::SecurityUnavailable)
    } else {
        i18n::tr(K::GatheringData)
    };
    ProcessSecuritySummary {
        image_type: pending.into(),
        protection: pending.into(),
        critical: pending.into(),
        mitigations: pending.into(),
        parent: None,
    }
}

#[cfg(target_os = "linux")]
fn process_security_summary(
    dialog: &ProcessPropertiesDialog,
    process: Option<&ProcessEntry>,
) -> ProcessSecuritySummary {
    let image_type = process
        .and_then(|p| p.exe_path.as_deref())
        .and_then(tm_platform::linux::elf_machine_label)
        .or_else(|| {
            process.and_then(|p| match p.wow64 {
                Some(true) => Some("32-bit".to_string()),
                Some(false) => Some("64-bit".to_string()),
                None => None,
            })
        })
        .unwrap_or_else(|| "—".into());
    if let Some(ev) = dialog.evidence.as_ref() {
        let protection = ev
            .security_label
            .clone()
            .filter(|label| label != "unconfined")
            .unwrap_or_else(|| {
                if ev.no_new_privs == Some(true) {
                    "NoNewPrivs".into()
                } else {
                    i18n::tr(K::NoneWord).to_string()
                }
            });
        let critical = match ev.oom_score_adj {
            Some(adj) if adj <= -1000 => format!("{} (OOM {adj})", i18n::tr(K::Yes)),
            Some(_) => i18n::tr(K::No).to_string(),
            None => i18n::tr(K::UacUnknown).to_string(),
        };
        let mut mits = Vec::new();
        match ev.seccomp_mode {
            Some(1) => mits.push("Seccomp (strict)".to_string()),
            Some(2) => mits.push("Seccomp (filter)".to_string()),
            _ => {}
        }
        if ev.no_new_privs == Some(true) {
            mits.push("NoNewPrivs".to_string());
        }
        if ev.dumpable == Some(false) {
            mits.push("Non-dumpable".to_string());
        }
        if let Some(label) = ev
            .security_label
            .as_deref()
            .filter(|l| !l.is_empty() && *l != "unconfined")
        {
            mits.push(format!("LSM ({label})"));
        }
        let mitigations = if mits.is_empty() {
            i18n::tr(K::NoneWord).to_string()
        } else {
            mits.join("; ")
        };
        return ProcessSecuritySummary {
            image_type,
            protection,
            critical,
            mitigations,
        };
    }
    let pending = if dialog.evidence_error.is_some() {
        i18n::tr(K::SecurityUnavailable)
    } else {
        i18n::tr(K::GatheringData)
    };
    ProcessSecuritySummary {
        image_type,
        protection: pending.into(),
        critical: pending.into(),
        mitigations: pending.into(),
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn process_security_summary(_dialog: &ProcessPropertiesDialog) -> ProcessSecuritySummary {
    ProcessSecuritySummary {
        image_type: "—".into(),
        protection: "—".into(),
        critical: "—".into(),
        mitigations: "—".into(),
    }
}

#[cfg(target_os = "linux")]
fn process_properties_security_linux(
    ui: &mut egui::Ui,
    ev: Option<&tm_platform::linux_core_service::ProcessEvidence>,
    error: Option<&str>,
    process: &ProcessEntry,
) {
    let Some(ev) = ev else {
        ui.add_space(8.0);
        if let Some(error) = error {
            ui.label(
                egui::RichText::new(i18n::tr(K::SecurityUnavailable))
                    .font(crate::theme::font_semibold_in(ui, 13.0)),
            );
            ui.weak(error);
        } else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(i18n::tr(K::GatheringData));
            });
        }
        return;
    };

    let image_type = process
        .exe_path
        .as_deref()
        .and_then(tm_platform::linux::elf_machine_label)
        .unwrap_or_else(|| "—".into());
    let uid_euid = match (ev.uid, ev.euid) {
        (Some(u), Some(e)) if u == e => format!("{u}"),
        (Some(u), Some(e)) => format!("{u} / {e}"),
        _ => "—".into(),
    };
    let gid_egid = match (ev.gid, ev.egid) {
        (Some(g), Some(e)) if g == e => format!("{g}"),
        (Some(g), Some(e)) => format!("{g} / {e}"),
        _ => "—".into(),
    };
    let dumpable = match ev.dumpable {
        Some(true) => i18n::tr(K::Yes).to_string(),
        Some(false) => i18n::tr(K::No).to_string(),
        None => i18n::tr(K::UacUnknown).to_string(),
    };
    let oom = match (ev.oom_score, ev.oom_score_adj) {
        (Some(score), Some(adj)) => format!("{score} / {adj}"),
        (Some(score), None) => format!("{score} / —"),
        (None, Some(adj)) => format!("— / {adj}"),
        (None, None) => "—".into(),
    };
    let seccomp = match ev.seccomp_mode {
        Some(0) => i18n::tr(K::DisabledWord).to_string(),
        Some(1) => "Strict (1)".into(),
        Some(2) => "Filter (2)".into(),
        Some(other) => format!("{other}"),
        None => i18n::tr(K::UacUnknown).to_string(),
    };
    let no_new_privs = match ev.no_new_privs {
        Some(true) => i18n::tr(K::Yes).to_string(),
        Some(false) => i18n::tr(K::No).to_string(),
        None => i18n::tr(K::UacUnknown).to_string(),
    };

    ui.label(
        egui::RichText::new(i18n::tr(K::SecCredentials))
            .font(crate::theme::font_semibold_in(ui, 13.0)),
    );
    ui.add_space(4.0);
    egui::Grid::new("process-properties-security-linux-creds")
        .num_columns(2)
        .min_col_width(220.0)
        .spacing([18.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            property_row(ui, i18n::tr(K::PropImageType), image_type, false);
            property_row(ui, i18n::tr(K::SecUidEuid), uid_euid, false);
            property_row(ui, i18n::tr(K::SecGidEgid), gid_egid, false);
            property_row(ui, i18n::tr(K::SecDumpable), dumpable, false);
            property_row(ui, i18n::tr(K::SecOomScore), oom, false);
        });

    ui.add_space(12.0);
    ui.label(
        egui::RichText::new(i18n::tr(K::SecSandboxing))
            .font(crate::theme::font_semibold_in(ui, 13.0)),
    );
    ui.add_space(4.0);
    egui::Grid::new("process-properties-security-linux-sandbox")
        .num_columns(2)
        .min_col_width(220.0)
        .spacing([18.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            property_row(
                ui,
                i18n::tr(K::SecSecurityLabel),
                ev.security_label.clone().unwrap_or_else(|| "—".into()),
                true,
            );
            property_row(ui, i18n::tr(K::SecSeccomp), seccomp, false);
            property_row(ui, i18n::tr(K::SecNoNewPrivs), no_new_privs, false);
            property_row(
                ui,
                i18n::tr(K::SecCgroup),
                ev.cgroup.clone().unwrap_or_else(|| "—".into()),
                true,
            );
            property_row(
                ui,
                i18n::tr(K::SecCwd),
                ev.cwd.clone().unwrap_or_else(|| "—".into()),
                true,
            );
            property_row(
                ui,
                i18n::tr(K::SecRootDir),
                ev.root.clone().unwrap_or_else(|| "—".into()),
                true,
            );
        });

    ui.add_space(12.0);
    ui.label(
        egui::RichText::new(i18n::tr(K::SecCapabilities))
            .font(crate::theme::font_semibold_in(ui, 13.0)),
    );
    ui.add_space(4.0);
    let cap_str = |mask: Option<u64>| {
        mask.map(tm_platform::linux_core_service::decode_linux_capabilities)
            .unwrap_or_else(|| "—".into())
    };
    egui::Grid::new("process-properties-security-linux-caps")
        .num_columns(2)
        .min_col_width(220.0)
        .spacing([18.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            property_row(
                ui,
                i18n::tr(K::SecCapEffective),
                cap_str(ev.capability_effective),
                true,
            );
            property_row(
                ui,
                i18n::tr(K::SecCapPermitted),
                cap_str(ev.capability_permitted),
                true,
            );
            property_row(
                ui,
                i18n::tr(K::SecCapBounding),
                cap_str(ev.capability_bounding),
                true,
            );
        });

    if !ev.namespaces.is_empty() {
        ui.add_space(12.0);
        ui.label(
            egui::RichText::new(i18n::tr(K::SecNamespaces))
                .font(crate::theme::font_semibold_in(ui, 13.0)),
        );
        ui.add_space(4.0);
        egui::Grid::new("process-properties-security-linux-ns")
            .num_columns(2)
            .min_col_width(220.0)
            .spacing([18.0, 5.0])
            .striped(true)
            .show(ui, |ui| {
                for ns in &ev.namespaces {
                    property_row(ui, &ns.kind, ns.inode.to_string(), false);
                }
            });
    }

    if !ev.limits.is_empty() {
        ui.add_space(12.0);
        ui.label(
            egui::RichText::new(i18n::tr(K::SecResourceLimits))
                .font(crate::theme::font_semibold_in(ui, 13.0)),
        );
        ui.add_space(4.0);
        let fmt_lim = |v: u64| {
            if v == u64::MAX {
                i18n::tr(K::SecUnlimited).to_string()
            } else {
                format::format_thousands(v)
            }
        };
        egui::Grid::new("process-properties-security-linux-limits")
            .num_columns(2)
            .min_col_width(220.0)
            .spacing([18.0, 5.0])
            .striped(true)
            .show(ui, |ui| {
                for lim in &ev.limits {
                    property_row(
                        ui,
                        &lim.name,
                        format!("{} / {}", fmt_lim(lim.soft), fmt_lim(lim.hard)),
                        false,
                    );
                }
            });
    }
}

#[cfg(target_os = "windows")]
fn security_state(flags: Option<u32>, mask: u32) -> String {
    match flags {
        Some(value) if value & mask != 0 => i18n::tr(K::EnabledWord).to_string(),
        Some(_) => i18n::tr(K::DisabledWord).to_string(),
        None => i18n::tr(K::UacUnknown).to_string(),
    }
}

#[cfg(target_os = "windows")]
fn process_properties_security(
    ui: &mut egui::Ui,
    info: Option<&tm_platform::win::ProcessSecurityInfo>,
    error: Option<&str>,
) {
    let Some(info) = info else {
        ui.add_space(8.0);
        if let Some(error) = error {
            ui.label(
                egui::RichText::new(i18n::tr(K::SecurityUnavailable))
                    .font(crate::theme::font_semibold_in(ui, 13.0)),
            );
            ui.weak(error);
        } else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(i18n::tr(K::GatheringData));
            });
        }
        return;
    };

    egui::Grid::new("process-properties-security-core")
        .num_columns(2)
        .min_col_width(190.0)
        .spacing([18.0, 7.0])
        .striped(true)
        .show(ui, |ui| {
            property_row(
                ui,
                i18n::tr(K::PropImageType),
                machine_type_label(info.machine),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropProtection),
                protection_label(info.protection),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropCriticalProcess),
                info.critical
                    .map(|value| i18n::tr(if value { K::Yes } else { K::No }).to_string())
                    .unwrap_or_else(|| i18n::tr(K::UacUnknown).to_string()),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropMitigationPolicies),
                active_mitigation_summary(info),
                false,
            );
        });

    ui.add_space(12.0);
    ui.label(
        egui::RichText::new(i18n::tr(K::PropMitigationPolicies))
            .font(crate::theme::font_semibold_in(ui, 13.0)),
    );
    ui.add_space(4.0);
    egui::Grid::new("process-properties-security-policies")
        .num_columns(2)
        .min_col_width(250.0)
        .spacing([18.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            let dep = match info.dep {
                Some(flags) if flags & 0x1 != 0 && info.dep_permanent == Some(true) => {
                    format!("{} ({})", i18n::tr(K::EnabledWord), i18n::tr(K::Permanent))
                }
                _ => security_state(info.dep, 0x1),
            };
            property_row(ui, i18n::tr(K::MitDep), dep, false);
            property_row(
                ui,
                i18n::tr(K::MitAslrBottomUp),
                security_state(info.aslr, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitAslrForceRelocate),
                security_state(info.aslr, 0x2),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitAslrHighEntropy),
                security_state(info.aslr, 0x4),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitDynamicCode),
                security_state(info.dynamic_code, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitStrictHandles),
                security_state(info.strict_handle, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitExtensionPoints),
                security_state(info.extension_point, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitCfg),
                security_state(info.control_flow_guard, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitCfgStrict),
                security_state(info.control_flow_guard, 0x4),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitWin32k),
                security_state(info.system_call, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitMicrosoftSigned),
                security_state(info.signature, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitStoreSigned),
                security_state(info.signature, 0x2),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitFonts),
                security_state(info.font, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitRemoteImages),
                security_state(info.image_load, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitLowLabelImages),
                security_state(info.image_load, 0x2),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitPreferSystem32),
                security_state(info.image_load, 0x4),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitChildProcesses),
                security_state(info.child_process, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitCetShadowStack),
                security_state(info.user_shadow_stack, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitCetStrict),
                security_state(info.user_shadow_stack, 0x10),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitSehop),
                security_state(info.sehop, 0x1),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitSideChannel),
                security_state(info.side_channel, 0x1f),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::MitPayload),
                security_state(info.payload_restriction, 0x555),
                false,
            );
        });
}

fn process_properties_general(
    ui: &mut egui::Ui,
    snapshot: &tm_core::model::Snapshot,
    process: &ProcessEntry,
    security: &ProcessSecuritySummary,
    process_history: &std::collections::HashMap<u32, (String, String)>,
) {
    let proc_name = if !process.name.is_empty() {
        process.name.as_str()
    } else {
        process.shown_name()
    };
    let head_resp = ui.heading(proc_name);
    selectable_text_context_menu(&head_resp, proc_name);
    keyboard_value(ui, &head_resp, i18n::tr(K::ColName), proc_name);
    if let Some(description) = process
        .description
        .as_deref()
        .filter(|value| !value.trim().is_empty() && *value != proc_name)
    {
        let desc_resp = ui.label(egui::RichText::new(description).size(13.0));
        selectable_text_context_menu(&desc_resp, description);
        keyboard_value(ui, &desc_resp, i18n::tr(K::ColDescription), description);
    }
    if let Some(company) = process
        .company
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let comp_resp = ui.weak(company);
        selectable_text_context_menu(&comp_resp, company);
        keyboard_value(ui, &comp_resp, i18n::tr(K::ColPublisher), company);
    }
    ui.add_space(10.0);

    let path = process
        .exe_path
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "—".into());
    let parent = {
        #[cfg(target_os = "windows")]
        let from_security = security.parent.as_ref().map(|info| {
            let known = known_parent(snapshot, process_history, process, info.pid);
            let display = info
                .display
                .as_deref()
                .or_else(|| known.names.map(|(_, display)| display));
            let name = info
                .name
                .as_deref()
                .or_else(|| known.names.map(|(name, _)| name));
            format_parent_process(display, name, info.pid, Some(info.alive))
        });
        #[cfg(not(target_os = "windows"))]
        let from_security: Option<String> = None;

        if let Some(formatted) = from_security {
            formatted
        } else if let Some(pid) = process.ppid {
            let known = known_parent(snapshot, process_history, process, pid);
            format_parent_process(
                known.names.map(|(_, display)| display),
                known.names.map(|(name, _)| name),
                pid,
                known.alive,
            )
        } else {
            "—".into()
        }
    };
    let status = match process.status {
        ProcStatus::Running => i18n::tr(K::StRunning),
        ProcStatus::Suspended => i18n::tr(K::StSuspended),
        ProcStatus::NotResponding => i18n::tr(K::StNotResponding),
    };
    let platform = match process.wow64 {
        Some(true) => i18n::tr(K::Bit32),
        Some(false) => i18n::tr(K::Bit64),
        None => "—",
    };
    let elevated = match process.elevated {
        Some(true) => i18n::tr(K::Yes),
        Some(false) => i18n::tr(K::No),
        None => i18n::tr(K::UacUnknown),
    };
    let uac = match process.uac_virtualization {
        Some(UacVirtualization::Enabled) => i18n::tr(K::EnabledWord),
        Some(UacVirtualization::Disabled) => i18n::tr(K::DisabledWord),
        Some(UacVirtualization::NotAllowed) => i18n::tr(K::NotAllowed),
        _ => i18n::tr(K::UacUnknown),
    };
    let efficiency = match process.power_throttled {
        Some(true) => i18n::tr(K::Yes),
        Some(false) => i18n::tr(K::No),
        None => i18n::tr(K::UacUnknown),
    };

    egui::Grid::new(("process-properties-general", process.pid))
        .num_columns(2)
        .min_col_width(155.0)
        .spacing([18.0, 7.0])
        .striped(true)
        .show(ui, |ui| {
            property_row(ui, i18n::tr(K::ColPath), path, true);
            property_row(
                ui,
                i18n::tr(K::PropCommandLine),
                process.command_line.clone().unwrap_or_else(|| "—".into()),
                true,
            );
            property_row(ui, i18n::tr(K::ColPid), process.pid.to_string(), false);
            property_row(ui, i18n::tr(K::PropParentProcess), parent, false);
            property_row(
                ui,
                i18n::tr(K::ColUsername),
                process.user.clone().unwrap_or_else(|| "—".into()),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropUserSid),
                process.user_sid.clone().unwrap_or_else(|| "—".into()),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::ColSessionId),
                process
                    .session_id
                    .map_or_else(|| "—".into(), |value| value.to_string()),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropStarted),
                process_properties_started(process.start_epoch_s),
                false,
            );
            property_row(ui, i18n::tr(K::ColStatus), status, false);
            property_row(ui, i18n::tr(K::ColPlatform), platform, false);
            property_row(
                ui,
                i18n::tr(K::PropImageType),
                security.image_type.clone(),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropProtection),
                security.protection.clone(),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropCriticalProcess),
                security.critical.clone(),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropMitigationPolicies),
                security.mitigations.clone(),
                false,
            );
            property_row(ui, i18n::tr(K::ColElevated), elevated, false);
            property_row(ui, i18n::tr(K::ColUac), uac, false);
            property_row(
                ui,
                i18n::tr(K::Priority),
                priority_label(process.priority),
                false,
            );
            property_row(ui, i18n::tr(K::EfficiencyMode), efficiency, false);
            property_row(
                ui,
                i18n::tr(K::PropService),
                process.service_name.clone().unwrap_or_else(|| "—".into()),
                false,
            );
        });
}

fn process_properties_statistics(ui: &mut egui::Ui, process: &ProcessEntry) {
    egui::Grid::new(("process-properties-statistics", process.pid))
        .num_columns(2)
        .min_col_width(190.0)
        .spacing([18.0, 7.0])
        .striped(true)
        .show(ui, |ui| {
            property_row(
                ui,
                i18n::tr(K::ColCpu),
                process
                    .cpu_pct
                    .map(format::format_pct_cell)
                    .unwrap_or_else(|| "—".into()),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::ColCpuTime),
                process
                    .cpu_time_s
                    .map(format::format_cpu_time)
                    .unwrap_or_else(|| "—".into()),
                false,
            );
            if cfg!(any(target_os = "windows", target_os = "linux"))
                || process.private_working_set_bytes.is_some()
            {
                property_row(
                    ui,
                    i18n::tr(K::PropPrivateWorkingSet),
                    option_bytes(process.private_working_set_bytes),
                    false,
                );
            }
            if let Some(ws) = process.working_set_bytes {
                property_row(
                    ui,
                    i18n::tr(K::PropWorkingSet),
                    format::format_bytes_loc(ws),
                    false,
                );
            }
            if let Some(shared_ws) = process.shared_working_set_bytes() {
                property_row(
                    ui,
                    i18n::tr(K::PropSharedWorkingSet),
                    format::format_bytes_loc(shared_ws),
                    false,
                );
            }
            property_row(
                ui,
                i18n::tr(K::PropPeakWorkingSet),
                option_bytes(process.peak_mem_bytes),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropCommitSize),
                option_bytes(process.commit_bytes),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::StatThreads),
                option_count(process.threads),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::StatHandles),
                option_count(process.handles),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::ColPageFaults),
                option_count(process.page_faults_per_s),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropDiskRead),
                format::format_rate(process.disk_read_bps),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropDiskWrite),
                format::format_rate(process.disk_write_bps),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropIoReadTotal),
                format::format_bytes_loc(process.disk_read_total),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropIoWriteTotal),
                format::format_bytes_loc(process.disk_write_total),
                false,
            );
            // No kernel counts per-process control operations or the bytes
            // they move on Linux or macOS, so an unknown value says why
            // instead of reading as a bug.
            let other_bytes_row = property_row(
                ui,
                i18n::tr(K::PropIoOtherBytes),
                option_bytes(process.io_other_total),
                false,
            );
            if process.io_other_total.is_none() {
                other_bytes_row.on_hover_text(i18n::tr(K::PropIoOtherUnavailable));
            }
            let other_ops_row = property_row(
                ui,
                i18n::tr(K::PropIoOther),
                option_count_u64(process.io_other_ops),
                false,
            );
            if process.io_other_ops.is_none() {
                other_ops_row.on_hover_text(i18n::tr(K::PropIoOtherUnavailable));
            }
            // What the process actually costs the DISKS, next to the byte
            // counters above that count cache hits too.
            let disk_activity_row = property_row(
                ui,
                i18n::tr(K::ColDiskActivity),
                process
                    .disk_active_pct
                    .map(format::format_pct_cell)
                    .unwrap_or_else(|| "\u{2014}".into()),
                false,
            );
            // Linux derives this share from block bytes instead of measuring
            // service time; the row says which kind of number it holds.
            linux_hover(disk_activity_row, K::TipDiskActiveLinuxEstimate);
            property_row(
                ui,
                i18n::tr(K::ColIoOps),
                opt_per_second(process.io_ops_per_s),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::ColHardFaults),
                opt_per_second(process.hard_faults_per_s),
                false,
            );
            // The Linux accountant reads TCP socket counters only, so both the
            // rates and the totals below it are TCP-only measurements.
            let net_recv_row = property_row(
                ui,
                i18n::tr(K::PropNetworkReceive),
                option_rate(process.net_recv_bps),
                false,
            );
            linux_hover(net_recv_row, K::TipNetLinuxTcpOnly);
            let net_send_row = property_row(
                ui,
                i18n::tr(K::PropNetworkSend),
                option_rate(process.net_sent_bps),
                false,
            );
            linux_hover(net_send_row, K::TipNetLinuxTcpOnly);
            let net_recv_total_row = property_row(
                ui,
                i18n::tr(K::PropNetworkReceivedTotal),
                option_bytes(process.net_recv_total),
                false,
            );
            linux_hover(net_recv_total_row, K::TipNetLinuxTcpOnly);
            let net_sent_total_row = property_row(
                ui,
                i18n::tr(K::PropNetworkSentTotal),
                option_bytes(process.net_sent_total),
                false,
            );
            linux_hover(net_sent_total_row, K::TipNetLinuxTcpOnly);
            property_row(
                ui,
                i18n::tr(K::ColGpu),
                process
                    .gpu_util_pct
                    .map(format::format_pct_cell)
                    .unwrap_or_else(|| "—".into()),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropGpuDedicated),
                option_bytes(process.gpu_dedicated_bytes),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::PropGpuShared),
                option_bytes(process.gpu_shared_bytes),
                false,
            );
            property_row(
                ui,
                i18n::tr(K::ColGpuEngine),
                process
                    .gpu_engine_label
                    .clone()
                    .unwrap_or_else(|| "—".into()),
                false,
            );
        });
}

pub fn process_properties_dialog(app: &mut TaskManApp, ctx: &egui::Context) {
    let Some(mut dialog) = app.proc_props.take() else {
        return;
    };
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("app-toast-queue"),
            app.shared.toasts.clone(),
        );
    });
    // F5 refreshes the page on screen: the dialog's counterpart of the main
    // window's "Refresh now", and the only refresh while updates are paused.
    // Handled first so this frame's queries already see the request. The
    // unload confirmation owns the keyboard while it is up.
    if !dialog.modules.confirming()
        && ctx.input_mut(|input| input.consume_key(Default::default(), egui::Key::F5))
    {
        // A fresh sample for General/Statistics, whatever the page.
        app.refresh_all();
        match dialog.tab {
            ProcessPropertiesTab::Threads | ProcessPropertiesTab::Modules => {
                dialog.threads.request_refresh();
                dialog.modules.request_refresh();
            }
            ProcessPropertiesTab::Network => dialog.network.request_refresh(),
            ProcessPropertiesTab::Services => dialog.services.request_refresh(),
            ProcessPropertiesTab::Io => dialog.io.request_refresh(),
            ProcessPropertiesTab::Influences => dialog.influences.request_refresh(),
            ProcessPropertiesTab::Security => {
                #[cfg(target_os = "windows")]
                {
                    dialog.security = None;
                    dialog.security_error = None;
                    dialog.security_started = false;
                }
                #[cfg(target_os = "linux")]
                {
                    dialog.evidence = None;
                    dialog.evidence_error = None;
                    dialog.evidence_started = false;
                }
            }
            _ => {}
        }
    }
    #[cfg(target_os = "linux")]
    {
        if dialog.evidence.is_none()
            && dialog.evidence_error.is_none()
            && let Some(result) = tm_core::sync::lock(&dialog.evidence_load_result).take()
        {
            match result {
                Ok(ev) => dialog.evidence = Some(ev),
                Err(error) => dialog.evidence_error = Some(error),
            }
        }
        if !dialog.evidence_started && dialog.evidence.is_none() && dialog.evidence_error.is_none()
        {
            dialog.evidence_started = true;
            let result = dialog.evidence_load_result.clone();
            let identity = dialog.identity.clone();
            let actions = app.actions.clone();
            let job = move || {
                let value = actions
                    .process_evidence_checked(identity.pid, identity.start_epoch_s)
                    .map_err(|error| error.to_string());
                *tm_core::sync::lock(&result) = Some(value);
            };
            let wake = {
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            };
            match &app.shared.executor {
                Some(executor) => {
                    if !executor.run_quiet(wake, job) {
                        dialog.evidence_error = Some(i18n::tr(K::ActionQueueFull).to_string());
                    }
                }
                None => {
                    drop(job);
                    dialog.evidence_error = Some(i18n::tr(K::ActionFailed).to_string());
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if dialog.security.is_none()
            && dialog.security_error.is_none()
            && let Some(result) = tm_core::sync::lock(&dialog.security_load_result).take()
        {
            match result {
                Ok(info) => dialog.security = Some(info),
                Err(error) => dialog.security_error = Some(error),
            }
        }
        if !dialog.security_started && dialog.security.is_none() && dialog.security_error.is_none()
        {
            dialog.security_started = true;
            let result = dialog.security_load_result.clone();
            let identity = dialog.identity.clone();
            let actions = app.actions.clone();
            let job = move || {
                let value = actions
                    .process_security_info_checked(identity.pid, identity.start_epoch_s)
                    .map_err(|error| error.to_string());
                *tm_core::sync::lock(&result) = Some(value);
            };
            let wake = {
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            };
            match &app.shared.executor {
                Some(executor) => {
                    if !executor.run_quiet(wake, job) {
                        dialog.security_error = Some(i18n::tr(K::ActionQueueFull).to_string());
                    }
                }
                None => {
                    drop(job);
                    dialog.security_error = Some(i18n::tr(K::ActionFailed).to_string());
                }
            }
        }
    }
    // Only the page on screen queries. The Modules page judges dormancy from
    // the thread list, and the Threads page names start addresses from the
    // module list, so those two pages keep both current.
    let identity = dialog.identity.clone();
    match dialog.tab {
        ProcessPropertiesTab::Threads | ProcessPropertiesTab::Modules => {
            crate::tabs::threads::tick(&mut dialog.threads, app, ctx, &identity);
            crate::tabs::modules::tick(
                app,
                &mut dialog.modules,
                dialog.tab == ProcessPropertiesTab::Modules,
                ctx,
            );
        }
        ProcessPropertiesTab::Network => {
            crate::tabs::connections::tick(&mut dialog.network, app, ctx, &identity)
        }
        ProcessPropertiesTab::Services => {
            crate::tabs::hosted_services::tick(&mut dialog.services, app, ctx, &identity)
        }
        ProcessPropertiesTab::Influences => {
            crate::tabs::influences::tick(&mut dialog.influences, app, ctx, &identity)
        }
        _ => {}
    }
    dialog
        .io
        .tick(app, ctx, &identity, dialog.tab == ProcessPropertiesTab::Io);
    let pal = theme::palette_ctx(ctx);
    let snapshot = app.latest_snapshot();
    let process = snapshot
        .as_deref()
        .and_then(|snapshot| process_properties_target(snapshot, &dialog.identity))
        .cloned();
    let title = process.as_ref().map_or_else(
        || {
            format!(
                "PID {} — {}",
                dialog.identity.pid,
                i18n::tr(K::ProcessProperties)
            )
        },
        |process| {
            let proc_name = if !process.name.is_empty() {
                process.name.as_str()
            } else {
                process.shown_name()
            };
            format!(
                "{} ({}) — {}",
                proc_name,
                process.pid,
                i18n::tr(K::ProcessProperties)
            )
        },
    );
    let mut open = true;
    let mut close_clicked = false;
    let mut service_jump = None;
    let mut influence_jump: Option<crate::tabs::influences::Jump> = None;
    let was_confirming = dialog.modules.confirming();
    // A tab-through dialog (same contract as the settings dialog): Tab is NOT
    // consumed, so the tab strip, the footer buttons and the Close button are
    // reached with egui's own focus traversal. Esc closes as before; Enter
    // closes only while nothing activatable holds focus — egui turns Enter
    // into a click for whatever holds focus, and closing a properties
    // inspector out from under a focused button is a surprise. The arrows are
    // consumed so they cannot walk the table behind the dialog.
    let restore_id = egui::Id::unique("process-properties-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        // Remember what held focus before the dialog took over, so closing
        // can hand it back.
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }
    // While the module-unload confirmation is up it owns Escape and Enter;
    // consuming them here would close this dialog behind it instead.
    let close_now = !dialog.modules.confirming() && {
        let keys = crate::app_ui::consume_dialog_keys_tab_through(ctx, false);
        keys.escape || keys.enter
    };
    let capabilities = app.actions.capabilities();

    egui::Window::new(title)
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([PROPERTIES_DEFAULT_WIDTH, 600.0])
        .min_size([680.0, 420.0])
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let mut general_tab: Option<egui::Response> = None;
            let pages = [
                (ProcessPropertiesTab::General, K::General, true),
                (ProcessPropertiesTab::Statistics, K::Statistics, true),
                (
                    ProcessPropertiesTab::Threads,
                    K::Threads,
                    capabilities.process_threads,
                ),
                (
                    ProcessPropertiesTab::Modules,
                    K::Modules,
                    capabilities.process_modules,
                ),
                (
                    ProcessPropertiesTab::Network,
                    K::ColNetwork,
                    capabilities.process_connections,
                ),
                (
                    ProcessPropertiesTab::Services,
                    K::TabServices,
                    capabilities.services_list,
                ),
                (ProcessPropertiesTab::Io, K::TabIo, true),
                (
                    ProcessPropertiesTab::Security,
                    K::Security,
                    cfg!(any(target_os = "windows", target_os = "linux")),
                ),
                (
                    ProcessPropertiesTab::Influences,
                    K::TabInfluences,
                    cfg!(target_os = "windows"),
                ),
            ];
            ui.horizontal_wrapped(|ui| {
                for (page, key, available) in pages {
                    if !available {
                        continue;
                    }
                    let label = ui.selectable_label(dialog.tab == page, i18n::tr(key));
                    if label.clicked() {
                        dialog.tab = page;
                    }
                    if page == ProcessPropertiesTab::General {
                        general_tab = Some(label);
                    }
                }
            });
            // The dialog opens on the General tab, focused: requested once on
            // the opening frame (an egui Window runs its content once per
            // frame — there is no separate sizing pass to wait out), from
            // where egui's own Tab traversal takes over.
            if first_frame && let Some(general) = general_tab.as_ref().filter(|r| r.enabled()) {
                general.request_focus();
            }
            ui.separator();

            let Some(process) = process.as_ref() else {
                ui.add_space(10.0);
                ui.label(i18n::tr(K::ProcessExited));
                ui.add_space(10.0);
                if ui.button(i18n::tr(K::Close)).clicked() {
                    close_clicked = true;
                }
                return;
            };
            let Some(snapshot) = snapshot.as_deref() else {
                return;
            };

            // Give the content a bounded viewport. The previous non-shrinking
            // ScrollArea fed its own ever-larger desired height back into the
            // resizable Window on every frame, so the dialog grew until it hit
            // the monitor edge. The viewport cap is independent of content;
            // overflow belongs to the scroll bar, not to the outer window.
            let body_height =
                process_properties_body_height(ui.available_height(), ctx.content_rect().height());
            #[cfg(target_os = "linux")]
            let security = process_security_summary(&dialog, Some(process));
            #[cfg(not(target_os = "linux"))]
            let security = process_security_summary(&dialog);
            match dialog.tab {
                // The list pages bring their own virtualized scrolling; they
                // get a fixed-height region instead of a scroll area, sized
                // from the same window-driven height so the dialog cannot
                // grow with its content.
                ProcessPropertiesTab::Threads
                | ProcessPropertiesTab::Modules
                | ProcessPropertiesTab::Network
                | ProcessPropertiesTab::Services => {
                    let size = egui::vec2(ui.available_width(), body_height);
                    ui.allocate_ui_with_layout(
                        size,
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_min_size(size);
                            match dialog.tab {
                                ProcessPropertiesTab::Threads => {
                                    let modules = dialog.modules.modules();
                                    crate::tabs::threads::show(
                                        app,
                                        ui,
                                        &mut dialog.threads,
                                        modules.as_deref(),
                                        &pal,
                                    );
                                }
                                ProcessPropertiesTab::Modules => crate::tabs::modules::show(
                                    app,
                                    ui,
                                    &mut dialog.modules,
                                    dialog.threads.evidence(),
                                    &pal,
                                ),
                                ProcessPropertiesTab::Network => crate::tabs::connections::show(
                                    app,
                                    ui,
                                    &mut dialog.network,
                                    process,
                                    &pal,
                                ),
                                _ => {
                                    service_jump = crate::tabs::hosted_services::show(
                                        app,
                                        ui,
                                        &mut dialog.services,
                                        &pal,
                                    )
                                }
                            }
                        },
                    );
                }
                ProcessPropertiesTab::Io => {
                    let size = egui::vec2(ui.available_width(), body_height);
                    ui.allocate_ui_with_layout(
                        size,
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_min_size(size);
                            egui::ScrollArea::both()
                                .max_height(body_height)
                                .max_width(size.x)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    crate::tabs::process_io::show(
                                        app,
                                        ui,
                                        &mut dialog.io,
                                        process,
                                        &pal,
                                    );
                                    reveal_focused(ui);
                                });
                        },
                    );
                }
                _ => {
                    let body_width = ui.available_width();
                    egui::ScrollArea::vertical()
                        .max_height(body_height)
                        .max_width(body_width)
                        // Its content comes and goes with the results.
                        .auto_shrink([false, dialog.tab != ProcessPropertiesTab::Influences])
                        .show(ui, |ui| {
                            begin_values(ctx, egui::Id::unique(("properties", dialog.tab as u8)));
                            match dialog.tab {
                                ProcessPropertiesTab::Statistics => {
                                    process_properties_statistics(ui, process)
                                }
                                ProcessPropertiesTab::Security => {
                                    #[cfg(target_os = "windows")]
                                    process_properties_security(
                                        ui,
                                        dialog.security.as_ref(),
                                        dialog.security_error.as_deref(),
                                    );
                                    #[cfg(target_os = "linux")]
                                    process_properties_security_linux(
                                        ui,
                                        dialog.evidence.as_ref(),
                                        dialog.evidence_error.as_deref(),
                                        process,
                                    );
                                    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
                                    ui.label("—");
                                }
                                ProcessPropertiesTab::Influences => {
                                    influence_jump = crate::tabs::influences::show(
                                        app,
                                        ui,
                                        &mut dialog.influences,
                                        &pal,
                                    );
                                }
                                _ => process_properties_general(
                                    ui,
                                    snapshot,
                                    process,
                                    &security,
                                    &app.process_history_cache,
                                ),
                            }
                            reveal_focused(ui);
                        });
                }
            }

            ui.separator();
            // See the tree's context menu: pseudo-process paths are bare
            // kernel names, so they must not enable file actions.
            let path = crate::icon_cache::row_icon_key(process.exe_path.as_deref());
            ui.horizontal(|ui| {
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                if ui
                    .add_enabled(
                        path.is_some(),
                        egui::Button::new(i18n::tr(K::FileProperties)),
                    )
                    .clicked()
                    && let Some(path) = path.as_deref()
                {
                    let actions = app.actions.clone();
                    let path = path.to_owned();
                    app.run_shell_action(ui.ctx(), move || actions.open_properties(&path));
                }
                if ui
                    .add_enabled(
                        path.is_some(),
                        egui::Button::new(i18n::tr(K::OpenFileLocation)),
                    )
                    .clicked()
                    && let Some(path) = path.as_deref()
                {
                    let actions = app.actions.clone();
                    let path = path.to_owned();
                    app.run_shell_action(ui.ctx(), move || actions.open_file_location(&path));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(i18n::tr(K::Close)).clicked() {
                        close_clicked = true;
                    }
                });
            });
        });

    // Drawn after the dialog so it sits on top of it.
    if dialog.modules.confirming() {
        if !was_confirming {
            crate::app_ui::discard_opening_key_press(ctx);
        }
        crate::tabs::modules::unload_confirmation(app, ctx, &mut dialog.modules, &pal);
    }
    if let Some(name) = service_jump.as_ref() {
        *tm_core::sync::lock(&app.svc_jump) = Some(name.clone());
        app.tab = crate::app::Tab::Services;
    }

    let mut next_process = None;
    match influence_jump {
        #[cfg(target_os = "windows")]
        Some(crate::tabs::influences::Jump::Module(base)) => {
            dialog.modules.reveal(base);
            dialog.tab = ProcessPropertiesTab::Modules;
        }
        #[cfg(target_os = "windows")]
        Some(crate::tabs::influences::Jump::Process(identity)) => next_process = Some(identity),
        None => {}
    }

    if open && !close_clicked && !close_now && service_jump.is_none() {
        match next_process {
            // The window stays; only the process it shows changes.
            Some(identity) => open_process_properties(app, identity),
            None => app.proc_props = Some(dialog),
        }
    } else {
        ctx.data_mut(|d| {
            d.remove_temp::<std::sync::Arc<crate::app::ToastQueue>>(egui::Id::unique(
                "app-toast-queue",
            ))
        });
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        crate::tabs::modules::forget_confirmation(ctx);
    }
}

pub fn affinity_dialog(app: &mut TaskManApp, ctx: &egui::Context, pal: &theme::Palette) {
    let Some(mut dialog) = app.affinity_dialog.take() else {
        return;
    };
    if dialog.mask.is_none()
        && dialog.error.is_none()
        && let Some(result) = tm_core::sync::lock(&dialog.load_result).take()
    {
        match result {
            Ok((mask, system_mask)) => {
                dialog.mask = Some(mask);
                dialog.system_mask = Some(system_mask);
            }
            Err(error) => dialog.error = Some(error),
        }
    }
    let pid = dialog.identity.pid;
    let target_count = dialog.targets.len();
    let title = if target_count > 1 {
        let selected = i18n::trf(K::SelectedCount, &[&target_count.to_string()]);
        format!("{} {pid} ({selected})", i18n::tr(K::AffinityTitle))
    } else {
        format!("{} {pid}", i18n::tr(K::AffinityTitle))
    };
    let mut open = true;
    let mut apply = false;
    let mut cancel = false;
    let apply_enabled = dialog.mask.is_some_and(|mask| mask != 0) && dialog.error.is_none();
    let focus_id = egui::Id::unique("affinity-dialog-focus-primary");
    let restore_id = egui::Id::unique("affinity-dialog-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        // Remember what held focus before the dialog took over (the toolbar
        // button that opened it, say), so closing can hand it back.
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
        // The safe button owns the opening frame: drop whatever focus leaked
        // in with the opener, and the mirror row below reclaims it for the
        // safe button the same frame.
        if let Some(held) = ctx.memory(|mem| mem.focused()) {
            ctx.memory_mut(|mem| mem.surrender_focus(held));
        }
    }
    // Changing affinity is destructive, but every control of the dialog (the
    // CPU grid, the save rule) is keyboard-reachable, so the tab-through
    // contract applies: Tab cycles egui's focus, Escape and an unfocused
    // Enter/Space resolve to the SAFE action, and a focused checkbox keeps
    // its native Space toggle (the key is only consumed while nothing holds
    // focus).
    let keys = crate::app_ui::consume_dialog_keys_tab_through(ctx, true);
    let mut focused: bool = ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false);
    let key_decision = crate::app_ui::dialog_key_decision(keys, focused, apply_enabled);
    egui::Window::new(title)
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let controls_pal = theme::palette_ctx(ctx);
            match (
                dialog.mask.as_mut(),
                dialog.system_mask,
                dialog.error.as_deref(),
            ) {
                (_, _, Some(error)) => {
                    ui.colored_label(pal.heat_high, error);
                }
                (Some(mask), Some(system_mask), None) => {
                    // Above the grid, not below it: the "no processor left"
                    // warning grows in under the grid, and buttons that move
                    // when you press them are buttons you press twice.
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                *mask & system_mask != system_mask,
                                egui::Button::new(i18n::tr(K::SelectAll)),
                            )
                            .clicked()
                        {
                            *mask = system_mask;
                        }
                        if ui
                            .add_enabled(*mask != 0, egui::Button::new(i18n::tr(K::DeselectAll)))
                            .clicked()
                        {
                            *mask = 0;
                        }
                    });
                    ui.add_space(6.0);
                    egui::Grid::new("affinity")
                        .num_columns(8)
                        .spacing([6.0, 6.0])
                        .show(ui, |ui| {
                            for cpu in 0..64usize {
                                let allowed = system_mask & (1u64 << cpu) != 0;
                                let mut on = *mask & (1u64 << cpu) != 0;
                                if crate::widgets::controls::checkbox_enabled(
                                    ui,
                                    &mut on,
                                    &cpu.to_string(),
                                    allowed,
                                    &controls_pal,
                                )
                                .changed()
                                {
                                    if on {
                                        *mask |= 1u64 << cpu;
                                    } else {
                                        *mask &= !(1u64 << cpu);
                                    }
                                }
                                if (cpu + 1) % 8 == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                    if *mask == 0 {
                        ui.label(
                            egui::RichText::new(i18n::tr(K::AffinityWarn))
                                .color(theme::palette(ui).heat_high),
                        );
                    }
                }
                _ => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(i18n::tr(K::GatheringData));
                    });
                }
            }
            if target_count == 1 && dialog.error.is_none() {
                let _ = crate::widgets::controls::checkbox_enabled(
                    ui,
                    &mut dialog.save_for_program,
                    i18n::tr(K::SaveAffinityForProgram),
                    dialog.rule_key.is_some() && dialog.mask.is_some(),
                    &controls_pal,
                )
                .on_disabled_hover_text(i18n::tr(K::SaveRuleNeedsPath));
            }
            ui.add_space(8.0);
            // The row centres itself in the height left over, so give it one line.
            let clicked = ui.horizontal(|ui| {
                crate::app_ui::dialog_button_row_mirror(
                    ui,
                    ctx,
                    pal,
                    i18n::tr(K::Cancel),
                    Some((i18n::tr(K::Apply), apply_enabled)),
                    &mut focused,
                )
            });
            match clicked.inner {
                crate::app_ui::DialogButtonClick::Safe => cancel = true,
                crate::app_ui::DialogButtonClick::Primary => apply = true,
                crate::app_ui::DialogButtonClick::None => {}
            }
        });
    match key_decision {
        Some(crate::app_ui::DialogDecision::Safe) => cancel = true,
        Some(crate::app_ui::DialogDecision::Primary) => apply = true,
        None => {}
    }
    if apply && let Some(mask) = dialog.mask {
        set_affinity_for_targets(app, ctx, dialog.targets.clone(), mask);
        if let Some(rule_key) = dialog.rule_key.as_deref() {
            update_saved_affinity(app, rule_key, dialog.save_for_program.then_some(mask));
        }
    } else if open && !cancel {
        // Still up: persist the mirrored focus flag for the next frame.
        app.affinity_dialog = Some(dialog);
        ctx.data_mut(|d| d.insert_temp(focus_id, focused));
    } else {
        // Every close path — applied, canceled, Escape or the window X —
        // hands keyboard focus back to whatever held it before the dialog
        // took it.
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
    }
}

/// The global search commit on Details must follow the visible table — the
/// first row of `build_rows` under the live sort — with synthetic rows never
/// reachable.
#[test]
fn search_commit_picks_the_first_display_order_match() {
    let mut rows = Vec::new();
    for (pid, name) in [
        (30u32, "alpha.exe"),
        (20, "svchost.exe"),
        (10, "svchost.exe"),
    ] {
        let mut p = ProcessEntry::new(pid, name);
        p.start_epoch_s = Some(1000 + i64::from(pid));
        rows.push(p);
    }
    let mut synthetic = ProcessEntry::new(5, "svchost.exe");
    synthetic.synthetic = true;
    rows.push(synthetic);
    let snap = tm_core::model::Snapshot {
        processes: rows,
        ..Default::default()
    };
    let state = State::default();
    assert_eq!(
        first_search_match_in_display_order(&snap, "svchost", &state).map(|p| p.pid),
        Some(10),
        "name ascending, ties by pid (the column comparator's own tie-break)"
    );
    assert!(first_search_match_in_display_order(&snap, "alpha", &state).is_some());
    assert!(
        first_search_match_in_display_order(&snap, "missing", &state).is_none(),
        "no match, no commit"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recycled_parent_pid_does_not_name_the_new_process() {
        let mut snapshot = tm_core::Snapshot::default();
        let mut parent = ProcessEntry::new(700, "notepad.exe");
        parent.start_epoch_s = Some(2_000);
        snapshot.processes.push(parent);
        let mut child = ProcessEntry::new(800, "explorer.exe");
        child.ppid = Some(700);
        let history = std::collections::HashMap::from([
            (700, ("notepad.exe".to_string(), "Notepad".to_string())),
            (900, ("userinit.exe".to_string(), "Userinit".to_string())),
        ]);

        child.start_epoch_s = Some(1_000);
        let recycled = known_parent(&snapshot, &history, &child, 700);
        assert_eq!((recycled.names, recycled.alive), (None, Some(false)));

        child.start_epoch_s = Some(3_000);
        let real = known_parent(&snapshot, &history, &child, 700);
        assert_eq!(real.names.map(|(name, _)| name), Some("notepad.exe"));
        assert_eq!(real.alive, Some(true));

        let exited = known_parent(&snapshot, &history, &child, 900);
        assert_eq!(exited.names, Some(("userinit.exe", "Userinit")));
        assert_eq!(exited.alive, Some(false));
        let unknown = known_parent(&snapshot, &history, &child, 901);
        assert_eq!((unknown.names, unknown.alive), (None, None));
    }

    #[test]
    fn format_parent_process_formats_display_and_binary_name() {
        assert_eq!(
            format_parent_process(
                Some("Services and Controller app"),
                Some("services.exe"),
                1496,
                Some(true)
            ),
            "Services and Controller app (services.exe) (1496)"
        );
        assert_eq!(
            format_parent_process(Some("cmd.exe"), Some("cmd.exe"), 5120, Some(true)),
            "cmd.exe (5120)"
        );
        assert_eq!(
            format_parent_process(None, Some("cmd.exe"), 5120, Some(true)),
            "cmd.exe (5120)"
        );
        assert_eq!(
            format_parent_process(Some("Windows-Explorer"), None, 9384, Some(true)),
            "Windows-Explorer (9384)"
        );
        assert_eq!(format_parent_process(None, None, 1234, None), "1234");
        assert_eq!(format_parent_process(None, None, 0, None), "—");
        assert_eq!(
            format_parent_process(
                Some("Services and Controller app"),
                Some("services.exe"),
                1496,
                Some(false)
            ),
            format!(
                "Services and Controller app (services.exe) (1496) ({})",
                i18n::tr(K::NonExistentProcess)
            )
        );
        assert_eq!(
            format_parent_process(None, None, 1234, Some(false)),
            format!("1234 ({})", i18n::tr(K::NonExistentProcess))
        );
    }

    #[test]
    fn dump_filename_for_process_formats_and_sanitizes() {
        #[cfg(target_os = "linux")]
        let ext = "core";
        #[cfg(not(target_os = "linux"))]
        let ext = "dmp";

        let p1 = ProcessEntry::new(1234, "notepad.exe");
        assert_eq!(
            dump_filename_for_process(&p1, "20261102-153000"),
            format!("notepad_1234_20261102-153000.{ext}")
        );

        let p2 = ProcessEntry::new(5678, "CHROME.EXE");
        assert_eq!(
            dump_filename_for_process(&p2, "20261102-153000"),
            format!("CHROME_5678_20261102-153000.{ext}")
        );

        // Tests invalid characters in filename
        let p3 = ProcessEntry::new(999, "bad:name*<test>?/\\.exe");
        assert_eq!(
            dump_filename_for_process(&p3, "20261102-153000"),
            format!("bad_name__test_____999_20261102-153000.{ext}")
        );

        // Tests empty stem fallback
        let p4 = ProcessEntry::new(1, ".exe");
        assert_eq!(
            dump_filename_for_process(&p4, "20261102-153000"),
            format!("process_1_20261102-153000.{ext}")
        );
    }

    #[test]
    fn estimate_dump_bytes_respects_dump_types() {
        let mut p = ProcessEntry::new(100, "test.exe");
        p.mem_bytes = 10_000_000;
        p.commit_bytes = Some(20_000_000);

        assert_eq!(estimate_dump_bytes(&p, DumpType::Minimal), None);
        assert_eq!(estimate_dump_bytes(&p, DumpType::Full), Some(20_000_000));
        assert_eq!(estimate_dump_bytes(&p, DumpType::Limited), Some(20_000_000));

        p.mem_bytes = 30_000_000;
        assert_eq!(estimate_dump_bytes(&p, DumpType::Full), Some(30_000_000));
    }

    #[test]
    fn active_dump_tracks_batch_target_info() {
        let tracker = Arc::new(tm_core::model::DumpProgressTracker::new());
        let current = Arc::new(Mutex::new(crate::app::ActiveDumpTargetInfo {
            index: 1,
            total: 3,
            pid: 100,
            process_name: "proc1.exe".into(),
            path: std::path::PathBuf::from(r"C:\dumps\proc1.dmp"),
            total_bytes_estimate: Some(1_000_000),
        }));
        let active = crate::app::ActiveDump {
            dump_type: DumpType::Full,
            is_live_kernel: false,
            tracker,
            started_at: std::time::Instant::now(),
            current: current.clone(),
            outcome: Arc::new(Mutex::new(None)),
        };

        let info = active.current_info();
        assert_eq!(info.index, 1);
        assert_eq!(info.total, 3);
        assert_eq!(info.pid, 100);
        assert_eq!(info.process_name, "proc1.exe");

        // Mutate current
        {
            let mut cur = tm_core::sync::lock(&current);
            cur.index = 2;
            cur.pid = 200;
            cur.process_name = "proc2.exe".into();
        }

        let info2 = active.current_info();
        assert_eq!(info2.index, 2);
        assert_eq!(info2.total, 3);
        assert_eq!(info2.pid, 200);
        assert_eq!(info2.process_name, "proc2.exe");
    }

    /// The dump dialog's target row has a fixed width (DUMP_ROW_W) and its
    /// type tag is drawn by a right_to_left group, which egui anchors at the
    /// row's right edge without clamping. The free-text process name
    /// therefore has to be trimmed to whatever the tag and the two short
    /// labels leave over.
    #[test]
    fn dump_header_trims_the_name_beside_the_reserved_type_tag() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            let name_font = crate::theme::font_semibold_in(ui, 15.0);
            let name = "WindowsInternal.ComposableShell.Experiences.TextInput.InputApp.exe";
            let max_name_w =
                dump_name_budget(ui, i18n::tr(K::DumpFull), "(PID 41208)", None, DUMP_ROW_W);
            let trimmed = ellipsize(ui, name, &name_font, max_name_w);
            assert_ne!(trimmed.as_str(), name, "overlong name is trimmed");
            assert!(trimmed.ends_with('…'), "trimmed name is marked as elided");
            assert!(
                measure_text(ui, &trimmed, &name_font) <= max_name_w,
                "trimmed name fits the space left beside the tag"
            );
            // A name that already fits is left alone.
            assert_eq!(ellipsize(ui, "mrt.exe", &name_font, max_name_w), "mrt.exe");
            // A budget that holds only the marker still paints it: the binary
            // search never tests a bare ellipsis, so the zero-length prefix
            // has to survive to the build step.
            let ellipsis_w = measure_text(ui, "…", &name_font);
            assert_eq!(ellipsize(ui, name, &name_font, ellipsis_w + 0.5), "…");
            // Below that the marker itself would overshoot the budget, so
            // nothing is painted rather than overlapping the neighbour.
            assert_eq!(ellipsize(ui, name, &name_font, ellipsis_w - 0.5), "");
            assert_eq!(ellipsize(ui, name, &name_font, 0.0), "");
        });
        output.drop_without_applying_deltas();
    }

    #[test]
    fn process_properties_rejects_a_recycled_pid() {
        let mut original = ProcessEntry::new(77, "original.exe");
        original.start_epoch_s = Some(100);
        let snapshot = tm_core::model::Snapshot {
            processes: vec![original],
            ..Default::default()
        };
        let identity = crate::app::ProcessIdentity {
            pid: 77,
            start_epoch_s: Some(100),
        };
        assert_eq!(
            process_properties_target(&snapshot, &identity).map(|process| process.name.as_str()),
            Some("original.exe")
        );

        let mut recycled = ProcessEntry::new(77, "recycled.exe");
        recycled.start_epoch_s = Some(200);
        let snapshot = tm_core::model::Snapshot {
            processes: vec![recycled],
            ..Default::default()
        };
        assert!(process_properties_target(&snapshot, &identity).is_none());
    }

    #[test]
    fn process_properties_io_tab_initializes_and_tracks_samples() {
        let mut p = ProcessEntry::new(100, "sample.exe");
        p.start_epoch_s = Some(50);
        p.disk_read_bps = 100_000.0;
        p.disk_write_bps = 50_000.0;
        p.io_other_bps = Some(25_000.0);
        p.io_read_bytes_delta = Some(10_000);
        p.io_write_bytes_delta = Some(5_000);
        p.io_other_bytes_delta = Some(2_500);

        let snapshot = tm_core::model::Snapshot {
            timestamp_ms: 1000,
            processes: vec![p],
            ..Default::default()
        };
        let identity = crate::app::ProcessIdentity {
            pid: 100,
            start_epoch_s: Some(50),
        };
        assert!(process_properties_target(&snapshot, &identity).is_some());

        let io_state = crate::tabs::process_io::State::default();
        assert!(io_state.show_other_graph);
        assert!(io_state.unit_is_rate);
    }

    /// Details shows the image name, never the description. The description
    /// is available as its own optional column.
    #[test]
    fn the_details_name_is_the_image_name_only() {
        let mut host = ProcessEntry::new(900, "svchost.exe");
        host.display = "Host Process for Windows Services".into();
        assert_eq!(detail_name(&host), "svchost.exe");

        let bare = ProcessEntry::new(901, "mystery.exe");
        assert_eq!(detail_name(&bare), "mystery.exe");
    }

    /// Sorting has to follow what the column renders.
    #[test]
    fn the_name_column_sorts_by_image_name() {
        let mut zebra_image = ProcessEntry::new(1, "aaa.exe");
        zebra_image.display = "Zebra".into();
        let mut alpha_image = ProcessEntry::new(2, "zzz.exe");
        alpha_image.display = "Alpha".into();

        assert_eq!(
            ColumnId::Name.compare(&zebra_image, &alpha_image),
            CmpOrdering::Less,
            "aaa.exe before zzz.exe — the description must not decide it"
        );
    }

    #[test]
    fn details_network_columns_render_measurements_and_preserve_unknown() {
        let mut measured = ProcessEntry::new(42, "browser.exe");
        measured.net_recv_bps = Some(2_048.0);
        measured.net_sent_bps = Some(1_024.0);
        assert_eq!(
            format_field(&measured, ColumnId::Network),
            format::format_rate(3_072.0)
        );
        assert_eq!(
            format_field(&measured, ColumnId::NetworkReceive),
            format::format_rate(2_048.0)
        );
        assert_eq!(
            format_field(&measured, ColumnId::NetworkSend),
            format::format_rate(1_024.0)
        );

        let unknown = ProcessEntry::new(43, "unknown.exe");
        assert_eq!(format_field(&unknown, ColumnId::Network), "—");
        assert_eq!(format_field(&unknown, ColumnId::NetworkReceive), "—");
        assert_eq!(format_field(&unknown, ColumnId::NetworkSend), "—");
    }

    #[test]
    fn details_io_total_combines_current_read_and_write_rates() {
        let mut process = ProcessEntry::new(44, "io.exe");
        process.disk_read_bps = 2_048.0;
        process.disk_write_bps = 1_024.0;
        process.disk_read_total = 9_999_999;
        process.disk_write_total = 8_888_888;
        assert_eq!(
            format_field(&process, ColumnId::IoTotal),
            format::format_rate(3_072.0)
        );
        assert_eq!(
            format_field(&process, ColumnId::IoRead),
            format::format_bytes_loc(9_999_999)
        );
        assert_eq!(
            format_field(&process, ColumnId::IoWrite),
            format::format_bytes_loc(8_888_888)
        );
    }

    #[test]
    fn io_total_sort_uses_current_rate_not_lifetime_bytes() {
        let mut slow_old = ProcessEntry::new(1, "slow.exe");
        slow_old.disk_read_bps = 1.0;
        slow_old.disk_write_bps = 1.0;
        slow_old.disk_read_total = u64::MAX;
        slow_old.disk_write_total = u64::MAX;

        let mut fast_new = ProcessEntry::new(2, "fast.exe");
        fast_new.disk_read_bps = 100.0;
        fast_new.disk_write_bps = 100.0;
        assert_eq!(
            ColumnId::IoTotal.compare(&slow_old, &fast_new),
            CmpOrdering::Less
        );
    }

    #[test]
    fn details_network_demand_follows_visible_network_columns() {
        let mut state = State::default();
        assert!(!state.requires_network_telemetry());
        state.set_visible(ColumnId::NetworkReceive, true);
        assert!(state.requires_network_telemetry());
        state.set_visible(ColumnId::NetworkReceive, false);
        assert!(!state.requires_network_telemetry());
    }

    /// Disk-pressure columns must say "unknown" when the platform could not
    /// measure them. A zero here would read as "this process touched no disk",
    /// which is the exact failure mode the columns exist to fix.
    #[test]
    fn disk_pressure_columns_render_unknown_as_a_dash() {
        let mut p = ProcessEntry::new(100, "quiet.exe");
        p.disk_active_pct = None;
        p.io_ops_per_s = None;
        p.hard_faults_per_s = None;
        assert_eq!(format_field(&p, ColumnId::DiskActivity), "—");
        assert_eq!(format_field(&p, ColumnId::IoOps), "—");
        assert_eq!(format_field(&p, ColumnId::HardFaults), "—");

        // A measured zero is a different answer and prints as one.
        p.disk_active_pct = Some(0.0);
        p.io_ops_per_s = Some(0.0);
        p.hard_faults_per_s = Some(0.0);
        assert_eq!(format_field(&p, ColumnId::DiskActivity), "0 %");
        assert_eq!(format_field(&p, ColumnId::IoOps), "0");
        assert_eq!(format_field(&p, ColumnId::HardFaults), "0");

        p.disk_active_pct = Some(42.5);
        p.io_ops_per_s = Some(1_234.4);
        p.hard_faults_per_s = Some(0.4);
        assert!(format_field(&p, ColumnId::DiskActivity).ends_with('%'));
        assert_eq!(
            format_field(&p, ColumnId::IoOps),
            format::format_thousands(1_234)
        );
        assert_eq!(
            format_field(&p, ColumnId::HardFaults),
            format::num_fixed(0.4, 1)
        );
    }

    /// The ETW disk session is only worth running while its column is on
    /// screen, exactly like the network one.
    #[test]
    fn disk_telemetry_is_requested_only_for_its_own_column() {
        let mut state = State {
            visible: [ColumnId::Name, ColumnId::Cpu].into_iter().collect(),
            ..Default::default()
        };
        assert!(!state.requires_disk_telemetry());
        state.set_visible(ColumnId::DiskActivity, true);
        assert!(state.requires_disk_telemetry());
        // The two counters that come from the kernel table need no session.
        state.set_visible(ColumnId::DiskActivity, false);
        state.set_visible(ColumnId::IoOps, true);
        state.set_visible(ColumnId::HardFaults, true);
        assert!(!state.requires_disk_telemetry());
    }

    /// The dump file name must be sortable and must never collide, which
    /// makes the date arithmetic load-bearing rather than cosmetic.
    #[test]
    fn dump_timestamps_are_well_formed_and_sortable() {
        let stamp = local_timestamp_for_filename();
        assert_eq!(stamp.len(), 15, "YYYYMMDD-HHMMSS: {stamp}");
        assert_eq!(&stamp[8..9], "-");
        assert!(
            stamp.chars().enumerate().all(|(i, c)| if i == 8 {
                c == '-'
            } else {
                c.is_ascii_digit()
            }),
            "{stamp}"
        );
        let year: u32 = stamp[..4].parse().expect("year");
        assert!((2020..2200).contains(&year), "implausible year in {stamp}");
        let month: u32 = stamp[4..6].parse().expect("month");
        assert!((1..=12).contains(&month), "{stamp}");
        let day: u32 = stamp[6..8].parse().expect("day");
        assert!((1..=31).contains(&day), "{stamp}");
        let hour: u32 = stamp[9..11].parse().expect("hour");
        assert!(hour < 24, "{stamp}");
    }

    fn tree_process(pid: u32, ppid: Option<u32>, name: &str) -> ProcessEntry {
        let mut process = ProcessEntry::new(pid, name);
        process.ppid = ppid;
        process.start_epoch_s = Some(pid as i64);
        process
    }

    fn tree_snapshot(processes: Vec<ProcessEntry>) -> tm_core::model::Snapshot {
        tm_core::model::Snapshot {
            timestamp_ms: 1,
            processes,
            ..Default::default()
        }
    }

    /// The tree is expanded by DEFAULT: an empty state must show the whole
    /// hierarchy, including subtrees whose parents appeared long after the
    /// page was first opened. Only explicit collapses hide anything.
    #[test]
    fn details_tree_is_fully_expanded_until_the_user_collapses() {
        let snapshot = tree_snapshot(vec![
            tree_process(10, None, "root.exe"),
            tree_process(11, Some(10), "child.exe"),
            tree_process(12, Some(11), "leaf.exe"),
        ]);
        let depths = |collapsed: HashSet<u32>| {
            build_rows(
                &snapshot,
                "",
                ColumnId::Name,
                SortOrder::Hierarchical,
                &collapsed,
            )
            .iter()
            .map(|row| (row.pid, row.depth))
            .collect::<Vec<_>>()
        };
        assert_eq!(depths(HashSet::new()), [(10, 0), (11, 1), (12, 2)]);
        assert_eq!(depths(HashSet::from([11])), [(10, 0), (11, 1)]);
        assert_eq!(depths(HashSet::from([10])), [(10, 0)]);
    }

    /// A recycled PID can make a process look like its own ancestor's child.
    /// A parent that started AFTER the child is not a parent.
    #[test]
    fn details_tree_rejects_parents_that_started_after_their_child() {
        let mut child = tree_process(500, Some(900), "orphan.exe");
        child.start_epoch_s = Some(100);
        let mut recycled = tree_process(900, None, "recycled.exe");
        recycled.start_epoch_s = Some(400);
        let rows = build_rows(
            &tree_snapshot(vec![recycled, child]),
            "",
            ColumnId::Name,
            SortOrder::Hierarchical,
            &HashSet::new(),
        );
        assert_eq!(
            rows.iter()
                .map(|row| (row.pid, row.depth))
                .collect::<Vec<_>>(),
            [(500, 0), (900, 0)],
            "both stay roots; the stale link must not nest them"
        );

        // The same shape with a plausible timeline DOES nest.
        let mut child = tree_process(500, Some(900), "child.exe");
        child.start_epoch_s = Some(400);
        let mut parent = tree_process(900, None, "parent.exe");
        parent.start_epoch_s = Some(100);
        let rows = build_rows(
            &tree_snapshot(vec![parent, child]),
            "",
            ColumnId::Name,
            SortOrder::Hierarchical,
            &HashSet::new(),
        );
        assert_eq!(
            rows.iter()
                .map(|row| (row.pid, row.depth))
                .collect::<Vec<_>>(),
            [(900, 0), (500, 1)]
        );
    }

    #[test]
    fn details_tree_filter_keeps_ancestors_and_breaks_cycles() {
        let snapshot = tree_snapshot(vec![
            tree_process(10, None, "root.exe"),
            tree_process(11, Some(10), "child.exe"),
            tree_process(12, Some(11), "needle.exe"),
            tree_process(20, None, "unrelated.exe"),
        ]);
        let filtered = build_rows(
            &snapshot,
            "needle",
            ColumnId::Name,
            SortOrder::Hierarchical,
            &HashSet::new(),
        );
        assert_eq!(
            filtered.iter().map(|row| row.pid).collect::<Vec<_>>(),
            [10, 11, 12]
        );

        let mut a = tree_process(30, Some(31), "a.exe");
        let mut b = tree_process(31, Some(30), "b.exe");
        // Same start time on both, so neither link is rejected as stale and
        // only the render walk's visited set can break the cycle.
        a.start_epoch_s = Some(1);
        b.start_epoch_s = Some(1);
        let cyclic = tree_snapshot(vec![a, b]);
        let rows = build_rows(
            &cyclic,
            "",
            ColumnId::Name,
            SortOrder::Hierarchical,
            &HashSet::new(),
        );
        let unique = rows.iter().map(|row| row.pid).collect::<HashSet<_>>();
        assert_eq!(rows.len(), 2);
        assert_eq!(unique, HashSet::from([30, 31]));
    }

    /// The Name column's third state must be a LITERAL hierarchy: the sort
    /// column is ignored entirely and siblings appear in creation order. The
    /// other two states are plain FLAT lists — that is what "clicking a
    /// column leaves the tree" means, and it is why the same snapshot must
    /// come out in three visibly different orders.
    #[test]
    fn hierarchical_order_is_a_tree_and_every_other_order_is_flat() {
        let mut root = tree_process(10, None, "root.exe");
        root.start_epoch_s = Some(1);
        // Children created zulu-then-alpha — the reverse of the alphabet, so
        // creation order and name order cannot accidentally agree.
        let mut zulu = tree_process(11, Some(10), "zulu.exe");
        zulu.start_epoch_s = Some(2);
        let mut alpha = tree_process(12, Some(10), "alpha.exe");
        alpha.start_epoch_s = Some(3);
        let snapshot = tree_snapshot(vec![root, alpha, zulu]);

        let rows = |col, order| {
            build_rows(&snapshot, "", col, order, &HashSet::new())
                .iter()
                .map(|row| (row.pid, row.depth))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(ColumnId::Name, SortOrder::Hierarchical),
            [(10, 0), (11, 1), (12, 1)],
            "hierarchical order must nest and follow creation, not the alphabet"
        );
        assert_eq!(
            rows(ColumnId::Name, SortOrder::Ascending),
            [(12, 0), (10, 0), (11, 0)],
            "name ascending is a flat alphabetical list"
        );
        assert_eq!(
            rows(ColumnId::Name, SortOrder::Descending),
            [(11, 0), (10, 0), (12, 0)]
        );
        // Sorting by another column is flat too: the busiest process must be
        // able to reach the top instead of staying pinned under its parent.
        assert!(
            rows(ColumnId::Pid, SortOrder::Descending)
                .iter()
                .all(|(_, depth)| *depth == 0),
            "a non-Name column must never render a tree"
        );
    }

    /// Clicking Name cycles ascending -> descending -> hierarchy; clicking
    /// any other column is a plain two-way toggle AND leaves the tree, so the
    /// ordering is purely by that column.
    #[test]
    fn only_the_name_column_reaches_the_hierarchical_state() {
        let mut s = State::default();
        assert_eq!(s.sort_order, SortOrder::Ascending);
        assert_eq!(s.clicked_column(ColumnId::Name), SortOrder::Descending);
        assert_eq!(s.clicked_column(ColumnId::Name), SortOrder::Hierarchical);
        assert!(s.is_tree());
        assert_eq!(s.clicked_column(ColumnId::Name), SortOrder::Ascending);
        assert!(!s.is_tree());

        // Any other column: two-way only, never a tree.
        let mut n = State::default();
        assert_eq!(n.clicked_column(ColumnId::Cpu), SortOrder::Descending);
        assert_eq!(n.clicked_column(ColumnId::Cpu), SortOrder::Ascending);
        assert_eq!(n.clicked_column(ColumnId::Cpu), SortOrder::Descending);
        assert!(!n.is_tree());

        // Leaving the tree by clicking a different column.
        let mut t = State {
            sort_col: ColumnId::Name,
            sort_order: SortOrder::Hierarchical,
            ..State::default()
        };
        assert_eq!(t.clicked_column(ColumnId::Cpu), SortOrder::Descending);
        assert!(!t.is_tree(), "clicking CPU must leave the tree");
        assert_eq!(t.sort_col, ColumnId::Cpu);

        // No column is sorted in the hierarchical state, so no header arrow.
        assert_eq!(SortOrder::Hierarchical.arrow(), None);
        assert_eq!(SortOrder::Ascending.arrow(), Some(true));
        assert_eq!(SortOrder::Descending.arrow(), Some(false));

        // A persisted hierarchy flag under a column that cannot produce it
        // (hand-edited config) degrades to a normal direction.
        assert_eq!(
            SortOrder::from_saved(ColumnId::Cpu, false, true),
            SortOrder::Descending
        );
        assert_eq!(
            SortOrder::from_saved(ColumnId::Name, true, true),
            SortOrder::Hierarchical
        );
    }

    #[test]
    fn saved_sort_cannot_restore_a_hidden_column() {
        let mut state = State::default();
        state.set_visible(ColumnId::Cpu, false);
        let fallback = state.sort_col;
        state.apply_saved_sort("cpu", false, false);
        assert_eq!(state.sort_col, fallback);
        assert!(state.visible.contains(&state.sort_col));
    }

    #[test]
    fn details_every_column_sorts_its_own_field() {
        let mk = || ProcessEntry::new(100, "same.exe");
        for spec in COLUMNS {
            let (mut a, mut b) = (mk(), mk());
            assert_eq!(spec.cid.compare(&a, &b), CmpOrdering::Equal);
            match spec.cid {
                ColumnId::Name => {
                    a.display = "aaa".into();
                    a.name = "aaa".into();
                    b.display = "zzz".into();
                    b.name = "zzz".into();
                }
                ColumnId::Pid => {
                    a.pid = 1;
                    b.pid = 2;
                }
                ColumnId::Status => {
                    a.status = ProcStatus::Running;
                    b.status = ProcStatus::NotResponding;
                }
                ColumnId::User => {
                    a.user = Some("alice".into());
                    b.user = Some("bob".into());
                }
                ColumnId::UserSid => {
                    a.user_sid = Some("S-1-5-18".into());
                    b.user_sid = Some("S-1-5-19".into());
                }
                ColumnId::Cpu => {
                    a.cpu_pct = Some(5.0);
                    b.cpu_pct = Some(50.0);
                }
                ColumnId::Memory => {
                    a.mem_bytes = 100;
                    b.mem_bytes = 200;
                }
                ColumnId::Network => {
                    a.net_recv_bps = Some(1.0);
                    a.net_sent_bps = Some(1.0);
                    b.net_recv_bps = Some(2.0);
                    b.net_sent_bps = Some(2.0);
                }
                ColumnId::NetworkReceive => {
                    a.net_recv_bps = Some(1.0);
                    b.net_recv_bps = Some(2.0);
                }
                ColumnId::NetworkSend => {
                    a.net_sent_bps = Some(1.0);
                    b.net_sent_bps = Some(2.0);
                }
                ColumnId::Platform => {
                    a.wow64 = Some(false);
                    b.wow64 = Some(true);
                }
                ColumnId::Elevated => {
                    a.elevated = Some(false);
                    b.elevated = Some(true);
                }
                ColumnId::Uac => {
                    a.uac_virtualization = Some(UacVirtualization::Disabled);
                    b.uac_virtualization = Some(UacVirtualization::NotAllowed);
                }
                ColumnId::GpuUtil => {
                    a.gpu_util_pct = None;
                    b.gpu_util_pct = Some(30.0);
                }
                ColumnId::GpuEngine => {
                    a.gpu_engine_label = Some("GPU 0 - 3D".into());
                    b.gpu_engine_label = Some("GPU 0 - VideoDecode".into());
                }
                ColumnId::Priority => {
                    a.priority = PriorityClass::Low;
                    b.priority = PriorityClass::High;
                }
                ColumnId::Threads => {
                    a.threads = Some(1);
                    b.threads = Some(2);
                }
                ColumnId::Handles => {
                    a.handles = Some(1);
                    b.handles = Some(2);
                }
                ColumnId::CpuTime => {
                    a.cpu_time_s = Some(1.0);
                    b.cpu_time_s = Some(2.0);
                }
                ColumnId::Commit => {
                    a.commit_bytes = Some(1);
                    b.commit_bytes = Some(2);
                }
                ColumnId::PeakMemory => {
                    a.peak_mem_bytes = Some(1);
                    b.peak_mem_bytes = Some(2);
                }
                ColumnId::WorkingSet => {
                    a.working_set_bytes = Some(1);
                    b.working_set_bytes = Some(2);
                }
                ColumnId::SharedWorkingSet => {
                    a.working_set_bytes = Some(10);
                    a.private_working_set_bytes = Some(9);
                    a.mem_bytes = 9;
                    b.working_set_bytes = Some(10);
                    b.private_working_set_bytes = Some(8);
                    b.mem_bytes = 8;
                }
                ColumnId::GpuDedicated => {
                    a.gpu_dedicated_bytes = Some(1);
                    b.gpu_dedicated_bytes = Some(2);
                }
                ColumnId::GpuShared => {
                    a.gpu_shared_bytes = Some(1);
                    b.gpu_shared_bytes = Some(2);
                }
                ColumnId::Description => {
                    a.description = Some("a".into());
                    b.description = Some("b".into());
                }
                ColumnId::Publisher => {
                    a.company = Some("a".into());
                    b.company = Some("b".into());
                }
                ColumnId::ParentPid => {
                    a.ppid = Some(1);
                    b.ppid = Some(2);
                }
                ColumnId::SessionId => {
                    a.session_id = Some(1);
                    b.session_id = Some(2);
                }
                ColumnId::ImagePath => {
                    a.exe_path = Some("a".into());
                    b.exe_path = Some("b".into());
                }
                ColumnId::PageFaults => {
                    a.page_faults_per_s = Some(1);
                    b.page_faults_per_s = Some(2);
                }
                ColumnId::IoTotal => {
                    a.disk_read_bps = 1.0;
                    a.disk_write_bps = 1.0;
                    b.disk_read_bps = 2.0;
                    b.disk_write_bps = 2.0;
                }
                ColumnId::IoRead => {
                    a.disk_read_total = 1;
                    b.disk_read_total = 2;
                }
                ColumnId::IoWrite => {
                    a.disk_write_total = 1;
                    b.disk_write_total = 2;
                }
                ColumnId::DiskActivity => {
                    a.disk_active_pct = Some(1.0);
                    b.disk_active_pct = Some(2.0);
                }
                ColumnId::IoOps => {
                    a.io_ops_per_s = Some(10.0);
                    b.io_ops_per_s = Some(20.0);
                }
                ColumnId::HardFaults => {
                    a.hard_faults_per_s = Some(1.0);
                    b.hard_faults_per_s = Some(2.0);
                }
                ColumnId::CommandLine => {
                    a.command_line = Some("a".into());
                    b.command_line = Some("b".into());
                }
            }
            assert_ne!(
                spec.cid.compare(&a, &b),
                CmpOrdering::Equal,
                "{:?}",
                spec.cid
            );
        }
    }

    #[test]
    fn advanced_columns_are_hidden_by_default() {
        let s = State::default();
        assert!(!s.is_visible(ColumnId::Priority));
        assert!(!s.is_visible(ColumnId::GpuDedicated));
        assert!(!s.is_visible(ColumnId::IoTotal));
        assert!(s.is_visible(ColumnId::Name));
    }

    #[test]
    fn visibility_prefs_roundtrip_through_defaults() {
        let mut s = State::default();
        // Showing a default-hidden advanced column must persist…
        s.set_visible(ColumnId::Threads, true);
        assert_eq!(s.saved_visibility().get("threads"), Some(&true));
        let mut restored = State::default();
        restored.apply_saved_prefs(Some(&s.saved_visibility()), None);
        assert!(restored.is_visible(ColumnId::Threads));
        // …and so must hiding a default-visible one.
        s.set_visible(ColumnId::Elevated, false);
        let vis = s.saved_visibility();
        assert_eq!(vis.get("elevated"), Some(&false));
        // Unchanged columns produce no entry.
        assert!(!vis.contains_key("name"));
        let mut restored2 = State::default();
        restored2.apply_saved_prefs(Some(&vis), None);
        assert!(!restored2.is_visible(ColumnId::Elevated));
        assert!(restored2.is_visible(ColumnId::Name));
    }

    #[test]
    fn order_prefs_survive_and_reorder() {
        let mut s = State::default();
        assert_eq!(s.saved_order(), default_order_ids(), "untouched = no entry");
        assert!(s.move_visible(ColumnId::Pid, -1));
        let order = s.saved_order();
        assert_ne!(order, default_order_ids());
        assert_eq!(order[0], "pid");
        let mut restored = State::default();
        restored.apply_saved_prefs(None, Some(&order));
        assert_eq!(restored.saved_order(), order);
        assert_eq!(restored.ordered_visible()[0].cid, ColumnId::Pid);
    }

    #[test]
    fn saved_order_skips_unknown_ids_and_appends_new_columns() {
        let mut s = State::default();
        let order = vec![
            "pid".to_string(),
            "name".to_string(),
            "future_column".to_string(),
        ];
        s.apply_saved_prefs(None, Some(&order));
        assert_eq!(s.ordered_visible()[0].cid, ColumnId::Pid);
        assert_eq!(s.ordered_visible()[1].cid, ColumnId::Name);
        // Columns missing from the file keep their built-in relative order.
        let rest: Vec<_> = s.order[2..].iter().copied().map(id_of).collect();
        assert_eq!(rest, default_order_ids()[2..]);
    }

    #[test]
    fn saved_prefs_never_empties_the_table_or_sorts_by_hidden_column() {
        // A hand-edited file that hides every column falls back to defaults.
        let all_hidden: BTreeMap<String, bool> = COLUMNS
            .iter()
            .map(|c| (c.id().to_string(), false))
            .collect();
        let mut s = State::default();
        s.apply_saved_prefs(Some(&all_hidden), None);
        assert!(!s.visible.is_empty(), "defaults survive an empty override");

        // Hiding the current sort column via prefs falls back to a visible
        // one, same as hiding it through the dialog.
        let mut s2 = State {
            sort_col: ColumnId::Elevated,
            ..State::default()
        };
        s2.apply_saved_prefs(
            Some(&BTreeMap::from([("elevated".to_string(), false)])),
            None,
        );
        assert!(!s2.is_visible(ColumnId::Elevated));
        assert!(s2.is_visible(s2.sort_col));
        assert_eq!(s2.sort_order, SortOrder::Ascending);
    }

    #[test]
    fn hiding_sorted_column_uses_a_visible_fallback() {
        let mut s = State::default();
        s.set_visible(ColumnId::Priority, true);
        s.sort_col = ColumnId::Priority;
        s.set_visible(ColumnId::Priority, false);
        assert!(s.is_visible(s.sort_col));
        assert_eq!(s.sort_order, SortOrder::Ascending);
    }

    #[test]
    fn active_columns_can_be_reordered() {
        let mut s = State::default();
        assert_eq!(s.ordered_visible()[0].cid, ColumnId::Name);
        assert!(s.move_visible(ColumnId::Pid, -1));
        assert_eq!(s.ordered_visible()[0].cid, ColumnId::Pid);
        assert!(!s.move_visible(ColumnId::Pid, -1));
    }

    #[test]
    fn a_header_drag_moves_one_column_and_keeps_hidden_ones_in_place() {
        let mut s = State::default();
        let visible = |s: &State| -> Vec<ColumnId> {
            s.ordered_visible().iter().map(|spec| spec.cid).collect()
        };
        let before = visible(&s);
        let hidden_before: Vec<ColumnId> = s
            .order
            .iter()
            .copied()
            .filter(|cid| !s.is_visible(*cid))
            .collect();
        // Drag the first column two slots right.
        assert!(s.drag_visible(0, 2));
        let after = visible(&s);
        assert_eq!(after[..3], [before[1], before[2], before[0]]);
        assert_eq!(after[3..], before[3..]);
        // And back: dragging left lands before the target.
        assert!(s.drag_visible(2, 0));
        assert_eq!(visible(&s), before);
        let hidden_after: Vec<ColumnId> = s
            .order
            .iter()
            .copied()
            .filter(|cid| !s.is_visible(*cid))
            .collect();
        assert_eq!(hidden_after, hidden_before);
        // A drag that goes nowhere, or past the end, changes nothing.
        assert!(!s.drag_visible(1, 1));
        assert!(!s.drag_visible(0, before.len()));
        // The dragged order is what gets saved.
        assert!(s.drag_visible(before.len() - 1, 0));
        let order = s.saved_order();
        let mut restored = State::default();
        restored.apply_saved_prefs(None, Some(&order));
        assert_eq!(visible(&restored)[0], before[before.len() - 1]);
    }

    #[test]
    fn uac_sort_ignores_priority() {
        let (mut a, mut b) = (mk_proc(1, "x.exe"), mk_proc(2, "x.exe"));
        a.priority = PriorityClass::Realtime;
        b.priority = PriorityClass::Low;
        a.uac_virtualization = Some(UacVirtualization::Enabled);
        b.uac_virtualization = Some(UacVirtualization::Enabled);
        assert_eq!(ColumnId::Uac.compare(&a, &b), CmpOrdering::Equal);
    }

    #[test]
    fn gpu_util_sorts_by_value() {
        let (mut a, mut b) = (mk_proc(1, "z.exe"), mk_proc(2, "a.exe"));
        a.gpu_util_pct = Some(80.0);
        b.gpu_util_pct = Some(10.0);
        assert_eq!(ColumnId::GpuUtil.compare(&a, &b), CmpOrdering::Greater);
    }

    #[test]
    fn command_line_hover_requires_available_content() {
        let mut p = mk_proc(10, "svchost.exe");
        assert_eq!(command_line_tip(&p).as_deref(), Some("svchost.exe"));
        p.exe_path = Some(std::path::PathBuf::from(r"C:\WINDOWS\system32\svchost.exe"));
        assert_eq!(
            command_line_tip(&p).as_deref(),
            Some(r"C:\WINDOWS\system32\svchost.exe")
        );
        let command = r"C:\WINDOWS\system32\svchost.exe -k LocalServiceNetworkRestricted -p";
        p.command_line = Some(command.into());
        assert_eq!(command_line_tip(&p).as_deref(), Some(command));
    }

    #[test]
    fn row_from_process_preserves_status_and_throttling() {
        let mut p = mk_proc(10, "test.exe");
        p.status = ProcStatus::Suspended;
        p.power_throttled = Some(true);
        let status = format_field(&p, ColumnId::Status);
        assert_eq!(p.status, ProcStatus::Suspended);
        assert_eq!(p.power_throttled, Some(true));
        assert!(status.contains(i18n::tr(K::StSuspended)));
        assert!(status.contains(i18n::tr(K::StEfficiencyMode)));
    }

    #[test]
    fn process_properties_property_row_context_menu() {
        let ctx = egui::Context::default();
        let toasts: std::sync::Arc<crate::app::ToastQueue> = Default::default();
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("app-toast-queue"), toasts.clone());
        });

        let val_rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                egui::Grid::new("test-grid").show(ui, |ui| {
                    ui.weak("Path:");
                    let text = egui::RichText::new("C:\\Test\\App.exe").size(13.0);
                    let resp = ui.add(egui::Label::new(text).wrap());
                    val_rect.set(resp.rect);
                    selectable_text_context_menu(&resp, "C:\\Test\\App.exe");
                    ui.end_row();
                });
            });
            output.drop_without_applying_deltas();
        };

        // Frame 1: layout
        frame(Vec::new());

        // Frame 2: move pointer over label
        let at = val_rect.get().center();
        frame(vec![egui::Event::PointerMoved(at)]);

        // Frame 3: right click
        frame(vec![
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Secondary,
                pressed: true,
                modifiers: Default::default(),
            },
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Secondary,
                pressed: false,
                modifiers: Default::default(),
            },
        ]);

        // Frame 4: popup sizing pass
        frame(Vec::new());

        assert!(
            ctx.any_popup_open(),
            "right clicking property row opens context menu"
        );
    }

    #[test]
    fn process_properties_uses_process_name_for_title_and_heading() {
        let mut p = ProcessEntry::new(9384, "explorer.exe");
        p.display = "Windows-Explorer".into();
        p.company = Some("Microsoft Corporation".into());

        let proc_name = if !p.name.is_empty() {
            p.name.as_str()
        } else {
            p.shown_name()
        };
        assert_eq!(proc_name, "explorer.exe");
        assert_ne!(proc_name, p.shown_name());
        assert_eq!(p.shown_name(), "Windows-Explorer");

        let title = format!(
            "{} ({}) — {}",
            proc_name,
            p.pid,
            i18n::tr(K::ProcessProperties)
        );
        assert!(title.starts_with("explorer.exe (9384) — "));
        assert!(!title.contains("Windows-Explorer"));

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let snap = tm_core::model::Snapshot::default();
        let sec = ProcessSecuritySummary::default();
        let hist = std::collections::HashMap::new();

        let output = ctx.run_ui(input, |ui| {
            process_properties_general(ui, &snap, &p, &sec, &hist);
        });
        output.drop_without_applying_deltas();
    }

    fn mk_proc(pid: u32, name: &str) -> ProcessEntry {
        ProcessEntry::new(pid, name)
    }
}
