//! Snapshot data model. One `Snapshot` is a fully consistent view of the
//! system produced by a single sampling tick; the UI never mutates it.

use crate::classify::DesktopRoleEvidence;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Monotonic epoch-anchored timestamp in milliseconds (`>= 1`).
///
/// Anchors `SystemTime::now()` once per process and advances strictly with
/// `Instant` so wall-clock adjustments (NTP corrections, manual clock changes,
/// DST shifts) never step snapshot timestamps backward or forward.
pub fn monotonic_epoch_ms() -> u64 {
    use std::sync::OnceLock;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    static ANCHOR: OnceLock<(u64, Instant)> = OnceLock::new();
    let &(epoch_ms, start) = ANCHOR.get_or_init(|| {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| (d.as_millis() as u64).max(1));
        (ms, Instant::now())
    });
    epoch_ms.saturating_add(start.elapsed().as_millis() as u64)
}

/// A single consistent sample of the whole system.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    /// Monotonic epoch-anchored timestamp of this snapshot (ms).
    pub timestamp_ms: u64,
    /// How long the sampling pass took (ms) — useful for diagnostics.
    pub sample_duration_ms: u64,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    pub disks: Vec<DiskInfo>,
    /// Mounted volumes and their formatted capacity, kept separate from
    /// physical disks because one disk can contain several volumes.
    #[serde(default)]
    pub volumes: Vec<VolumeInfo>,
    pub networks: Vec<NetworkInfo>,
    pub gpus: Vec<GpuInfo>,
    pub processes: Vec<ProcessEntry>,
    pub system: SystemMisc,
}

impl Snapshot {
    /// Look up a process by pid (linear scan is fine for a few hundred entries).
    pub fn process(&self, pid: u32) -> Option<&ProcessEntry> {
        self.processes.iter().find(|p| p.pid == pid)
    }

    /// Total system-wide network receive rate in bytes/sec.
    pub fn net_recv_bps(&self) -> f64 {
        self.networks.iter().map(|n| n.recv_bps).sum()
    }

    /// Total system-wide network send rate in bytes/sec.
    pub fn net_sent_bps(&self) -> f64 {
        self.networks.iter().map(|n| n.sent_bps).sum()
    }
}

// ---------------------------------------------------------------- CPU

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CpuInfo {
    pub brand: String,
    pub vendor: String,
    pub architecture: String,
    /// Whether `utilization_pct` and the per-core vectors describe a measured
    /// interval. The first counter-only sample is unavailable, not idle.
    #[serde(default)]
    pub utilization_pct_available: bool,
    /// Aggregate utilization 0..=100 (TM-style, all cores averaged).
    pub utilization_pct: f32,
    /// Utilization per logical processor 0..=100.
    pub per_core_pct: Vec<f32>,
    /// Kernel-mode share per logical processor 0..=100 (Windows; empty when
    /// the platform does not split user/kernel time).
    pub per_core_kernel_pct: Vec<f32>,
    /// Aggregate kernel-mode share 0..=100 (0 = unknown/unavailable).
    pub kernel_pct: f32,
    /// Current average frequency across cores, MHz.
    pub freq_mhz: f32,
    /// Advertised base frequency, MHz (0 = unknown).
    pub freq_base_mhz: f32,
    pub logical_count: usize,
    /// Physical core count across all sockets (0 = unknown).
    pub physical_cores: usize,
    /// Processor packages/sockets (0 = unknown).
    pub sockets: usize,
    /// Total L1 data+inst cache across all cores, KB (0 = unknown).
    pub l1_kb: u64,
    /// Total L2 cache, KB (0 = unknown).
    pub l2_kb: u64,
    /// Total shared L3 cache, KB (0 = unknown).
    pub l3_kb: u64,
    /// "Enabled" / "Disabled" / "Unknown" — hardware virtualization state.
    pub virtualization: String,
    /// Whether the CPU has more than one efficiency class (Intel 12th+ gen,
    /// AMD Zen 4+). False on a uniform CPU — the P/E-core controls stay
    /// hidden there because there is nothing to choose between.
    #[serde(default)]
    pub is_hybrid: bool,
    /// Logical processors on Performance cores (the highest EfficiencyClass).
    /// 0 = unknown or not hybrid.
    #[serde(default)]
    pub p_core_count: usize,
    /// Logical processors on Efficiency cores (every class below the highest).
    /// 0 = unknown or not hybrid.
    #[serde(default)]
    pub e_core_count: usize,
}

// ---------------------------------------------------------------- memory

/// Actual usage of one pagefile / swap device — NOT commit charge.
///
/// Windows reports this from `NtQuerySystemInformation(SystemPageFileInformation)`;
/// Linux from `/proc/swaps`. The commit charge (`commit_used_bytes`) is a
/// different number: it counts pagefile-backed AND RAM-backed committed pages,
/// while this is the physical backing store's own used/total byte counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageFileInfo {
    /// DOS path on Windows ("C:\\pagefile.sys"), device path on Linux
    /// ("/dev/sda2", "/swapfile").
    pub path: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    /// Peak usage since boot, when the platform reports it (Windows does,
    /// Linux does not).
    #[serde(default)]
    pub peak_bytes: Option<u64>,
}

impl PageFileInfo {
    /// Share of this pagefile in use, or `None` while the platform reports no
    /// total (`total_bytes == 0` is its "unreported" signal): an unmeasured
    /// pagefile and a full one must never read the same.
    pub fn used_pct(&self) -> Option<f32> {
        if self.total_bytes == 0 {
            return None;
        }
        let pct = self.used_bytes as f32 / self.total_bytes as f32 * 100.0;
        pct.is_finite().then_some(pct)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryInfo {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    /// OS file cache standing on top of used memory (Windows standby / Linux
    /// cached). 0 = not reported, not an empty cache: macOS reports none and a
    /// kernel without a `Cached` line the same, so the page drops the row
    /// rather than stating a measured zero.
    pub cached_bytes: u64,
    /// Page-list breakdown for the composition bar (Windows
    /// `SystemMemoryListInformation`): modified pages awaiting write-back,
    /// standby pages (the file cache's backing list), and free/zeroed pages.
    /// All three are 0 when the platform does not report them — the bar is
    /// simply not drawn, because a fabricated 0 would claim an empty list.
    pub modified_bytes: u64,
    pub standby_bytes: u64,
    pub free_bytes: u64,
    /// Committed (pagefile-backed + RAM-backed) charge. 0 = not reported, not
    /// an idle commitment: macOS zeroes both fields, and a Linux kernel
    /// without `CommitLimit` leaves the limit at 0 even when `Committed_AS` is
    /// real. The page keys its Committed chart and rows on
    /// `commit_total_bytes > 0`, so the limit is what decides whether either
    /// number is shown.
    pub commit_total_bytes: u64,
    pub commit_used_bytes: u64,
    /// Paged / non-paged kernel pool bytes (Windows `PERFORMANCE_INFORMATION`).
    /// 0 = not reported: no other platform fills them in, and the page drops
    /// the rows instead of claiming empty pools.
    pub paged_pool_bytes: u64,
    pub non_paged_pool_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    /// Whether the platform could enumerate per-pagefile usage at all.
    /// `false` means the query was unavailable (not that there are no
    /// pagefiles): the page renders "—" rather than an empty list.
    #[serde(default)]
    pub page_files_available: bool,
    /// Actual per-pagefile usage (NOT commit charge). Empty when
    /// `page_files_available` is false or when the system has no pagefile.
    #[serde(default)]
    pub page_files: Vec<PageFileInfo>,
    /// Physically installed RAM (SMBIOS), before hardware reservations.
    pub installed_bytes: u64,
    /// Memory reserved by hardware/firmware (installed - usable).
    pub hw_reserved_bytes: u64,
    /// Configured DRAM clock of the fastest populated module, MT/s (0 = unknown).
    pub speed_mts: u32,
    /// Maximum supported module speed, MT/s (0 = unknown).
    pub speed_max_mts: u32,
    /// Populated memory slots / total slots (0 = unknown).
    pub slots_used: u32,
    pub slots_total: u32,
    /// "DIMM" / "SODIMM" / ... of the first populated module (empty = unknown).
    pub form_factor: String,
    /// Module manufacturer of the first populated module (empty = unknown).
    pub manufacturer: String,
    /// Module part number of the first populated module (empty = unknown).
    pub part_number: String,
}

impl MemoryInfo {
    /// Share of RAM in use, or `None` while the platform reports no total
    /// (`total_bytes == 0` is its "unreported" signal): an unmeasured machine
    /// and a full one must never read the same.
    pub fn used_pct(&self) -> Option<f32> {
        if self.total_bytes == 0 {
            return None;
        }
        let pct = self.used_bytes as f32 / self.total_bytes as f32 * 100.0;
        pct.is_finite().then_some(pct)
    }
}

// ---------------------------------------------------------------- disks

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MediaKind {
    #[default]
    Unknown,
    SsdNvme,
    SsdSata,
    /// Generic SSD when the bus type is not distinguishable.
    Ssd,
    Hdd,
    Usb,
    Network,
    Optical,
}

impl MediaKind {
    pub fn label(self) -> &'static str {
        match self {
            MediaKind::Unknown => "",
            MediaKind::SsdNvme => "SSD (NVMe)",
            MediaKind::SsdSata => "SSD (SATA)",
            MediaKind::Ssd => "SSD",
            MediaKind::Hdd => "HDD",
            MediaKind::Usb => "USB",
            MediaKind::Network => "Network drive",
            MediaKind::Optical => "Optical",
        }
    }
}

/// One mounted volume's formatted capacity. Unlike `DiskInfo`, this is
/// per-volume rather than aggregated across a physical disk.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VolumeInfo {
    /// Mount point or volume letter path, used as the stable selection key.
    pub mount: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// One row in the expandable CrystalDiskInfo-style S.M.A.R.T. attribute table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartAttributeRow {
    pub id: u8,
    pub name: &'static str,
    pub raw_value: u64,
    pub decimal: String,
}

/// Optional NVMe / S.M.A.R.T. health telemetry, populated without kernel
/// drivers or administrator rights on NVMe drives via
/// `IOCTL_STORAGE_QUERY_PROPERTY`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskSmartInfo {
    /// Static drive identity fields (re-queried whenever the drive changes).
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub serial: String,
    #[serde(default)]
    pub firmware: String,
    #[serde(default)]
    pub interface_name: String,
    #[serde(default)]
    pub standard: String,
    /// Derived drive health percentage (`100 - percentage_used`), when reported.
    pub health_pct: Option<u8>,
    /// NVMe critical warning bitfield (0 = healthy).
    pub critical_warning: u8,
    pub available_spare_pct: Option<u8>,
    pub available_spare_threshold_pct: Option<u8>,
    pub percentage_used: Option<u8>,
    pub temperature_c: Option<f32>,
    /// Raw NVMe Composite Temperature in Kelvin (`0x02` log bytes 1..3).
    #[serde(default)]
    pub temperature_k: Option<u16>,
    /// Cumulative host reads in data units (`* 512_000` bytes).
    #[serde(default)]
    pub data_units_read: Option<u64>,
    /// Cumulative host writes in data units (`* 512_000` bytes).
    #[serde(default)]
    pub data_units_written: Option<u64>,
    /// Cumulative host reads in bytes (`data_units_read * 512_000`).
    pub total_host_read_bytes: Option<u64>,
    /// Cumulative host writes in bytes (`data_units_written * 512_000`).
    pub total_host_written_bytes: Option<u64>,
    #[serde(default)]
    pub host_read_commands: Option<u64>,
    #[serde(default)]
    pub host_write_commands: Option<u64>,
    #[serde(default)]
    pub controller_busy_minutes: Option<u64>,
    pub power_cycles: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
    pub media_errors: Option<u64>,
    pub error_log_entries: Option<u64>,
}

impl DiskSmartInfo {
    /// Returns true when the drive reported actual health/SMART counters (as
    /// opposed to identity fields alone).
    pub fn has_health_data(&self) -> bool {
        self.health_pct.is_some()
            || self.power_on_hours.is_some()
            || self.total_host_read_bytes.is_some()
            || self.total_host_written_bytes.is_some()
    }

    /// Returns all populated NVMe SMART/Health attributes (`01`..`0F`) for
    /// the expandable table view (hex raw value + decimal representation).
    pub fn nvme_attributes(&self) -> Vec<SmartAttributeRow> {
        let mut rows = Vec::with_capacity(15);
        if self.percentage_used.is_none()
            && self.power_on_hours.is_none()
            && self.data_units_read.is_none()
        {
            return rows;
        }
        rows.push(SmartAttributeRow {
            id: 0x01,
            name: "Critical Warning",
            raw_value: self.critical_warning as u64,
            decimal: crate::format::format_thousands(self.critical_warning as u64),
        });
        if let Some(k) = self.temperature_k {
            let dec = self
                .temperature_c
                .map_or_else(|| format!("{k} K"), |c| format!("{k} K ({c:.0} °C)"));
            rows.push(SmartAttributeRow {
                id: 0x02,
                name: "Composite Temperature",
                raw_value: k as u64,
                decimal: dec,
            });
        }
        if let Some(v) = self.available_spare_pct {
            rows.push(SmartAttributeRow {
                id: 0x03,
                name: "Available Spare",
                raw_value: v as u64,
                decimal: format!("{v} %"),
            });
        }
        if let Some(v) = self.available_spare_threshold_pct {
            rows.push(SmartAttributeRow {
                id: 0x04,
                name: "Available Spare Threshold",
                raw_value: v as u64,
                decimal: format!("{v} %"),
            });
        }
        if let Some(v) = self.percentage_used {
            rows.push(SmartAttributeRow {
                id: 0x05,
                name: "Percentage Used",
                raw_value: v as u64,
                decimal: format!("{v} %"),
            });
        }
        if let Some(v) = self.data_units_read {
            rows.push(SmartAttributeRow {
                id: 0x06,
                name: "Data Units Read",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        if let Some(v) = self.data_units_written {
            rows.push(SmartAttributeRow {
                id: 0x07,
                name: "Data Units Written",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        if let Some(v) = self.host_read_commands {
            rows.push(SmartAttributeRow {
                id: 0x08,
                name: "Host Read Commands",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        if let Some(v) = self.host_write_commands {
            rows.push(SmartAttributeRow {
                id: 0x09,
                name: "Host Write Commands",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        if let Some(v) = self.controller_busy_minutes {
            rows.push(SmartAttributeRow {
                id: 0x0A,
                name: "Controller Busy Time",
                raw_value: v,
                decimal: format!("{} min", crate::format::format_thousands(v)),
            });
        }
        if let Some(v) = self.power_cycles {
            rows.push(SmartAttributeRow {
                id: 0x0B,
                name: "Power Cycles",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        if let Some(v) = self.power_on_hours {
            rows.push(SmartAttributeRow {
                id: 0x0C,
                name: "Power On Hours",
                raw_value: v,
                decimal: format!("{} h", crate::format::format_thousands(v)),
            });
        }
        if let Some(v) = self.unsafe_shutdowns {
            rows.push(SmartAttributeRow {
                id: 0x0D,
                name: "Unsafe Shutdowns",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        if let Some(v) = self.media_errors {
            rows.push(SmartAttributeRow {
                id: 0x0E,
                name: "Media and Data Integrity Errors",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        if let Some(v) = self.error_log_entries {
            rows.push(SmartAttributeRow {
                id: 0x0F,
                name: "Number of Error Information Log Entries",
                raw_value: v,
                decimal: crate::format::format_thousands(v),
            });
        }
        rows
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskInfo {
    /// Stable per-boot identifier, e.g. Windows "0 (C: D:)", Linux "nvme0n1", macOS "disk0".
    pub id: String,
    /// Physical disk number where the platform reports one (Windows
    /// `PhysicalDrive<n>`); the key per-process disk shares refer to.
    #[serde(default)]
    pub number: Option<u32>,
    /// Primary mount point / volume letter path; a disk without a mounted
    /// volume carries its device path instead, so this stays a unique key.
    pub mount: String,
    /// Volume label if any.
    pub label: String,
    pub media: MediaKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
    /// Time spent servicing I/O as fraction of elapsed (0..=100).
    /// `None` where the platform's disk-time counters are not running: an
    /// idle disk and an unmeasured one must never read the same.
    pub active_pct: Option<f32>,
    /// Whether [`Self::read_bps`]/[`Self::write_bps`] describe a measured
    /// interval.
    ///
    /// The two are NOT the same fact as [`Self::active_pct`]: macOS fills its
    /// byte counters from `IOBlockStorageDriver` while leaving `active_pct` at
    /// `None` (it has no busy-time source), so inferring "no measurement" from
    /// the missing percentage hides real throughput. `false` means the rates are
    /// placeholders — no interval yet on a first sample, no counter source on
    /// Windows — and must never be read as an idle disk.
    #[serde(default)]
    pub rates_measured: bool,
    pub read_bps: f64,
    pub write_bps: f64,
    /// Average time requests spend being serviced, ms (0 = unknown).
    pub avg_resp_ms: f32,
    pub total_read_bytes: u64,
    pub total_written_bytes: u64,
    /// Drive model ("Samsung SSD 970 EVO 1TB") where the platform reports
    /// one; empty = unknown.
    #[serde(default)]
    pub model: String,
    /// Mount points / volume paths stored on this disk, for a platform whose
    /// `id` does not already name them (Linux). Empty = none mounted or not
    /// reported.
    #[serde(default)]
    pub volumes: Vec<String>,
    /// Current drive temperature in °C when reported by the platform.
    #[serde(default)]
    pub temperature_c: Option<f32>,
    /// Optional S.M.A.R.T. / NVMe health log attributes.
    #[serde(default)]
    pub smart: Option<DiskSmartInfo>,
}

/// One physical disk's active time spent on one process.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DiskActiveShare {
    /// Physical disk number (`DiskInfo::number`).
    pub disk: u32,
    pub active_pct: f32,
}

// ---------------------------------------------------------------- network

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub name: String,
    /// Human description, e.g. adapter model.
    pub desc: String,
    /// Adapter type hint: "Ethernet", "Wi-Fi", "Loopback", "".
    pub kind: String,
    pub oper_up: bool,
    pub recv_bps: f64,
    pub sent_bps: f64,
    pub total_recv_bytes: u64,
    pub total_sent_bytes: u64,
    /// Negotiated link speed in bits/s (0 = unknown).
    pub link_bps: u64,
    /// SSID for Wi-Fi adapters when discoverable.
    #[serde(default)]
    pub ssid: Option<String>,
    /// Preferred unicast addresses for the adapter when discoverable.
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6: Option<String>,
    /// Native WLAN signal quality in percent (0–100).
    #[serde(default)]
    pub signal_quality_pct: Option<u32>,
    /// Windows refused the location-gated Wi-Fi query (precise-location
    /// consent missing or declined): the SSID/signal fields above are absent
    /// because the OS withheld them, not because there is no connection.
    /// Never inferred — only reported when the query was actually refused.
    #[serde(default)]
    pub wifi_access_denied: bool,
}

// ---------------------------------------------------------------- GPU

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GpuEngine {
    /// Engine name, e.g. "3D", "Copy", "VideoDecode".
    pub name: String,
    pub util_pct: f32,
}

/// One physical GPU engine's time spent on one process.
///
/// Processes time-slice a physical engine, so the shares of every process on
/// one engine add up to that engine's load — which is how the adapter's own
/// utilization is built. A process's `gpu_util_pct` is its busiest share.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GpuEngineShare {
    /// `GpuInfo::id` of the adapter the engine belongs to.
    pub adapter: usize,
    /// Identifies the physical engine on that adapter. Opaque, and only
    /// comparable within ONE snapshot.
    pub engine: u32,
    pub util_pct: f32,
}

/// Load of a GROUP of processes on resources that are shared by time
/// slicing: shares of ONE resource (a GPU engine, a disk) add up across the
/// members, different resources do not, and the busiest resource wins — the
/// same rule the machine total applies, so a group can never exceed it.
#[derive(Debug, Clone)]
struct BusiestShare<K> {
    per_resource: std::collections::HashMap<K, f32>,
    /// Load of members whose backend reports no per-resource breakdown.
    /// Nothing says they shared a resource, so they keep the plain sum.
    unattributed: f32,
    known: bool,
}

impl<K> Default for BusiestShare<K> {
    fn default() -> Self {
        Self {
            per_resource: std::collections::HashMap::new(),
            unattributed: 0.0,
            known: false,
        }
    }
}

impl<K: std::hash::Hash + Eq> BusiestShare<K> {
    fn add(&mut self, own: Option<f32>, shares: impl ExactSizeIterator<Item = (K, f32)>) {
        let Some(own) = own else { return };
        self.known = true;
        if shares.len() == 0 {
            self.unattributed += own;
            return;
        }
        for (resource, pct) in shares {
            *self.per_resource.entry(resource).or_insert(0.0) += pct;
        }
    }

    /// `None` when no member was measured — an unmeasured group is not an
    /// idle one.
    fn pct(&self) -> Option<f32> {
        self.known.then(|| {
            self.per_resource
                .values()
                .copied()
                .fold(self.unattributed, f32::max)
                .clamp(0.0, 100.0)
        })
    }
}

/// GPU utilization of a GROUP of processes (an app family, a user), with the
/// same busiest-engine semantics as one process and one adapter.
///
/// Summing the members' own `gpu_util_pct` is wrong whenever they keep
/// DIFFERENT engines busy: a game at 80 % 3D and a video at 50 % decode
/// leave no engine above 80 %, yet the sum reads 130 % under a machine total
/// of 80 %. Shares of the same engine add up; the busiest engine wins.
#[derive(Debug, Clone, Default)]
pub struct GpuGroupLoad(BusiestShare<(usize, u32)>);

impl GpuGroupLoad {
    pub fn add(&mut self, p: &ProcessEntry) {
        self.0.add(
            p.gpu_util_pct,
            p.gpu_engines
                .iter()
                .map(|share| ((share.adapter, share.engine), share.util_pct)),
        );
    }

    /// `None` when no member was measured.
    pub fn util_pct(&self) -> Option<f32> {
        self.0.pct()
    }
}

/// Disk active time of a GROUP of processes, with the same busiest-disk
/// semantics as one process and the machine total: two members each keeping
/// their own disk 60 % busy leave no disk above 60 %, not 120 %.
#[derive(Debug, Clone, Default)]
pub struct DiskGroupLoad(BusiestShare<u32>);

impl DiskGroupLoad {
    pub fn add(&mut self, p: &ProcessEntry) {
        self.0.add(
            p.disk_active_pct,
            p.disk_active_by_disk
                .iter()
                .map(|share| (share.disk, share.active_pct)),
        );
    }

    /// `None` when no member was measured.
    pub fn active_pct(&self) -> Option<f32> {
        self.0.pct()
    }
}

/// Adapter LUID as exposed by DXGI/PDH — the join key between static adapter
/// discovery and per-engine counter instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct AdapterLuid {
    pub high: i32,
    pub low: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GpuInfo {
    /// Zero-based adapter index.
    pub id: usize,
    pub name: String,
    pub driver_version: String,
    /// Driver release date as UTC Unix epoch seconds (start of day), when known.
    pub driver_date_epoch_s: Option<i64>,
    /// Supported DirectX feature level summary, e.g. `"12 (FL 12.2)"` (empty = unknown).
    pub directx_version: String,
    /// Physical PCI location `(bus, device, function)`, when known.
    pub pci_location: Option<(u32, u32, u32)>,
    /// Whether `util_pct` is a measured sample. A measured idle adapter is
    /// available and has `util_pct == 0`; an adapter with no usable usage
    /// source is unavailable and must not render as an idle zero.
    #[serde(default)]
    pub util_pct_available: bool,
    pub util_pct: f32,
    /// Whether the dedicated-memory used/total fields were measured.
    #[serde(default)]
    pub dedicated_mem_available: bool,
    /// Whether the shared-memory used/total fields were measured.
    #[serde(default)]
    pub shared_mem_available: bool,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    /// Dedicated (VRAM) usage where distinguishable.
    pub dedicated_used_bytes: u64,
    /// Shared/system-memory usage where distinguishable (0 = unknown).
    pub shared_used_bytes: u64,
    /// Shared/system-memory capacity exposed to this adapter (0 = unknown).
    pub shared_total_bytes: u64,
    /// Dedicated/hardware-reserved GPU memory not available to applications (0 = unknown).
    pub hardware_reserved_bytes: u64,
    pub temperature_c: Option<f32>,
    /// LUID of this adapter when known; PDH engine records join on this.
    pub luid: Option<AdapterLuid>,
    /// Measured load per engine TYPE on this adapter, in the shape every
    /// backend must produce: one entry per engine type some source reported
    /// this tick (idle engines included, so the Performance page can chart an
    /// engine that is not busy), busiest first and then by name, at most
    /// [`MAX_GPU_ENGINE_TYPES`] entries. Backends fill it through
    /// [`GpuInfo::normalize_engines`] so Windows (PDH) and Linux (DRM fdinfo /
    /// NVML) feed the same charts and the same \"change graph to\" menu.
    ///
    /// An engine type no source on this platform can measure is ABSENT, never
    /// a zero: the proprietary NVIDIA driver publishes no copy-engine counter
    /// on Linux, and "—" is the honest answer there.
    pub engines: Vec<GpuEngine>,
}

/// How many engine types one adapter may report.
///
/// Every engine type has to survive, not just the busy ones: the Performance
/// page lets the user chart a SPECIFIC engine, and an encoder that is idle
/// right now is exactly the one they are about to ask about. A modern GPU
/// exposes 3D, Compute, Copy, VideoDecode, VideoEncode, VideoProcessing,
/// Security and a couple of vendor engines, so this is a sanity bound against
/// a driver publishing unbounded instance names, not a display limit.
pub const MAX_GPU_ENGINE_TYPES: usize = 16;

impl GpuInfo {
    /// Put [`GpuInfo::engines`] into the shape its documentation promises:
    /// busiest first, then by name (a fully idle adapter keeps a stable order
    /// instead of the map or driver enumeration order), truncated to
    /// [`MAX_GPU_ENGINE_TYPES`].
    ///
    /// Every backend ends its engine merge with this, so `engines[0]` is
    /// always the engine the adapter's own utilization number came from.
    pub fn normalize_engines(&mut self) {
        self.engines.sort_by(|a, b| {
            b.util_pct
                .partial_cmp(&a.util_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.name.cmp(&b.name))
        });
        self.engines.truncate(MAX_GPU_ENGINE_TYPES);
    }
}

// ---------------------------------------------------------------- processes

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ProcCategory {
    #[default]
    App,
    Background,
    System,
    /// Neither window ownership nor an authoritative desktop role could be
    /// observed, so the process cannot be classified without inventing
    /// evidence.
    Unknown,
}

impl ProcCategory {
    pub fn group_label(self) -> &'static str {
        match self {
            ProcCategory::App => "Apps",
            ProcCategory::Background => "Background",
            ProcCategory::System => "System",
            ProcCategory::Unknown => "Unknown",
        }
    }

    /// Sort order of the groups inside the Processes tab (Apps first like Win11 TM).
    pub fn group_rank(self) -> u8 {
        match self {
            ProcCategory::App => 0,
            ProcCategory::Background => 1,
            ProcCategory::System => 2,
            ProcCategory::Unknown => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum ProcStatus {
    #[default]
    Running,
    Suspended,
    /// Not responding (only detectable on some platforms).
    NotResponding,
}

/// Base priority classes as exposed by Windows; other platforms map onto these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum PriorityClass {
    Realtime,
    High,
    AboveNormal,
    #[default]
    Normal,
    BelowNormal,
    Low,
    Unknown,
}

/// UAC virtualization state from the process token (Windows); never inferred
/// or fabricated — `None` means the token could not be queried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UacVirtualization {
    Enabled,
    Disabled,
    NotAllowed,
    #[default]
    Unknown,
}

impl UacVirtualization {
    pub fn label(self) -> &'static str {
        match self {
            // Localized via i18n at the call site; these are stable keys.
            UacVirtualization::Enabled => "Enabled",
            UacVirtualization::Disabled => "Disabled",
            UacVirtualization::NotAllowed => "Not allowed",
            UacVirtualization::Unknown => "Unknown",
        }
    }
}

/// Type of user-mode process minidump to capture.
/// Matches the dump levels offered by System Informer / Process Hacker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum DumpType {
    /// Minimal dump containing thread info and data segments.
    Minimal,
    /// Limited dump containing full memory without handle table or trace metadata.
    Limited,
    /// Standard dump containing full memory, handles, threads, and unloaded modules.
    #[default]
    Normal,
    /// Full dump containing all memory pages, thread contexts, tokens, handles, and auxiliary state.
    Full,
}

impl DumpType {
    pub const ALL: [DumpType; 4] = [
        DumpType::Minimal,
        DumpType::Limited,
        DumpType::Normal,
        DumpType::Full,
    ];
}

/// Options for Windows live kernel memory dumps (`NtSystemDebugControl` /
/// `SysDbgGetLiveKernelDump`), mirroring Windows 11 Task Manager's Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveKernelDumpOptions {
    /// Abort the dump if available RAM is insufficient (default `true`).
    pub abort_if_memory_insufficient: bool,
    /// Include hypervisor memory pages (default `false`).
    pub capture_hypervisor_pages: bool,
    /// Include non-essential hypervisor pages (effective only when
    /// `capture_hypervisor_pages` is enabled; default `false`).
    pub include_non_essential_pages: bool,
    /// Include user-mode memory pages alongside kernel memory (default `false`).
    pub capture_user_pages: bool,
}

impl Default for LiveKernelDumpOptions {
    fn default() -> Self {
        Self {
            abort_if_memory_insufficient: true,
            capture_hypervisor_pages: false,
            include_non_essential_pages: false,
            capture_user_pages: false,
        }
    }
}

/// Progress and cooperative cancellation tracker for long-running process dump operations.
#[derive(Default, Debug)]
pub struct DumpProgressTracker {
    cancel_requested: std::sync::atomic::AtomicBool,
    bytes_written: std::sync::atomic::AtomicU64,
}

impl DumpProgressTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request_cancel(&self) {
        self.cancel_requested
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_requested
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_bytes_written(&self, bytes: u64) {
        self.bytes_written
            .store(bytes, std::sync::atomic::Ordering::Relaxed);
    }
}

/// One visible top-level window of a process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowEntry {
    /// Opaque platform window handle (an `HWND` on Windows). Only valid while
    /// the window exists; actions re-check it belongs to the same process.
    pub handle: u64,
    /// Window title; empty when the window has none.
    pub title: String,
}

/// The logo a packaged application declares for small surfaces (its
/// `Square44x44Logo`), as the image files that suit a dark and a light
/// background. Both are absolute paths of existing files; `light` is the same
/// file as `dark` when the package ships no light-theme variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageLogo {
    pub dark: String,
    pub light: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessEntry {
    pub pid: u32,
    pub ppid: Option<u32>,
    /// Executable base name ("explorer.exe").
    pub name: String,
    /// Friendly display name (description/title when known), falls back to `name`.
    pub display: String,
    /// Publisher/company string when known.
    pub company: Option<String>,
    /// Description metadata when known.
    pub description: Option<String>,
    pub category: ProcCategory,
    /// Authoritative platform desktop-role evidence. `None` means the backend
    /// supplied no such marker (Windows, macOS, or legacy snapshots), so
    /// presentation fallbacks may refine the category. Linux always records
    /// the resolved role, including [`DesktopRoleEvidence::Unknown`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_role: Option<DesktopRoleEvidence>,
    pub status: ProcStatus,
    pub user: Option<String>,
    /// String form of the token user SID ("S-1-5-18"). The unqualified
    /// account name alone cannot distinguish SYSTEM from the service and
    /// package authorities; the SID can.
    #[serde(default)]
    pub user_sid: Option<String>,
    pub session_id: Option<u32>,

    /// CPU utilization normalized to whole-system capacity (TM-style, max
    /// 100), or `None` when the backend could not attribute CPU time to this
    /// process for the sample window. A zero here would claim a measurement
    /// nobody made.
    #[serde(default)]
    pub cpu_pct: Option<f32>,
    /// Resident memory attributed to the process (Private Working Set by default on Windows, RSS on Linux/macOS).
    pub mem_bytes: u64,
    /// Private working set (resident physical memory exclusively used by this process) when measured.
    #[serde(default)]
    pub private_working_set_bytes: Option<u64>,
    /// Total working set (resident memory including shared pages) when available.
    #[serde(default)]
    pub working_set_bytes: Option<u64>,
    /// Private commit charge when available.
    pub commit_bytes: Option<u64>,
    /// Peak resident memory when available.
    pub peak_mem_bytes: Option<u64>,

    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub disk_read_total: u64,
    pub disk_write_total: u64,

    /// Share of the machine's measured disk SERVICE TIME this process caused
    /// in the last window, in percent.
    ///
    /// This is the column that answers "who is making Active time 100 %".
    /// `disk_read_bps`/`disk_write_bps` cannot: they come from the kernel's
    /// per-process I/O byte counters, which count cache hits, named pipes and
    /// sockets, and miss paging I/O entirely — a process reading a cached file
    /// in a loop tops that column while the disk is idle, and a process
    /// thrashing the page file barely appears. Measured from disk events, so
    /// it is `None` (rendered "—") wherever those are unavailable.
    ///
    /// Per DISK: the share of that disk's service time this process caused,
    /// times that disk's own active time; the row is its busiest disk, like
    /// the header is the busiest disk.
    #[serde(default)]
    pub disk_active_pct: Option<f32>,
    /// The disks this process kept busy (non-zero values only); what group
    /// rows aggregate through [`DiskGroupLoad`].
    #[serde(default)]
    pub disk_active_by_disk: Vec<DiskActiveShare>,
    /// Bytes per second this process actually moved to or from a physical
    /// disk, as measured at the disk, not at the file API.
    #[serde(default)]
    pub disk_phys_read_bps: Option<f64>,
    #[serde(default)]
    pub disk_phys_write_bps: Option<f64>,

    /// I/O operations per second (reads + writes + other). Operation COUNT,
    /// not bytes: a disk's active time is driven by how many requests are
    /// outstanding, so a process issuing many small I/Os costs far more disk
    /// time than one streaming the same bytes sequentially.
    #[serde(default)]
    pub io_ops_per_s: Option<f64>,
    /// Hard page faults per second — page faults that had to be served from
    /// disk. They never appear in the I/O byte counters, and on a
    /// memory-pressured machine they are the largest single source of disk
    /// activity.
    #[serde(default)]
    pub hard_faults_per_s: Option<f64>,

    /// Inter-process and control I/O (operations that do not target physical disks,
    /// e.g. named pipes, ALPC, device controls/IOCTLs, sockets).
    #[serde(default)]
    pub io_other_bps: Option<f64>,
    #[serde(default)]
    pub io_other_total: Option<u64>,
    #[serde(default)]
    pub io_read_ops: Option<u64>,
    #[serde(default)]
    pub io_write_ops: Option<u64>,
    #[serde(default)]
    pub io_other_ops: Option<u64>,
    #[serde(default)]
    pub io_read_bytes_delta: Option<u64>,
    #[serde(default)]
    pub io_write_bytes_delta: Option<u64>,
    #[serde(default)]
    pub io_other_bytes_delta: Option<u64>,
    #[serde(default)]
    pub io_read_ops_delta: Option<u64>,
    #[serde(default)]
    pub io_write_ops_delta: Option<u64>,
    #[serde(default)]
    pub io_other_ops_delta: Option<u64>,

    /// Per-process network rates; None where the platform cannot measure them.
    pub net_recv_bps: Option<f64>,
    pub net_sent_bps: Option<f64>,
    pub net_recv_total: Option<u64>,
    pub net_sent_total: Option<u64>,

    pub gpu_util_pct: Option<f32>,
    pub gpu_mem_bytes: Option<u64>,
    /// Dedicated GPU memory used by this process where measurable.
    pub gpu_dedicated_bytes: Option<u64>,
    /// Shared GPU memory used by this process where measurable.
    pub gpu_shared_bytes: Option<u64>,
    /// Dominant GPU engine label, e.g. "GPU 0 - 3D" (never a percentage).
    pub gpu_engine_label: Option<String>,
    /// The engines this process kept busy (non-zero shares only); what
    /// group rows aggregate through [`GpuGroupLoad`].
    #[serde(default)]
    pub gpu_engines: Vec<GpuEngineShare>,

    pub handles: Option<u32>,
    pub threads: Option<u32>,
    /// Page faults delta per second where available.
    pub page_faults_per_s: Option<u32>,

    /// Wall-clock start time in Unix seconds or native-resolution Unix ticks.
    pub start_epoch_s: Option<i64>,
    /// Linux process creation identity in clock ticks since boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_start_ticks: Option<i64>,
    /// Accumulated CPU time in seconds.
    pub cpu_time_s: Option<f64>,
    /// Base priority class.
    pub priority: PriorityClass,

    pub exe_path: Option<PathBuf>,
    pub command_line: Option<String>,
    /// Positive visible/managed-window evidence. `false` is NOT proof of a
    /// windowless process on platforms/coverage modes where ownership is
    /// unknown; `category` carries that distinction (`Unknown`).
    pub has_window: bool,
    /// Topmost process of an app subtree (Task Manager's "Apps" root rows).
    pub app_root: bool,
    /// Stable platform-provided identity shared by one semantic application
    /// family. Linux uses a validated user app scope/service after its
    /// graphical-session gate passes, or a conservative per-process
    /// desktop-launch hint on weak user-session evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_group: Option<String>,
    /// Windows package identity (`GetPackageFullName`) the process runs under.
    /// A packaged process passes it to every child it starts, so it is the
    /// OS's own answer to "which application is this helper part of". `None`
    /// for an unpackaged process and wherever it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_full_name: Option<String>,
    /// Localized name of the packaged application this process runs
    /// ("Notepad++" for the COM surrogate hosting its context-menu handler,
    /// "Search" for SearchHost), as native Task Manager shows it. Set only on
    /// the topmost process of its package in the process tree, so the
    /// helpers inheriting the identity keep their own names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_app_name: Option<String>,
    /// The logo of that application, set wherever `package_app_name` is: the
    /// row native Task Manager names after the app shows the app's icon, not
    /// the host image's (a COM surrogate's generic glyph for Notepad++).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_logo: Option<PackageLogo>,
    /// The visible top-level windows that made this process an App, in
    /// enumeration (z) order. Empty where the platform cannot list windows;
    /// that is not evidence of a windowless process (`has_window` is).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowEntry>,
    /// Runs elevated (admin/root) when determinable.
    pub elevated: Option<bool>,
    /// 32-bit process on a 64-bit OS (Windows WOW64).
    pub wow64: Option<bool>,
    /// Display name(s) of the Windows service(s) this process hosts,
    /// comma-separated ("Windows Update" or "Windows Update, BITS").
    pub service_name: Option<String>,
    /// Windows `IsProcessCritical`. `None` = could not be queried; unknown is
    /// never treated as critical.
    #[serde(default)]
    pub critical: Option<bool>,
    /// Token virtualization state (TokenVirtualizationAllowed/Enabled).
    /// None = could not be queried — never inferred from user name or pid.
    pub uac_virtualization: Option<UacVirtualization>,
    /// Windows EcoQoS / power throttling state (None = unknown).
    pub power_throttled: Option<bool>,
    /// Pseudo-row that does not correspond to an OS process (CPU
    /// attribution helpers like "System interrupts" / "Terminated
    /// processes"). Must never receive destructive process actions.
    pub synthetic: bool,
}

impl ProcessEntry {
    pub fn new(pid: u32, name: impl Into<String>) -> Self {
        let name: String = name.into();
        Self {
            pid,
            display: name.clone(),
            name,
            ..Self::default_entry()
        }
    }

    /// Resident memory shared with other processes (Total Working Set minus Private Working Set).
    /// Returns `None` when either total or private working set was not measured.
    pub fn shared_working_set_bytes(&self) -> Option<u64> {
        let private = self.private_working_set_bytes?;
        self.working_set_bytes.map(|ws| ws.saturating_sub(private))
    }

    fn default_entry() -> Self {
        Self {
            pid: 0,
            ppid: None,
            name: String::new(),
            display: String::new(),
            company: None,
            description: None,
            category: ProcCategory::Background,
            desktop_role: None,
            status: ProcStatus::Running,
            user: None,
            user_sid: None,
            session_id: None,
            cpu_pct: None,
            mem_bytes: 0,
            private_working_set_bytes: None,
            working_set_bytes: None,
            commit_bytes: None,
            peak_mem_bytes: None,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            disk_read_total: 0,
            disk_write_total: 0,
            disk_active_pct: None,
            disk_active_by_disk: Vec::new(),
            disk_phys_read_bps: None,
            disk_phys_write_bps: None,
            io_ops_per_s: None,
            hard_faults_per_s: None,
            io_other_bps: None,
            io_other_total: None,
            io_read_ops: None,
            io_write_ops: None,
            io_other_ops: None,
            io_read_bytes_delta: None,
            io_write_bytes_delta: None,
            io_other_bytes_delta: None,
            io_read_ops_delta: None,
            io_write_ops_delta: None,
            io_other_ops_delta: None,
            net_recv_bps: None,
            net_sent_bps: None,
            net_recv_total: None,
            net_sent_total: None,
            gpu_util_pct: None,
            gpu_mem_bytes: None,
            gpu_dedicated_bytes: None,
            gpu_shared_bytes: None,
            gpu_engine_label: None,
            gpu_engines: Vec::new(),
            handles: None,
            threads: None,
            page_faults_per_s: None,
            start_epoch_s: None,
            boot_start_ticks: None,
            cpu_time_s: None,
            priority: PriorityClass::Unknown,
            exe_path: None,
            command_line: None,
            has_window: false,
            app_root: false,
            app_group: None,
            package_full_name: None,
            package_app_name: None,
            package_logo: None,
            windows: Vec::new(),
            elevated: None,
            wow64: None,
            service_name: None,
            critical: None,
            uac_virtualization: None,
            power_throttled: None,
            synthetic: false,
        }
    }

    /// Name shown in tables.
    pub fn shown_name(&self) -> &str {
        if self.display.is_empty() {
            &self.name
        } else {
            &self.display
        }
    }

    /// Stable creation evidence for process actions and per-process state.
    pub fn creation_identity(&self) -> Option<i64> {
        self.boot_start_ticks.or(self.start_epoch_s)
    }

    pub fn uptime_s(&self, now_epoch_s: i64) -> Option<i64> {
        self.start_epoch_s
            .map(|s| (now_epoch_s - epoch_timestamp_to_unix_seconds(s)).max(0))
    }
}

/// Timestamps above this threshold are encoded as 100-nanosecond ticks since
/// the Unix epoch (`10_000_000` ticks/s, ~year 5138 if interpreted as seconds).
/// Legacy/synthetic fixtures below this threshold represent whole Unix seconds.
pub const HIGH_RES_EPOCH_THRESHOLD: i64 = 100_000_000_000;

/// Scale factor from Unix seconds to the high-resolution creation timestamp unit.
pub const HIGH_RES_TICKS_PER_SECOND: i64 = 10_000_000;

/// Convert a whole-second or 100-ns creation timestamp into whole Unix seconds.
#[inline]
pub fn epoch_timestamp_to_unix_seconds(timestamp: i64) -> i64 {
    if timestamp >= HIGH_RES_EPOCH_THRESHOLD {
        timestamp / HIGH_RES_TICKS_PER_SECOND
    } else {
        timestamp
    }
}

/// Compare two process creation timestamps for PID-reuse verification.
/// High-resolution timestamps (`>= HIGH_RES_EPOCH_THRESHOLD`) must match
/// down to the native tick; mixed or legacy second-precision values compare
/// at whole-second granularity without adding fuzz tolerance.
#[inline]
pub fn creation_timestamps_match(expected: i64, actual: i64) -> bool {
    if expected >= HIGH_RES_EPOCH_THRESHOLD && actual >= HIGH_RES_EPOCH_THRESHOLD {
        expected == actual
    } else {
        epoch_timestamp_to_unix_seconds(expected) == epoch_timestamp_to_unix_seconds(actual)
    }
}

/// Toolhelp reports parent PID as recorded at process creation. After PID reuse, that
/// can point at a process that started LATER than its supposed child. System
/// Informer rejects those links and shows the child as a root; so do we.
/// Unknown timestamps are never treated as evidence — the link stands.
pub fn is_plausible_parent(parent: &ProcessEntry, child: &ProcessEntry) -> bool {
    if let (Some(parent), Some(child)) = (parent.boot_start_ticks, child.boot_start_ticks) {
        return parent <= child;
    }
    parent_start_is_plausible(parent.start_epoch_s, child.start_epoch_s)
}

/// [`is_plausible_parent`] for callers that only hold the two creation times.
pub fn parent_start_is_plausible(parent_start: Option<i64>, child_start: Option<i64>) -> bool {
    match (parent_start, child_start) {
        (Some(parent_start), Some(child_start)) => {
            if parent_start >= HIGH_RES_EPOCH_THRESHOLD && child_start >= HIGH_RES_EPOCH_THRESHOLD {
                parent_start <= child_start
            } else {
                epoch_timestamp_to_unix_seconds(parent_start)
                    <= epoch_timestamp_to_unix_seconds(child_start)
            }
        }
        _ => true,
    }
}

// ---------------------------------------------------------------- misc system

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemMisc {
    pub hostname: String,
    pub os_name: String,
    pub os_version: String,
    /// Kernel version where applicable.
    pub kernel_version: String,
    /// Seconds since boot; `None` when the system does not say.
    pub uptime_s: Option<u64>,
    pub boot_epoch_s: Option<i64>,
    pub process_count: usize,
    pub thread_count: usize,
    pub handle_count: usize,
}

// ---------------------------------------------------------------- platform services

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ServiceStatus {
    Stopped,
    StartPending,
    StopPending,
    Running,
    ContinuePending,
    PausePending,
    Paused,
    #[default]
    Unknown,
}

impl ServiceStatus {
    pub fn label(self) -> &'static str {
        match self {
            ServiceStatus::Stopped => "Stopped",
            ServiceStatus::StartPending => "Starting",
            ServiceStatus::StopPending => "Stopping",
            ServiceStatus::Running => "Running",
            ServiceStatus::ContinuePending => "Resuming",
            ServiceStatus::PausePending => "Pausing",
            ServiceStatus::Paused => "Paused",
            ServiceStatus::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServiceInfo {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub pid: Option<u32>,
    pub status: ServiceStatus,
    pub group: String,
    pub startup_type: String,
    pub account: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StartupImpact {
    #[default]
    Unknown,
    None,
    Low,
    Medium,
    High,
}

impl StartupImpact {
    pub fn label(self) -> &'static str {
        match self {
            StartupImpact::Unknown => "Not measured",
            StartupImpact::None => "None",
            StartupImpact::Low => "Low",
            StartupImpact::Medium => "Medium",
            StartupImpact::High => "High",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartupItem {
    /// Stable id within its location.
    pub id: String,
    pub name: String,
    pub command: String,
    /// Where it comes from, e.g. `HKCU\...\Run`, "Startup folder", autostart dir.
    pub location: String,
    pub publisher: Option<String>,
    pub enabled: bool,
    pub impact: StartupImpact,
}

/// Autostart extensibility-point category for the advanced autoruns view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AutorunCategory {
    /// Run keys and Startup folders (the existing Startup tab list).
    #[default]
    Logon,
    /// Winlogon values: Userinit, Shell, Notify, GinaDLL, UIHost, System.
    Winlogon,
    /// Image File Execution Options (Debugger, GlobalFlag, VerifierDlls, …).
    IFEO,
    /// AppInit_DLLs loaded into every GUI process.
    AppInitDLLs,
    /// KnownDLLs mappings in the session manager.
    KnownDLLs,
    /// LSA authentication/security/notification packages.
    Lsa,
    /// Network provider order.
    NetworkProviders,
    /// Print monitors and print providers.
    PrintMonitors,
    /// Explorer shell extensions: ShellExecuteHooks, ShellServiceObjects, BHOs.
    Explorer,
    /// Task Scheduler tasks (XML definitions under System32\Tasks).
    ScheduledTasks,
    /// Windows services (SCM-registered Win32 services).
    Services,
    /// Kernel drivers (SCM-registered drivers and loaded kernel modules).
    Drivers,
    /// Installable codecs (Drivers32 registry values).
    Codecs,
    /// Winsock layered service providers (Protocol_Catalog9/NameSpace_Catalog5).
    Winsock,
    /// Programs the session manager runs before any service.
    BootExecute,
    /// Permanent WMI event consumers.
    Wmi,
    /// Office add-ins.
    Office,
}

impl AutorunCategory {
    /// Stable string key for settings/serialization and the UI category filter.
    pub fn as_str(self) -> &'static str {
        match self {
            AutorunCategory::Logon => "logon",
            AutorunCategory::Winlogon => "winlogon",
            AutorunCategory::IFEO => "ifeo",
            AutorunCategory::AppInitDLLs => "appinit_dlls",
            AutorunCategory::KnownDLLs => "known_dlls",
            AutorunCategory::Lsa => "lsa",
            AutorunCategory::NetworkProviders => "network_providers",
            AutorunCategory::PrintMonitors => "print_monitors",
            AutorunCategory::Explorer => "explorer",
            AutorunCategory::ScheduledTasks => "scheduled_tasks",
            AutorunCategory::Services => "services",
            AutorunCategory::Drivers => "drivers",
            AutorunCategory::Codecs => "codecs",
            AutorunCategory::Winsock => "winsock",
            AutorunCategory::BootExecute => "boot_execute",
            AutorunCategory::Wmi => "wmi",
            AutorunCategory::Office => "office",
        }
    }

    /// All categories in display order.
    pub const ALL: [AutorunCategory; 17] = [
        AutorunCategory::Logon,
        AutorunCategory::Winlogon,
        AutorunCategory::IFEO,
        AutorunCategory::AppInitDLLs,
        AutorunCategory::KnownDLLs,
        AutorunCategory::Lsa,
        AutorunCategory::NetworkProviders,
        AutorunCategory::PrintMonitors,
        AutorunCategory::Explorer,
        AutorunCategory::ScheduledTasks,
        AutorunCategory::Services,
        AutorunCategory::Drivers,
        AutorunCategory::Codecs,
        AutorunCategory::Winsock,
        AutorunCategory::BootExecute,
        AutorunCategory::Wmi,
        AutorunCategory::Office,
    ];
}

/// Whether an autorun entry can be switched off and on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutorunSwitch {
    #[default]
    Free,
    /// Switching it off can stop devices, the network or the sign-in.
    Risky,
    /// Windows does not start, or TaskMan does not work, without it: it can be
    /// switched on only.
    Required,
    /// Windows protects the list against changes by anybody.
    WindowsOwned,
    /// There is nothing to switch.
    Unswitchable,
}

/// One autostart extensibility-point entry in the advanced autoruns view.
///
/// `signature` is the `SignatureStatus` discriminant as a string
/// (`"Microsoft"`/`"Signed"`/`"Unsigned"`/`"Unknown"`); the platform layer
/// resolves it through `authenticode::verify_file_signature`. Until that is
/// done it is [`AutorunEntry::SIGNATURE_PENDING`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutorunEntry {
    /// Stable id within its location, e.g. `ifeo:HKLM\...\IEFO\app.exe:Debugger`.
    pub id: String,
    pub category: AutorunCategory,
    pub name: String,
    /// Resolved file path behind the entry, when one could be determined.
    pub path: Option<String>,
    /// The raw command or value text as stored.
    pub command: Option<String>,
    pub publisher: Option<String>,
    /// `SignatureStatus` as a string; `"Unknown"` while unverified.
    pub signature: String,
    pub enabled: bool,
    /// Registry key or file path the entry was read from.
    pub location: String,
    pub description: Option<String>,
    #[serde(default)]
    pub switch: AutorunSwitch,
}

impl AutorunEntry {
    /// `signature` of an entry whose image has not been read yet. Different
    /// from `"Unknown"`, which is the result of a check.
    pub const SIGNATURE_PENDING: &str = "Pending";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UserSessionState {
    Active,
    Connected,
    ConnectQuery,
    Shadowing,
    Disconnected,
    Idle,
    Listen,
    Reset,
    Down,
    Init,
    #[default]
    Unknown,
}

impl UserSessionState {
    pub fn label(self) -> &'static str {
        match self {
            UserSessionState::Active => "Active",
            UserSessionState::Connected => "Connected",
            UserSessionState::ConnectQuery => "Connecting",
            UserSessionState::Shadowing => "Shadowing",
            UserSessionState::Disconnected => "Disconnected",
            UserSessionState::Idle => "Idle",
            UserSessionState::Listen => "Listening",
            UserSessionState::Reset => "Resetting",
            UserSessionState::Down => "Down",
            UserSessionState::Init => "Initializing",
            UserSessionState::Unknown => "",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserSession {
    /// Platform session id.
    pub id: u32,
    pub user: String,
    pub domain: Option<String>,
    pub state: UserSessionState,
    pub logon_epoch_s: Option<i64>,
    /// Not filled by any backend and not read by the Users page, whose Memory
    /// column is rolled up from the process table — the only source that can
    /// say "not measured" per window. A zero here is not a measurement.
    pub mem_bytes: u64,
    /// Same state as `mem_bytes`: no backend fills it, nothing renders it.
    pub process_count: usize,
}

/// Why a loaded module is classified as externally influenced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InfluenceReason {
    /// Listed in the AppInit_DLLs registry value.
    AppInitDLL,
    /// Listed in IFEO VerifierDlls for this executable.
    IFEOVerifierDll,
    /// Not in the application's directory tree or any expected system location.
    ExternalDirectory,
    /// The file carries no Authenticode signature.
    Unsigned,
    /// The signature is invalid, or could not be checked.
    SignatureUnverified,
    /// Module starts no threads (classic injected hook/overlay DLL).
    NoOriginThreads,
    /// Resides in a temp directory, AppData, Public, or similar.
    KnownSuspiciousPath,
    /// In the app's directory but shadows a known system DLL name without
    /// being Microsoft-signed (ReShade/Special K/ENB proxy DLL sideloading).
    ProxyDllSideload,
    /// Signed by a non-Microsoft publisher but residing under %SystemRoot%.
    NonMicrosoftSystemDll,
}

/// Provenance classification of a loaded module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModuleProvenance {
    /// Externally injected or otherwise not attributable to the app or OS.
    InjectedOrExternal { reasons: Vec<InfluenceReason> },
    /// In the target's executable directory or subtree, or same AppX package.
    AppOwned,
    /// Under %SystemRoot% (System32, SysWOW64, WinSxS, .NET GAC) and
    /// Microsoft-signed.
    System,
    /// Program Files\\Common Files, GPU driver store, VC++/DirectX/Vulkan
    /// runtime layers shared by many applications.
    SharedRuntime,
}

impl ModuleProvenance {
    /// Whether this provenance marks the module as externally influenced.
    pub fn is_external(&self) -> bool {
        matches!(self, ModuleProvenance::InjectedOrExternal { .. })
    }

    /// The reasons for an external classification, empty for owned modules.
    pub fn reasons(&self) -> &[InfluenceReason] {
        match self {
            ModuleProvenance::InjectedOrExternal { reasons } => reasons,
            _ => &[],
        }
    }
}

/// One module flagged as externally loaded or injected.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InjectedModuleInfo {
    pub name: String,
    pub path: String,
    pub base_address: u64,
    pub size_bytes: u64,
    pub reasons: Vec<InfluenceReason>,
    /// Carries a valid signature, Microsoft's or another publisher's.
    pub signed: bool,
}

/// One Image File Execution Options entry targeting an executable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfeoEntry {
    pub exe_name: String,
    /// The full path the entry is limited to (`UseFilter`/`FilterFullPath`).
    pub filter_path: Option<String>,
    pub debugger: Option<String>,
    pub global_flag: Option<u32>,
    pub verifier_dlls: Option<String>,
    pub mitigation_options: Option<String>,
}

/// The AppInit_DLLs configuration that applies to one process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInitConfig {
    pub dlls: Vec<String>,
    /// Windows ignores the list while Secure Boot is on.
    pub disabled_by_secure_boot: bool,
}

/// Parent process metadata for the Influences page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfluenceParentInfo {
    pub pid: u32,
    pub name: String,
    pub path: Option<String>,
}

/// Debugger attachment evidence for one process. A field is `None` when its
/// query was refused — never a fabricated "not debugged".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebuggerInfo {
    /// `CheckRemoteDebuggerPresent` result.
    pub check_remote_present: Option<bool>,
    /// `NtQueryInformationProcess(ProcessDebugPort)` is not zero.
    pub debug_port: Option<bool>,
    /// The process has a debug object (`ProcessDebugObjectHandle`).
    pub debug_object: Option<bool>,
    /// `NtQueryInformationProcess(ProcessDebugFlags)`: 0 means being debugged.
    pub debug_flags: Option<u32>,
    /// PEB `BeingDebugged` byte read from the target's address space.
    pub peb_being_debugged: Option<bool>,
    /// PEB `NtGlobalFlag` (`0x70` = heap validation flags set by debuggers).
    pub peb_nt_global_flag: Option<u32>,
}

impl DebuggerInfo {
    /// The kernel says a debugger is attached right now.
    pub fn attached(&self) -> bool {
        self.check_remote_present == Some(true)
            || self.debug_port == Some(true)
            || self.debug_object == Some(true)
            || self.debug_flags == Some(0)
    }

    /// Whether the kernel answered at least one attachment query.
    pub fn attachment_known(&self) -> bool {
        self.check_remote_present.is_some()
            || self.debug_port.is_some()
            || self.debug_object.is_some()
            || self.debug_flags.is_some()
    }

    /// Marks in the process's own memory that a debugger leaves behind. The
    /// process can change them, and GlobalFlag settings cause them too.
    pub fn traces(&self) -> bool {
        self.peb_being_debugged == Some(true)
            || self
                .peb_nt_global_flag
                .is_some_and(|flags| flags & 0x70 != 0)
    }
}

/// Threads with an enabled hardware breakpoint (DR0-DR3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareBreakpoints {
    pub threads: Vec<u32>,
    /// Threads whose debug registers could not be read.
    pub unreadable: usize,
}

/// One overlay window drawn on top of the target process's window: a
/// topmost, layered or transparent top-level window whose rectangle overlaps
/// the target's. Catches Discord/Steam/OBS overlays and external ESP cheat
/// overlays that inject no DLL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayWindowInfo {
    pub title: String,
    pub owner_pid: u32,
    pub owner_name: String,
    /// Mouse clicks pass through to the window below.
    pub click_through: bool,
    /// How much of the target's window it covers, in percent.
    pub coverage_pct: u8,
}

/// One thread whose start address lies outside every loaded module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadStartIssue {
    pub tid: u32,
    pub start_address: u64,
}

/// One executable memory region that no loaded module accounts for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnbackedRegionInfo {
    pub base_address: u64,
    pub size_bytes: u64,
    /// Writable and executable at once.
    pub writable: bool,
    /// `MEM_MAPPED` (section injection) rather than `MEM_PRIVATE`.
    pub is_mapped: bool,
    /// Whether an MZ/PE header was found at the region base.
    pub has_pe_header: bool,
    /// The module in whose address range the region lies: the memory that was
    /// loaded from its file has been replaced.
    pub inside_module: Option<String>,
}

/// An executable image that is mapped but missing from the module list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlistedImageInfo {
    pub base_address: u64,
    /// `None` when Windows did not name the file.
    pub path: Option<String>,
}

/// What a walk over the address space found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryScan {
    pub regions: Vec<UnbackedRegionInfo>,
    pub unlisted_images: Vec<UnlistedImageInfo>,
    /// The walk stopped at its limit, so the lists are incomplete.
    pub truncated: bool,
}

/// One place where the code of a system DLL differs from its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodePatchInfo {
    pub module: String,
    pub address: u64,
    /// Nearest exported function at or before the change, with the offset.
    pub function: Option<(String, u32)>,
    pub target: PatchTarget,
}

/// Where a patched piece of code jumps to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PatchTarget {
    /// The change is not a jump this check can follow.
    Unknown,
    /// Into a loaded module, by path.
    Module(String),
    /// Into memory that belongs to no module.
    Outside(u64),
}

/// Result of comparing system DLL code with the files it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodePatchScan {
    pub patches: Vec<CodePatchInfo>,
    pub compared: usize,
    /// DLLs that could not be compared, by name.
    pub skipped: Vec<String>,
    /// More changes were found than are listed.
    pub truncated: bool,
}

/// Another process that holds a handle with memory or thread rights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandleHolderInfo {
    pub pid: u32,
    pub name: String,
    pub path: Option<String>,
    /// Union of the access rights of all its handles to the target.
    pub access: u32,
}

impl HandleHolderInfo {
    /// `PROCESS_CREATE_THREAD | PROCESS_VM_OPERATION | PROCESS_VM_WRITE`.
    const MODIFY: u32 = 0x0002 | 0x0008 | 0x0020;

    /// The holder can change the target, not only read it.
    pub fn can_modify(&self) -> bool {
        self.access & Self::MODIFY != 0
    }
}

/// Who holds handles to a process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandleAudit {
    /// Windows' own signed programs are left out.
    pub holders: Vec<HandleHolderInfo>,
    /// Processes whose handles could not be looked at.
    pub unchecked: usize,
}

/// One registered Vulkan implicit layer: a DLL the Vulkan loader adds to every
/// Vulkan program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VulkanLayerInfo {
    pub name: String,
    pub description: String,
    pub manifest: String,
    /// Absolute path, or the bare name the manifest gives.
    pub library: String,
}

/// SilentProcessExit registry entry for one executable. Windows acts on it
/// only together with IFEO `GlobalFlag & 0x200`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SilentProcessExitInfo {
    pub exe_name: String,
    pub reporting_mode: Option<u32>,
    pub monitor_process: Option<String>,
    pub local_dump_folder: Option<String>,
    pub dump_type: Option<u32>,
}

/// One AppCompatFlags Layers entry: shim flags applied to an executable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppCompatLayerInfo {
    pub exe_path: String,
    pub flags: String,
    /// `true` for the HKCU view, `false` for HKLM.
    pub per_user: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_role_marker_is_serialized_and_defaults_for_legacy_snapshots() {
        let mut process = ProcessEntry::new(42, "app");
        process.desktop_role = Some(DesktopRoleEvidence::Unknown);
        let mut value = serde_json::to_value(&process).expect("serialize process");
        assert_eq!(value["desktop_role"].as_str(), Some("Unknown"));

        value
            .as_object_mut()
            .expect("process object")
            .remove("desktop_role");
        let restored: ProcessEntry =
            serde_json::from_value(value).expect("deserialize legacy process");
        assert_eq!(restored.desktop_role, None);
    }

    #[test]
    fn adapter_engines_are_busiest_first_by_name_then_capped() {
        let engine = |name: &str, util_pct: f32| GpuEngine {
            name: name.to_string(),
            util_pct,
        };
        let mut gpu = GpuInfo {
            engines: vec![
                engine("Copy", 0.0),
                engine("VideoDecode", 40.0),
                engine("3D", 40.0),
                engine("Security", 0.0),
            ],
            ..GpuInfo::default()
        };
        gpu.normalize_engines();
        // Ties break by name, so a fully idle adapter still has an order.
        assert_eq!(
            gpu.engines
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["3D", "VideoDecode", "Copy", "Security"]
        );
        // The busiest entry is the one the adapter's utilization came from.
        assert_eq!(gpu.engines[0].util_pct, 40.0);

        let mut crowded = GpuInfo {
            engines: (0..MAX_GPU_ENGINE_TYPES + 4)
                .map(|index| engine(&format!("Vendor{index:02}"), 1.0))
                .collect(),
            ..GpuInfo::default()
        };
        crowded.normalize_engines();
        assert_eq!(crowded.engines.len(), MAX_GPU_ENGINE_TYPES);
        assert_eq!(crowded.engines[0].name, "Vendor00");

        // An adapter that measured nothing keeps an empty list: no engine is
        // ever invented for it.
        let mut none = GpuInfo::default();
        none.normalize_engines();
        assert!(none.engines.is_empty());
    }

    #[test]
    fn shared_working_set_computes_difference() {
        let mut entry = ProcessEntry::new(100, "test.exe");
        assert_eq!(entry.shared_working_set_bytes(), None);

        // When private working set is unmeasured (e.g. Linux/macOS RSS),
        // shared working set must stay None rather than fabricating 0.
        entry.working_set_bytes = Some(100 * 1024 * 1024);
        entry.mem_bytes = 100 * 1024 * 1024;
        assert_eq!(entry.shared_working_set_bytes(), None);

        entry.private_working_set_bytes = Some(70 * 1024 * 1024);
        entry.mem_bytes = 70 * 1024 * 1024;
        assert_eq!(entry.shared_working_set_bytes(), Some(30 * 1024 * 1024));

        // Saturates at 0 if private WS somehow exceeds total WS (e.g. transient race)
        entry.private_working_set_bytes = Some(120 * 1024 * 1024);
        assert_eq!(entry.shared_working_set_bytes(), Some(0));
    }

    fn gpu_proc(pid: u32, shares: &[(usize, u32, f32)]) -> ProcessEntry {
        let mut p = ProcessEntry::new(pid, "gpu.exe");
        p.gpu_engines = shares
            .iter()
            .map(|&(adapter, engine, util_pct)| GpuEngineShare {
                adapter,
                engine,
                util_pct,
            })
            .collect();
        p.gpu_util_pct = Some(shares.iter().map(|s| s.2).fold(0.0, f32::max));
        p
    }

    /// A group's GPU load is its busiest ENGINE: shares of one engine add up,
    /// different engines do not. Summing the members' own values put a user
    /// row at 130 % under a machine total of 80 %.
    #[test]
    fn gpu_group_load_sums_per_engine_and_takes_the_busiest() {
        let game = gpu_proc(1, &[(0, 0, 80.0)]);
        let video = gpu_proc(2, &[(0, 1, 50.0)]);
        let overlay = gpu_proc(3, &[(0, 0, 5.0), (0, 1, 2.0)]);
        // Same engine index on ANOTHER adapter is another engine.
        let igpu = gpu_proc(4, &[(1, 0, 70.0)]);
        let mut load = GpuGroupLoad::default();
        for p in [&game, &video, &overlay, &igpu] {
            load.add(p);
        }
        assert_eq!(load.util_pct(), Some(85.0));

        // One member alone reproduces that member's own value.
        let mut single = GpuGroupLoad::default();
        single.add(&overlay);
        assert_eq!(single.util_pct(), overlay.gpu_util_pct);

        // Clamped: rounding in the counters can push one engine past 100 %.
        let mut busy = GpuGroupLoad::default();
        busy.add(&gpu_proc(5, &[(0, 0, 60.0)]));
        busy.add(&gpu_proc(6, &[(0, 0, 45.0)]));
        assert_eq!(busy.util_pct(), Some(100.0));
    }

    /// Unmeasured members contribute nothing, an all-unmeasured group stays
    /// unknown, and a measured-idle member makes the group a real zero.
    #[test]
    fn gpu_group_load_keeps_unknown_apart_from_idle() {
        let mut load = GpuGroupLoad::default();
        load.add(&ProcessEntry::new(1, "plain.exe"));
        assert_eq!(load.util_pct(), None);

        let mut idle = ProcessEntry::new(2, "idle.exe");
        idle.gpu_util_pct = Some(0.0);
        load.add(&idle);
        assert_eq!(load.util_pct(), Some(0.0));

        // A backend without an engine breakdown keeps the plain sum.
        let mut a = ProcessEntry::new(3, "a.exe");
        a.gpu_util_pct = Some(10.0);
        let mut b = ProcessEntry::new(4, "b.exe");
        b.gpu_util_pct = Some(15.0);
        load.add(&a);
        load.add(&b);
        assert_eq!(load.util_pct(), Some(25.0));
    }

    /// A group's disk active time is its busiest disk: shares of one disk
    /// add up, different disks do not.
    #[test]
    fn disk_group_load_sums_per_disk_and_takes_the_busiest() {
        let on = |pid, shares: &[(u32, f32)]| {
            let mut p = ProcessEntry::new(pid, "io.exe");
            p.disk_active_by_disk = shares
                .iter()
                .map(|&(disk, active_pct)| DiskActiveShare { disk, active_pct })
                .collect();
            p.disk_active_pct = Some(shares.iter().map(|s| s.1).fold(0.0, f32::max));
            p
        };
        let mut load = DiskGroupLoad::default();
        load.add(&on(1, &[(0, 60.0)]));
        load.add(&on(2, &[(1, 60.0)]));
        assert_eq!(load.active_pct(), Some(60.0), "two disks, not 120 %");
        load.add(&on(3, &[(0, 15.0), (1, 5.0)]));
        assert_eq!(load.active_pct(), Some(75.0));

        let mut unknown = DiskGroupLoad::default();
        unknown.add(&ProcessEntry::new(4, "plain.exe"));
        assert_eq!(unknown.active_pct(), None);
        let mut idle = ProcessEntry::new(5, "idle.exe");
        idle.disk_active_pct = Some(0.0);
        unknown.add(&idle);
        assert_eq!(unknown.active_pct(), Some(0.0));
    }

    #[test]
    fn is_plausible_parent_handles_timestamps() {
        let mut parent = ProcessEntry::new(100, "parent.exe");
        let mut child = ProcessEntry::new(200, "child.exe");

        // Both unknown -> stands
        assert!(is_plausible_parent(&parent, &child));

        // Parent started before child -> plausible
        parent.start_epoch_s = Some(1000);
        child.start_epoch_s = Some(1050);
        assert!(is_plausible_parent(&parent, &child));

        // Simultaneous start -> plausible
        child.start_epoch_s = Some(1000);
        assert!(is_plausible_parent(&parent, &child));

        // Parent started AFTER child -> rejected (PID reuse)
        parent.start_epoch_s = Some(1100);
        assert!(!is_plausible_parent(&parent, &child));
    }

    #[test]
    fn high_res_timestamps_reject_same_second_reuse_and_convert_uptime() {
        let base_s = 1_700_000_000i64;
        let t1 = base_s * super::HIGH_RES_TICKS_PER_SECOND + 100_000;
        let t2 = base_s * super::HIGH_RES_TICKS_PER_SECOND + 200_000;
        assert_eq!(super::epoch_timestamp_to_unix_seconds(base_s), base_s);
        assert_eq!(super::epoch_timestamp_to_unix_seconds(t1), base_s);
        assert!(super::creation_timestamps_match(t1, t1));
        assert!(!super::creation_timestamps_match(t1, t2));
        assert!(super::creation_timestamps_match(base_s, t1));

        let mut p1 = ProcessEntry::new(10, "a.exe");
        p1.start_epoch_s = Some(t1);
        assert_eq!(p1.uptime_s(base_s + 5), Some(5));

        let mut p2 = ProcessEntry::new(20, "b.exe");
        p2.start_epoch_s = Some(t2);
        assert!(is_plausible_parent(&p1, &p2));
        assert!(!is_plausible_parent(&p2, &p1));
    }

    #[test]
    fn monotonic_epoch_ms_is_positive_and_non_decreasing() {
        let a = super::monotonic_epoch_ms();
        let b = super::monotonic_epoch_ms();
        assert!(a > 0);
        assert!(b >= a);
    }

    #[test]
    fn page_file_used_pct_edge_cases() {
        // No total reported -> None (unmeasured, not empty).
        let unknown = PageFileInfo::default();
        assert_eq!(unknown.used_pct(), None);

        // Zero used on a real total -> Some(0.0), a measured idle.
        let idle = PageFileInfo {
            path: "C:\\pagefile.sys".into(),
            total_bytes: 4 * 1024 * 1024 * 1024,
            used_bytes: 0,
            peak_bytes: None,
        };
        assert_eq!(idle.used_pct(), Some(0.0));

        // Half used.
        let half = PageFileInfo {
            path: "C:\\pagefile.sys".into(),
            total_bytes: 4 * 1024 * 1024 * 1024,
            used_bytes: 2 * 1024 * 1024 * 1024,
            peak_bytes: None,
        };
        assert_eq!(half.used_pct(), Some(50.0));

        // Full.
        let full = PageFileInfo {
            path: "C:\\pagefile.sys".into(),
            total_bytes: 1024,
            used_bytes: 1024,
            peak_bytes: None,
        };
        assert_eq!(full.used_pct(), Some(100.0));
    }
}
