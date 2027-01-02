//! User settings persisted as a human-editable `config.ini`.
//!
//! Layout example:
//!
//! ```ini
//! [general]
//! save_config=true
//! theme=dark
//! update_speed=normal
//! window_size=1100x720
//!
//! [columns.processes]
//! name=340
//! cpu=110
//!
//! [columns.details.visible]
//! threads=1
//! uac=0
//!
//! [columns.details.order]
//! order=pid,name,cpu
//! ```
//!
//! Rules:
//! * Unknown sections/keys and invalid values are ignored, so the file stays
//!   forward-compatible and safe to hand-edit.
//! * Persistence goes through [`SettingsWriter`] (a coalescing thread); UI
//!   code must never write synchronously. The `save_config` gate
//!   (**enabled by default**) is applied at the CALL SITE
//!   (`TaskManApp::save_settings`); `save_to`/`save_forced` always write, and
//!   the writer thread additionally skips a snapshot whose text is already
//!   what it wrote last — toggling the autosave switch itself persists
//!   immediately so the choice survives restart (implement.md §17.2).
//! * A legacy `settings.json` from older builds is migrated once when no
//!   usable config.ini exists yet.
//! * Column preferences are keyed by **stable column id** (`[columns.<table>]`
//!   sections); positional `[columns]` entries of old builds are migrated
//!   once through each table's historical hard-coded column order.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::model::PriorityClass;

const MAX_SETTINGS_BYTES: usize = 4 * 1024 * 1024;

/// Test/isolation override (implement.md §23): when set, all config files
/// live under this directory instead of the user profile.
pub fn taskman_config_dir() -> PathBuf {
    std::env::var("TASKMAN_CONFIG_DIR").map_or_else(
        |_| {
            dirs::config_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("taskman")
        },
        PathBuf::from,
    )
}

/// Test/isolation override for data files (app history, logs).
pub fn taskman_data_dir() -> PathBuf {
    std::env::var("TASKMAN_DATA_DIR").map_or_else(
        |_| {
            dirs::data_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("taskman")
        },
        PathBuf::from,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Built-in default accent color (Windows 11 default blue `#0078D4`).
pub const DEFAULT_ACCENT_COLOR: [u8; 3] = [0x00, 0x78, 0xd4];

/// Accent color source for UI highlights and table usage heat-map cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AccentColorMode {
    /// Mirror Windows 11 Task Manager: follow the OS accent color when
    /// available, falling back to [`DEFAULT_ACCENT_COLOR`].
    #[default]
    System,
    /// Use [`Settings::accent_custom_color`] instead of the OS accent color.
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateSpeed {
    /// 500 ms
    High,
    /// 1000 ms (Task Manager default)
    Normal,
    /// 2000 ms
    TwoSeconds,
    /// 4000 ms
    Low,
    Paused,
}

impl UpdateSpeed {
    pub fn interval(self) -> std::time::Duration {
        match self {
            UpdateSpeed::High => std::time::Duration::from_millis(500),
            UpdateSpeed::Normal => std::time::Duration::from_millis(1000),
            UpdateSpeed::TwoSeconds => std::time::Duration::from_millis(2000),
            UpdateSpeed::Low => std::time::Duration::from_millis(4000),
            UpdateSpeed::Paused => std::time::Duration::from_secs(3600),
        }
    }
}

/// How text is drawn.
///
/// Independent of sub-pixel (ClearType) rendering, which depends on the display and the
/// renderer. `tm-ui`'s `configure_text_options` maps each profile to rendering options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextSmoothing {
    /// Thinner strokes than other apps have.
    #[default]
    Sharp,
    /// Like the platform's own text: the display's parameters on Windows, plain blending as in
    /// FreeType with cairo on Linux.
    Standard,
    /// Standard with a wider sub-pixel filter: less colour, softer edges.
    Smooth,
}

/// Preferred rendering backend at the next GUI launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RenderMode {
    #[default]
    #[serde(alias = "Auto", alias = "Software")]
    Cpu,
    D3d12,
    Vulkan,
    Metal,
    #[serde(alias = "Compatibility")]
    OpenGl,
}

/// Row spacing of a list page: airy Win11 spacing (`Normal`) or dense packing
/// (`Compact`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RowDensity {
    Normal,
    #[default]
    Compact,
}

/// Network throughput unit mode for the Windows taskbar monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskbarNetUnit {
    #[default]
    Auto,
    FixedKB,
    FixedMB,
}

/// Text color selection mode for the Windows taskbar monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskbarColorMode {
    #[default]
    Auto,
    Custom,
}

/// When privileged per-file I/O tracing (Windows private `FileIo` ETW / Linux
/// eBPF `vfs_*` trampolines) is kept active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileIoTrackingMode {
    /// Start only while Process Properties -> I/O is open, and stop after 60 s
    /// idle. Lowest background footprint and zero active kernel tracing while
    /// idle or gaming.
    OnDemand,
    /// Keep per-file tracing active for the whole time TaskMan is running
    /// (including when minimized to the tray), and stop it when TaskMan exits.
    #[default]
    WhileRunning,
    /// Keep the core service's per-file trace active from boot, even before
    /// TaskMan is opened.
    Always,
}

/// Persisted sort for one table, keyed by stable table/column identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortPreference {
    pub column: String,
    pub ascending: bool,
}

/// Priority policy applied to future children of an executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode", content = "priority")]
pub enum ChildPriorityPolicy {
    /// Actively enforce the parent's overridden priority, even when the
    /// launcher explicitly resets the child to Normal.
    Inherit,
    /// Actively reset future children to Normal instead of accepting the
    /// priority class Windows copies from the parent by default.
    NoInherit,
    /// Force future children to a specific priority class.
    Override(PriorityClass),
}

/// Which core types of a hybrid CPU a process may run on.
///
/// The mapping from Windows `EfficiencyClass` values to P/E cores is NOT
/// fixed (Intel 12th-14th gen reports E=0/P=1, Meteor Lake adds a third
/// class), so this enum names the intent, never a class number: the platform
/// layer resolves it against the enumerated topology — the highest class is
/// the Performance cores, every lower class counts as Efficiency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreTypePreference {
    /// Default — no restriction; the scheduler picks any core.
    Both,
    /// P-cores only (highest EfficiencyClass).
    Performance,
    /// E-cores only (every class below the highest).
    Efficiency,
    /// Actively pin to all cores (P+E) and opt out of Windows power
    /// throttling. Prevents Windows from relegating minimized/occluded
    /// processes to E-cores.
    ForceAll,
}

/// Core-type policy applied to future children of an executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode", content = "core_type")]
pub enum ChildCoreTypePolicy {
    /// Apply the parent's effective core type to future children.
    Inherit,
    /// Reset future children to Both (unrestricted).
    NoInherit,
    /// Force future children to a specific core type.
    Override(CoreTypePreference),
}

/// Optional policy applied whenever an executable starts. Rules are keyed by
/// normalized full image path, never by PID or bare file name, so unrelated
/// programs cannot accidentally inherit each other's scheduling policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProcessRule {
    pub priority: Option<PriorityClass>,
    pub affinity_mask: Option<u64>,
    #[serde(default)]
    pub child_priority: Option<ChildPriorityPolicy>,
    #[serde(default)]
    pub core_type: Option<CoreTypePreference>,
    #[serde(default)]
    pub child_core_type: Option<ChildCoreTypePolicy>,
}

impl ProcessRule {
    pub fn is_empty(&self) -> bool {
        self.priority.is_none()
            && self.affinity_mask.is_none()
            && self.child_priority.is_none()
            && self.core_type.is_none()
            && self.child_core_type.is_none()
    }
}

/// Stable key used by saved process policies. Windows image paths are case
/// insensitive and may arrive with either slash style across providers.
pub fn process_rule_key(path: &Path) -> String {
    let value = path.to_string_lossy();
    #[cfg(target_os = "windows")]
    {
        value.replace('/', "\\").to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        value.into_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Automatically persist every user-settings change to config.ini.
    pub save_config: bool,
    pub theme: ThemeMode,
    pub update_speed: UpdateSpeed,
    pub always_on_top: bool,
    /// Length of the visible graph window in seconds.
    pub graph_seconds: u32,
    /// UI scale multiplier on top of OS DPI.
    pub ui_zoom: f32,
    /// Remember window size/position between runs.
    pub remember_window: bool,
    pub window_size: [f32; 2],
    /// Task-Manager-style start page used unless a CLI flag overrides it.
    pub default_start_page: String,
    /// Navigation rail collapsed to icons only (hamburger toggle).
    pub sidebar_collapsed: bool,
    /// UI language; `System` follows the OS display language.
    pub language: crate::i18n::LangChoice,
    /// User-resized column widths per table, keyed by stable column id:
    /// `table id -> column id -> width`.
    pub col_widths: BTreeMap<String, BTreeMap<String, f32>>,
    /// Column visibility overrides per table (`table id -> column id -> on`).
    /// Only entries that differ from the table's built-in default visibility
    /// are stored, so columns introduced by later builds keep their designed
    /// default for users who never touched them.
    pub col_visible: BTreeMap<String, BTreeMap<String, bool>>,
    /// User-defined column display order per table (stable column ids).
    /// Absent or empty means the built-in order.
    pub col_order: BTreeMap<String, Vec<String>>,
    /// Sort choice per table, using the same stable column ids as widths.
    pub table_sort: BTreeMap<String, SortPreference>,
    /// Scheduling policies keyed by normalized executable image path.
    pub process_rules: BTreeMap<String, ProcessRule>,
    /// Width of the Performance tab's left card column.
    pub perf_card_width: f32,
    /// Performance CPU graph mode: "overall" | "logical".
    pub cpu_graph_mode: String,
    /// Performance GPU graph mode: `"overall"` (the busiest engine, which is
    /// what the adapter's utilization number means), `"all"` (every engine
    /// overlaid), or a PDH engine-type name such as `"3D"`, `"VideoEncode"`
    /// or `"Compute"`.
    ///
    /// One value for every adapter on purpose: engine names are shared across
    /// adapters, and a mode naming an engine the selected adapter does not
    /// expose falls back to the overall graph rather than showing a flat zero.
    pub gpu_graph_mode: String,
    /// Performance GPU page layout: `true` shows the 2x2 engine graph grid
    /// (default, matching Windows 11 Task Manager); `false` shows the single
    /// utilization graph controlled by `gpu_graph_mode`.
    pub gpu_multi_engine: bool,
    /// Selected engine (or `"overall"` / `"all"`) for each of the 4 panes in
    /// the GPU multi-engine 2x2 grid.
    pub gpu_graph_engines: [String; 4],
    /// Overlay kernel time (darker band) in the CPU graphs.
    pub show_kernel_times: bool,
    /// Show Wi-Fi connection details (SSID, signal strength) on the
    /// Performance network card.
    ///
    /// PRIVACY: Windows treats SSID and signal as precise-location data and
    /// gates the query behind a one-time location consent prompt, so this is
    /// opt-in and OFF by default. OFF means the location-gated API is never
    /// touched, not merely hidden; turning this ON is the explicit user
    /// action at which Windows may show its location permission prompt.
    pub wifi_details: bool,
    /// Performance page: which resource card was open (a `ResourceEntry` key
    /// like `cpu`, `mem`, `disk:C:`, `net:...`, `gpu:0`). An unknown key falls
    /// back to CPU at startup, so a removed adapter cannot break the page.
    pub perf_selected_key: String,
    /// Details page shows the literal parent/child process tree: the Name
    /// column's third sort state (no column ordering at all). There is no
    /// separate tree switch — this IS the sort state, kept here because
    /// `[sort]` stores only a column plus an ascending flag and has no room
    /// for a third value. Superseded `details_tree_view`. This is the default:
    /// while `[sort]` has no entry for the table, nobody has chosen another.
    #[serde(alias = "details_tree_view", alias = "process_tree_view")]
    pub details_tree_hierarchical: bool,
    /// Hide the main window instead of exiting when its close button is used.
    pub close_to_tray: bool,
    /// Register this executable for per-user login startup. The config key
    /// keeps its historical `start_with_windows` name for compatibility.
    pub start_with_windows: bool,
    /// Windows: start with administrator privileges. When this launch is
    /// unelevated, the process re-execs itself elevated (runas/UAC) before
    /// the window opens.
    pub start_elevated: bool,
    /// Glyph anti-aliasing weight. Applies live.
    pub text_smoothing: TextSmoothing,
    /// Rendering path. Read once during startup — the renderer and adapter are
    /// chosen before the window exists — so changing it needs a restart.
    pub render_mode: RenderMode,
    /// Row spacing by table id, only where it is not the default: see
    /// [`Settings::row_density`].
    pub row_spacing: BTreeMap<String, RowDensity>,
    /// Show CPU, RAM, and network usage in the Windows taskbar.
    pub taskbar_monitor_enabled: bool,
    /// Include CPU utilization in the taskbar monitor.
    pub taskbar_show_cpu: bool,
    /// Include RAM utilization in the taskbar monitor.
    pub taskbar_show_ram: bool,
    /// Include network upload/download rate in the taskbar monitor.
    pub taskbar_show_network: bool,
    /// Include free space for selected volumes in the taskbar monitor.
    pub taskbar_show_disk: bool,
    /// Mount points shown by the taskbar monitor, in display order. Empty
    /// means the system volume, selected automatically.
    pub taskbar_disk_volumes: Vec<String>,
    /// Font family name used by the taskbar monitor.
    pub taskbar_font_family: String,
    /// Font size in points used by the taskbar monitor.
    pub taskbar_font_size: f32,
    /// Display network rates in bits/s instead of Bytes/s in the taskbar monitor.
    pub taskbar_net_unit_bits: bool,
    /// Network rate unit selection for the taskbar monitor (`auto`, `kb`, `mb`).
    pub taskbar_net_unit_mode: TaskbarNetUnit,
    /// Taskbar monitor text color mode (`auto` follows Windows taskbar theme).
    pub taskbar_color_mode: TaskbarColorMode,
    /// Custom sRGB text color when `taskbar_color_mode == Custom`.
    pub taskbar_custom_color: [u8; 3],
    /// Lifecycle of privileged per-file I/O tracing (`on_demand`,
    /// `while_running`, or `always`).
    pub file_io_tracking: FileIoTrackingMode,
    /// Startup tab shows the advanced autoruns view (all autostart
    /// extensibility points) instead of the basic Run-key/Startup-folder list.
    pub startup_advanced_view: bool,
    /// Advanced autoruns view: hide entries verified as Microsoft-signed.
    pub autoruns_hide_microsoft: bool,
    /// Advanced autoruns view: hide entries whose image lives under the
    /// Windows directory.
    pub autoruns_hide_windows: bool,
    /// Windows 11: draw the title bar with the Mica material instead of a
    /// solid caption colour. Requires Windows 11 22621+ and the user's
    /// "Transparency effects" setting; ignored elsewhere. Default on.
    pub mica_titlebar: bool,
    /// Windows 11: extend the Mica material to the left navigation sidebar.
    /// Default on.
    pub mica_sidebar: bool,
    /// Windows 11: extend the Mica material to the per-tab page header
    /// (title and command bar) directly below the title bar. Default on.
    pub mica_header: bool,
    /// Windows 11: extend the Mica material to the main content area below
    /// the page header (tables and performance page background). Default off.
    pub mica_content: bool,
    /// Whether UI accents and heat-map cells follow the OS accent color
    /// (`System`, mirroring Windows 11 Task Manager) or use
    /// [`Self::accent_custom_color`] (`Custom`).
    pub accent_color_mode: AccentColorMode,
    /// Custom sRGB accent color when `accent_color_mode == Custom`. Defaults
    /// to [`DEFAULT_ACCENT_COLOR`] (`#0078D4`).
    pub accent_custom_color: [u8; 3],
    /// Options applied when creating a Windows live kernel memory dump on the
    /// System process (PID 4), mirroring Windows 11 Task Manager.
    pub live_kernel_dump: crate::model::LiveKernelDumpOptions,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            save_config: true,
            theme: ThemeMode::System,
            update_speed: UpdateSpeed::Normal,
            always_on_top: false,
            graph_seconds: 60,
            ui_zoom: 1.0,
            remember_window: true,
            window_size: [1100.0, 720.0],
            default_start_page: "processes".into(),
            sidebar_collapsed: false,
            language: Default::default(),
            col_widths: BTreeMap::new(),
            col_visible: BTreeMap::new(),
            col_order: BTreeMap::new(),
            table_sort: BTreeMap::new(),
            process_rules: BTreeMap::new(),
            perf_card_width: 252.0,
            cpu_graph_mode: "overall".into(),
            gpu_graph_mode: "overall".into(),
            gpu_multi_engine: true,
            gpu_graph_engines: [
                "3D".into(),
                "Copy".into(),
                "VideoEncode".into(),
                "VideoDecode".into(),
            ],
            show_kernel_times: false,
            wifi_details: false,
            perf_selected_key: "cpu".into(),
            details_tree_hierarchical: true,
            close_to_tray: false,
            start_with_windows: false,
            start_elevated: false,
            text_smoothing: TextSmoothing::default(),
            render_mode: RenderMode::default(),
            row_spacing: BTreeMap::new(),
            taskbar_monitor_enabled: false,
            taskbar_show_cpu: true,
            taskbar_show_ram: true,
            taskbar_show_network: true,
            taskbar_show_disk: false,
            taskbar_disk_volumes: Vec::new(),
            taskbar_font_family: "Segoe UI".into(),
            taskbar_font_size: 9.0,
            taskbar_net_unit_bits: false,
            taskbar_net_unit_mode: TaskbarNetUnit::Auto,
            taskbar_color_mode: TaskbarColorMode::Auto,
            taskbar_custom_color: [255, 255, 255],
            file_io_tracking: FileIoTrackingMode::default(),
            // The autoruns scanner exists on Windows only.
            startup_advanced_view: cfg!(target_os = "windows"),
            autoruns_hide_microsoft: true,
            autoruns_hide_windows: true,
            mica_titlebar: true,
            mica_sidebar: true,
            mica_header: true,
            mica_content: false,
            accent_color_mode: AccentColorMode::default(),
            accent_custom_color: DEFAULT_ACCENT_COLOR,
            live_kernel_dump: crate::model::LiveKernelDumpOptions::default(),
        }
    }
}

// ------------------------------------------------------------------ INI core

/// Parse INI text into `(section, key) -> value`. Lenient by design:
/// blank lines, comments (`#`, `;`) and malformed lines are skipped;
/// later duplicates win.
fn parse_ini(text: &str) -> BTreeMap<(String, String), String> {
    let mut out = BTreeMap::new();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if !section.is_empty() && !key.is_empty() {
                out.insert((section.clone(), key), unescape_ini(val));
            }
        }
    }
    out
}

/// Escape values that could be mistaken for comments or contain newlines.
fn escape_ini(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace(';', "\\;")
}

fn unescape_ini(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn render_ini(
    body: String,
    columns: &BTreeMap<String, BTreeMap<String, f32>>,
    visible: &BTreeMap<String, BTreeMap<String, bool>>,
    order: &BTreeMap<String, Vec<String>>,
    sort: &BTreeMap<String, SortPreference>,
    row_spacing: &BTreeMap<String, RowDensity>,
    process_rules: &BTreeMap<String, ProcessRule>,
) -> String {
    let mut out = String::with_capacity(512);
    out.push_str("# taskman configuration — edited values apply on the next start.\n");
    out.push_str("# Delete this file to reset all settings to their defaults.\n\n");
    out.push_str(&body);
    for (table, cols) in columns {
        if cols.is_empty() {
            continue;
        }
        out.push_str(&format!("\n[columns.{table}]\n# column id = width px\n"));
        for (col, w) in cols {
            out.push_str(&format!("{}={}\n", escape_ini(col), fmt_width(*w)));
        }
    }
    for (table, cols) in visible {
        if cols.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "\n[columns.{table}.visible]\n# column id = 0 (hidden) | 1 (shown)\n"
        ));
        for (col, on) in cols {
            out.push_str(&format!("{}={}\n", escape_ini(col), i8::from(*on)));
        }
    }
    for (table, ids) in order {
        if ids.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "\n[columns.{table}.order]\norder={}\n",
            escape_ini(&ids.join(","))
        ));
    }
    if !sort.is_empty() {
        out.push_str("\n[sort]\n# table = stable column id, ascending\n");
        for (table, preference) in sort {
            out.push_str(&format!(
                "{}={},{}\n",
                escape_ini(table),
                escape_ini(&preference.column),
                preference.ascending
            ));
        }
    }
    if !row_spacing.is_empty() {
        out.push_str("\n[row_spacing]\n# table = normal | compact (default)\n");
        for (table, density) in row_spacing {
            out.push_str(&format!("{}={}\n", escape_ini(table), density.as_cfg()));
        }
    }
    let rules = process_rules
        .iter()
        .filter(|(_, rule)| !rule.is_empty())
        .collect::<Vec<_>>();
    if !rules.is_empty() {
        out.push_str(
            "\n[process-rules]\n# rule.N = JSON [normalized image path, scheduling policy]\n",
        );
        for (index, (path, rule)) in rules.into_iter().enumerate() {
            if let Ok(record) = serde_json::to_string(&(path, rule)) {
                out.push_str(&format!("rule.{index}={}\n", escape_ini(&record)));
            }
        }
    }
    out
}

// ------------------------------------------------------------- value helpers

/// Read at most `max` bytes from `path`. A larger file is an error rather
/// than an unbounded allocation: config files are user-writable, so a
/// corrupt or hostile file must degrade to defaults, not to an OOM.
fn read_capped(path: &Path, max: usize) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(16 * 1024);
    file.take((max + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} exceeds the {max}-byte limit", path.display()),
        ));
    }
    Ok(bytes)
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_f32(s: &str) -> Option<f32> {
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Widths as compact decimal text ("340", "110.5").
fn fmt_width(w: f32) -> String {
    let s = format!("{w:.1}");
    s.strip_suffix(".0").map(str::to_owned).unwrap_or(s)
}

fn parse_u32(s: &str) -> Option<u32> {
    s.parse::<u32>().ok()
}

fn write_window_size(sz: [f32; 2]) -> String {
    format!("{}x{}", sz[0], sz[1])
}

fn parse_window_size(s: &str) -> Option<[f32; 2]> {
    let (w, h) = s.split_once(['x', 'X'])?;
    let (w, h) = (parse_f32(w.trim())?, parse_f32(h.trim())?);
    Some([w, h])
}

fn parse_widths(s: &str) -> Option<Vec<f32>> {
    let mut out = Vec::new();
    for part in s.split(',') {
        match part.trim().parse::<f32>() {
            Ok(w) if w.is_finite() && w > 0.0 => out.push(w),
            // One bad entry invalidates the whole line; defaults are better
            // than a silently shifted column mapping.
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Historical hard-coded column order per table (pre-ID-schema builds).
/// Used exactly once to migrate positional `[columns]` widths forward.
pub const LEGACY_COLUMN_ORDER: &[(&str, &[&str])] = &[
    (
        "processes",
        &["name", "status", "cpu", "mem", "disk", "net"],
    ),
    (
        "details",
        &[
            "name", "pid", "status", "user", "cpu", "mem", "platform", "elevated", "uac", "gpu",
        ],
    ),
    ("users", &["user", "status", "cpu", "mem", "disk", "net"]),
    ("startup", &["name", "pub", "status", "impact"]),
    ("services", &["name", "pid", "desc", "status", "group"]),
    ("apphistory", &["name", "cpu", "net", "notif"]),
];

/// Migrate one table's positional width list to `(column id, width)` pairs.
/// Extra positional entries beyond the known order are ignored; unknown
/// future ids never break loading (implement.md §25.30).
pub fn migrate_positional_widths(table: &str, widths: &[f32]) -> BTreeMap<String, f32> {
    let mut out = BTreeMap::new();
    if let Some((_, order)) = LEGACY_COLUMN_ORDER.iter().find(|(t, _)| *t == table) {
        for (col, w) in order.iter().zip(widths.iter()) {
            if *w >= 40.0 && *w <= 1200.0 {
                out.insert((*col).to_string(), *w);
            }
        }
    }
    out
}

impl crate::i18n::LangChoice {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::De => "de",
            Self::En => "en",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "system" | "" => Some(Self::System),
            "de" | "german" => Some(Self::De),
            "en" | "english" => Some(Self::En),
            _ => None,
        }
    }
}

impl ThemeMode {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "system" => Some(Self::System),
            "light" | "hell" => Some(Self::Light),
            "dark" | "dunkel" => Some(Self::Dark),
            _ => None,
        }
    }
}

impl AccentColorMode {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Custom => "custom",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(Self::System),
            "custom" | "benutzerdefiniert" => Some(Self::Custom),
            _ => None,
        }
    }
}

impl RenderMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::D3d12 => "D3D12",
            Self::Vulkan => "Vulkan",
            Self::Metal => "Metal",
            Self::OpenGl => "OpenGL",
        }
    }

    fn as_cfg(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::D3d12 => "d3d12",
            Self::Vulkan => "vulkan",
            Self::Metal => "metal",
            Self::OpenGl => "opengl",
        }
    }

    pub fn from_cfg(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cpu" | "auto" | "automatic" | "automatisch" | "software" | "warp" | "false"
            | "off" | "0" | "gpu" | "true" | "on" | "1" => Some(Self::Cpu),
            "d3d12" | "dx12" => Some(Self::D3d12),
            "vulkan" => Some(Self::Vulkan),
            "metal" => Some(Self::Metal),
            "compatibility" | "kompatibilitaet" | "opengl" | "gl" => Some(Self::OpenGl),
            _ => None,
        }
    }
}

impl TextSmoothing {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::Sharp => "sharp",
            Self::Standard => "standard",
            Self::Smooth => "smooth",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "sharp" | "scharf" => Some(Self::Sharp),
            "standard" | "normal" => Some(Self::Standard),
            "smooth" | "weich" => Some(Self::Smooth),
            _ => None,
        }
    }
}

impl UpdateSpeed {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Normal => "normal",
            Self::TwoSeconds => "2s",
            Self::Low => "low",
            Self::Paused => "paused",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "high" => Some(Self::High),
            "normal" => Some(Self::Normal),
            "2s" => Some(Self::TwoSeconds),
            "low" => Some(Self::Low),
            "paused" => Some(Self::Paused),
            _ => None,
        }
    }
}

impl Settings {
    /// Row spacing of the list page with this table id.
    pub fn row_density(&self, table: &str) -> RowDensity {
        self.row_spacing.get(table).copied().unwrap_or_default()
    }

    pub fn set_row_density(&mut self, table: &str, density: RowDensity) {
        if density == RowDensity::default() {
            self.row_spacing.remove(table);
        } else {
            self.row_spacing.insert(table.to_string(), density);
        }
    }
}

impl RowDensity {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Compact => "compact",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "compact" => Some(Self::Compact),
            _ => None,
        }
    }
}

impl TaskbarNetUnit {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::FixedKB => "kb",
            Self::FixedMB => "mb",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "kb" | "fixed_kb" | "kib" => Some(Self::FixedKB),
            "mb" | "fixed_mb" | "mib" => Some(Self::FixedMB),
            _ => None,
        }
    }
}

impl TaskbarColorMode {
    fn as_cfg(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Custom => "custom",
        }
    }
    fn from_cfg(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "system" => Some(Self::Auto),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

impl FileIoTrackingMode {
    pub fn as_cfg(self) -> &'static str {
        match self {
            Self::OnDemand => "on_demand",
            Self::WhileRunning => "while_running",
            Self::Always => "always",
        }
    }
    pub fn from_cfg(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "on_demand" | "ondemand" | "on-demand" | "demand" => Some(Self::OnDemand),
            "while_running" | "whilerunning" | "while-running" | "running" | "session" => {
                Some(Self::WhileRunning)
            }
            "always" | "service" | "boot" => Some(Self::Always),
            _ => None,
        }
    }
}

fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

fn write_hex_rgb(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

// ------------------------------------------------------------------- loading

impl Settings {
    /// Load settings from `path` (or the platform default). A missing file
    /// yields defaults; unparsable values fall back per-key to defaults.
    pub fn load_from(path: &Path) -> Self {
        Self::load_from_checked(path).0
    }

    /// Read `path` and report whether its contents could be used. A file that
    /// is present but unreadable (oversized, corrupt, locked), or readable but
    /// holding no settings at all (empty, zero-filled, a bare BOM, whitespace,
    /// pairs that all sit before the first header), is unusable and does not
    /// stay where it is: one the parse emptied is dropped, one that could not
    /// be read is kept aside. Reporting it unusable lets [`Settings::load`]
    /// still fall back to the legacy JSON settings instead of letting defaults
    /// shadow them.
    ///
    /// One pair under a section header is enough to be usable: a hand-edited
    /// INI legitimately sets a subset of the keys, and every key it omits
    /// keeps its default. A pair before the first header belongs to no section
    /// and is dropped by the parser, so a file with only those still counts as
    /// nothing. Only a file that says nothing is indistinguishable from one
    /// whose write lost its data.
    fn load_from_checked(path: &Path) -> (Self, bool) {
        let bytes = read_capped(path, MAX_SETTINGS_BYTES);
        match bytes {
            Ok(bytes) => {
                // Tolerate a UTF-8 BOM (e.g. files edited with PowerShell).
                let text = String::from_utf8_lossy(&bytes);
                let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                // Parsed once: the emptiness check and the field mapping read
                // the same map, so a large config is not walked twice.
                let kv = parse_ini(text);
                if kv.is_empty() {
                    // Nothing to restore. Reporting this as usable would skip
                    // the JSON migration and let the first autosave of
                    // defaults overwrite what the user actually chose. A file
                    // with bytes in it is as empty as a zero-byte one, so the
                    // parse decides here, not the file size.
                    tracing::warn!(
                        path = %path.display(),
                        bytes = bytes.len(),
                        "settings file holds no settings"
                    );
                    crate::persist::discard_contentless(path, "settings file");
                    (Self::default(), false)
                } else {
                    let s = Self::from_ini_map(&kv);
                    tracing::debug!(path = %path.display(), "settings loaded");
                    (s, true)
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(path = %path.display(), "no settings file; using defaults");
                (Self::default(), false)
            }
            Err(error) => {
                // Present but unusable (oversized, unreadable): keep it so the
                // first autosave cannot overwrite the user's real settings.
                tracing::warn!(path = %path.display(), %error, "settings file unusable");
                crate::persist::set_aside(path, "settings file");
                (Self::default(), false)
            }
        }
    }

    /// Build settings from INI text. Unknown keys/values are ignored and the
    /// corresponding fields keep their defaults.
    pub fn from_ini_text(text: &str) -> Self {
        Self::from_ini_map(&parse_ini(text))
    }

    /// Build settings from an already parsed INI map, so the loader can decide
    /// whether the file holds anything and map its keys from one parse.
    fn from_ini_map(kv: &BTreeMap<(String, String), String>) -> Self {
        let get = |section: &str, key: &str| kv.get(&(section.to_string(), key.to_string()));
        let b = |section: &str, key: &str, dflt: bool| {
            get(section, key)
                .and_then(|v| parse_bool(v))
                .unwrap_or(dflt)
        };

        let mut s = Self::default();
        s.save_config = b("general", "save_config", s.save_config);
        if let Some(v) = get("general", "theme").and_then(|v| ThemeMode::from_cfg(v)) {
            s.theme = v;
        }
        if let Some(v) = get("general", "update_speed").and_then(|v| UpdateSpeed::from_cfg(v)) {
            s.update_speed = v;
        }
        s.always_on_top = b("general", "always_on_top", s.always_on_top);
        if let Some(v) = get("general", "graph_seconds").and_then(|v| parse_u32(v)) {
            s.graph_seconds = v.clamp(10, 600);
        }
        if let Some(v) = get("general", "ui_zoom")
            .and_then(|v| parse_f32(v))
            .filter(|v| *v >= 0.5 && *v <= 3.0)
        {
            s.ui_zoom = v;
        }
        s.remember_window = b("general", "remember_window", s.remember_window);
        s.start_elevated = b("general", "start_elevated", s.start_elevated);
        if let Some(v) = get("general", "window_size").and_then(|v| parse_window_size(v)) {
            s.window_size = [v[0].clamp(200.0, 16384.0), v[1].clamp(150.0, 16384.0)];
        }
        if let Some(v) = get("general", "default_start_page") {
            let page = v.trim().to_ascii_lowercase();
            if matches!(
                page.as_str(),
                "processes"
                    | "performance"
                    | "apphistory"
                    | "startup"
                    | "users"
                    | "details"
                    | "services"
                    | "drivers"
            ) {
                s.default_start_page = page;
            }
        }
        s.sidebar_collapsed = b("general", "sidebar_collapsed", s.sidebar_collapsed);
        if let Some(v) =
            get("general", "language").and_then(|v| crate::i18n::LangChoice::from_cfg(v))
        {
            s.language = v;
        }
        if let Some(v) = get("general", "perf_card_width")
            .and_then(|v| parse_f32(v))
            .filter(|v| *v >= 100.0 && *v <= 2000.0)
        {
            s.perf_card_width = v;
        }
        if let Some(v) = get("general", "cpu_graph_mode") {
            let mode = v.trim().to_ascii_lowercase();
            if mode == "overall" || mode == "logical" {
                s.cpu_graph_mode = mode;
            }
        }
        if let Some(v) = get("general", "gpu_graph_mode") {
            // Engine names come from PDH, so there is no closed set to
            // validate against; bound the length and reject anything with
            // structure instead. Inner spaces are names, not structure: some
            // drivers report engine types such as "High Priority Compute",
            // which used to be reset to "overall" on every restart.
            let mode = v.trim();
            if is_valid_gpu_engine_mode(mode) {
                s.gpu_graph_mode = mode.to_string();
            }
        }
        s.gpu_multi_engine = b("general", "gpu_multi_engine", s.gpu_multi_engine);
        if let Some(v) = get("general", "gpu_graph_engines") {
            let parts: Vec<&str> = v.split(',').map(str::trim).collect();
            if parts.len() == 4 && parts.iter().all(|p| is_valid_gpu_engine_mode(p)) {
                s.gpu_graph_engines = [
                    parts[0].to_string(),
                    parts[1].to_string(),
                    parts[2].to_string(),
                    parts[3].to_string(),
                ];
            }
        }
        s.show_kernel_times = b("general", "show_kernel_times", s.show_kernel_times);
        s.wifi_details = b("general", "wifi_details", s.wifi_details);
        if let Some(v) = get("general", "perf_selected_key") {
            let key = v.trim();
            if !key.is_empty() && key.len() <= 64 {
                s.perf_selected_key = key.to_string();
            }
        }
        // `process_tree_view` was briefly shipped for the Processes page.
        // Preserve that preference while moving the literal tree to Details.
        // `details_tree_view` (and before it `process_tree_view`) was a
        // separate flat/tree switch. The tree is now the Name column's third
        // sort state, so an old file's "tree" preference restores as exactly
        // that rather than being silently dropped.
        //
        // The tree is the default, but "off" used to be, and was written for
        // everybody. Every choice also leaves a `[sort]` entry, so without one
        // the value is no choice.
        s.details_tree_hierarchical = get("sort", "details").is_none()
            || get("general", "details_tree_hierarchical")
                .and_then(|v| parse_bool(v))
                .or_else(|| get("general", "details_tree_view").and_then(|v| parse_bool(v)))
                .or_else(|| get("general", "process_tree_view").and_then(|v| parse_bool(v)))
                .unwrap_or(false);
        s.close_to_tray = b("general", "close_to_tray", s.close_to_tray);
        s.start_with_windows = b("general", "start_with_windows", s.start_with_windows);
        s.startup_advanced_view = b("general", "startup_advanced_view", s.startup_advanced_view);
        s.autoruns_hide_microsoft = b(
            "general",
            "autoruns_hide_microsoft",
            s.autoruns_hide_microsoft,
        );
        s.autoruns_hide_windows = b("general", "autoruns_hide_windows", s.autoruns_hide_windows);
        s.mica_titlebar = b("general", "mica_titlebar", s.mica_titlebar);
        s.mica_sidebar = b("general", "mica_sidebar", s.mica_sidebar);
        s.mica_header = b("general", "mica_header", s.mica_header);
        s.mica_content = b("general", "mica_content", s.mica_content);
        if let Some(v) =
            get("general", "accent_color_mode").and_then(|v| AccentColorMode::from_cfg(v))
        {
            s.accent_color_mode = v;
        }
        if let Some(rgb) = get("general", "accent_custom_color").and_then(|v| parse_hex_rgb(v)) {
            s.accent_custom_color = rgb;
        }
        s.live_kernel_dump.abort_if_memory_insufficient = b(
            "general",
            "live_kernel_dump_abort_low_mem",
            s.live_kernel_dump.abort_if_memory_insufficient,
        );
        s.live_kernel_dump.capture_hypervisor_pages = b(
            "general",
            "live_kernel_dump_hypervisor_pages",
            s.live_kernel_dump.capture_hypervisor_pages,
        );
        s.live_kernel_dump.include_non_essential_pages = b(
            "general",
            "live_kernel_dump_non_essential_pages",
            s.live_kernel_dump.include_non_essential_pages,
        );
        s.live_kernel_dump.capture_user_pages = b(
            "general",
            "live_kernel_dump_user_pages",
            s.live_kernel_dump.capture_user_pages,
        );
        if let Some(v) = get("general", "text_smoothing").and_then(|v| TextSmoothing::from_cfg(v)) {
            s.text_smoothing = v;
        }
        // `gpu_acceleration=off` is accepted as a synonym for the software
        // path so a hand-edited config keeps working.
        if let Some(v) = get("general", "render_mode")
            .and_then(|v| RenderMode::from_cfg(v))
            .or_else(|| get("general", "gpu_acceleration").and_then(|v| RenderMode::from_cfg(v)))
        {
            s.render_mode = v;
        }
        // Until 0.1.47 the spacing had a key per page here. `normal` was a
        // choice on Details, but on Processes it was the default, which was
        // written for everybody: that page follows the new default.
        if let Some(v) = get("general", "details_row_density").and_then(|v| RowDensity::from_cfg(v))
        {
            s.set_row_density("details", v);
        }
        s.taskbar_monitor_enabled = b(
            "general",
            "taskbar_monitor_enabled",
            s.taskbar_monitor_enabled,
        );
        s.taskbar_show_cpu = b("general", "taskbar_show_cpu", s.taskbar_show_cpu);
        s.taskbar_show_ram = b("general", "taskbar_show_ram", s.taskbar_show_ram);
        s.taskbar_show_network = b("general", "taskbar_show_network", s.taskbar_show_network);
        s.taskbar_show_disk = b("general", "taskbar_show_disk", s.taskbar_show_disk);
        if let Some(v) = get("general", "taskbar_disk_volumes") {
            let mut volumes: Vec<String> = Vec::new();
            for volume in v.split(',').map(str::trim).filter(|volume| {
                !volume.is_empty() && volume.len() <= 256 && !volume.chars().any(char::is_control)
            }) {
                if volumes.len() >= 64 {
                    break;
                }
                if !volumes.iter().any(|known| known == volume) {
                    volumes.push(volume.to_string());
                }
            }
            s.taskbar_disk_volumes = volumes;
        } else if let Some(v) = get("general", "taskbar_disk_volume") {
            let volume = v.trim();
            if !volume.is_empty() && volume.len() <= 256 && !volume.chars().any(char::is_control) {
                s.taskbar_disk_volumes = vec![volume.to_string()];
            }
        }
        if let Some(v) = get("general", "taskbar_font_family") {
            let family = v.trim();
            if !family.is_empty() && family.len() <= 64 && !family.chars().any(char::is_control) {
                s.taskbar_font_family = family.to_string();
            }
        }
        if let Some(v) = get("general", "taskbar_font_size").and_then(|v| parse_f32(v)) {
            s.taskbar_font_size = v.clamp(7.0, 18.0);
        }
        s.taskbar_net_unit_bits = b("general", "taskbar_net_unit_bits", s.taskbar_net_unit_bits);
        if let Some(v) =
            get("general", "taskbar_net_unit_mode").and_then(|v| TaskbarNetUnit::from_cfg(v))
        {
            s.taskbar_net_unit_mode = v;
        }
        if let Some(v) =
            get("general", "taskbar_color_mode").and_then(|v| TaskbarColorMode::from_cfg(v))
        {
            s.taskbar_color_mode = v;
        }
        if let Some(rgb) = get("general", "taskbar_custom_color").and_then(|v| parse_hex_rgb(v)) {
            s.taskbar_custom_color = rgb;
        }
        if let Some(v) =
            get("general", "file_io_tracking").and_then(|v| FileIoTrackingMode::from_cfg(v))
        {
            s.file_io_tracking = v;
        }

        // Column preferences, ID-keyed schema: `[columns.<table>]
        // <col>=<width>`, `[columns.<table>.visible] <col>=0|1` and
        // `[columns.<table>.order] order=<col>,<col>,...`. Unknown future
        // column ids are preserved verbatim (harmless) rather than
        // corrupting anything.
        let mut saw_legacy = false;
        for ((section, key), value) in kv {
            if section == "columns" {
                saw_legacy = true;
            } else if section == "row_spacing" {
                if let Some(density) = RowDensity::from_cfg(value) {
                    s.set_row_density(key, density);
                }
            } else if section == "sort" {
                let Some((column, ascending)) = value.rsplit_once(',') else {
                    continue;
                };
                if !column.trim().is_empty()
                    && let Some(ascending) = parse_bool(ascending.trim())
                {
                    s.table_sort.insert(
                        key.clone(),
                        SortPreference {
                            column: column.trim().to_string(),
                            ascending,
                        },
                    );
                }
            } else if section == "process-rules" && key.starts_with("rule.") {
                if let Ok((path, rule)) = serde_json::from_str::<(String, ProcessRule)>(value)
                    && !path.trim().is_empty()
                    && !rule.is_empty()
                {
                    s.process_rules.insert(path, rule);
                }
            } else if let Some(rest) = section.strip_prefix("columns.") {
                match rest.rsplit_once('.') {
                    Some((table, "visible")) => {
                        if let Some(on) = parse_bool(value) {
                            s.col_visible
                                .entry(table.to_string())
                                .or_default()
                                .insert(key.clone(), on);
                        }
                    }
                    Some((table, "order")) => {
                        if key == "order" {
                            let ids: Vec<String> = value
                                .split(',')
                                .map(str::trim)
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned)
                                .collect();
                            if !ids.is_empty() {
                                s.col_order.insert(table.to_string(), ids);
                            }
                        }
                    }
                    // Plain `[columns.<table>]`: widths (a table slug never
                    // contains a dot, so the fallthrough arm is exact).
                    _ => {
                        if rest != "columns"
                            && let Some(w) = parse_f32(value)
                            && (40.0..=1200.0).contains(&w)
                        {
                            s.col_widths
                                .entry(rest.to_string())
                                .or_default()
                                .insert(key.clone(), w);
                        }
                    }
                }
            }
        }

        // One-time migration from the old positional `[columns]` schema.
        if saw_legacy {
            tracing::info!("migrating positional column widths to column-id schema");
            for ((_, table), value) in kv.iter().filter(|((sec, _), _)| sec == "columns") {
                if let Some(widths) = parse_widths(value) {
                    let migrated = migrate_positional_widths(table, &widths);
                    if !migrated.is_empty() {
                        let entry = s.col_widths.entry(table.clone()).or_default();
                        for (id, w) in migrated {
                            entry.entry(id).or_insert(w);
                        }
                    }
                }
            }
            // The legacy sections are dropped from the file on next save.
        }

        // remember_window=false: geometry is neither restored nor persisted.
        if !s.remember_window {
            s.window_size = Settings::default().window_size;
        }
        s
    }

    pub fn load() -> Self {
        Self::load_from_dir(&taskman_config_dir())
    }

    /// Read the settings files in `dir`: `config.ini`, else the legacy
    /// `settings.json` of older builds. An INI that exists but cannot be read,
    /// or that holds no settings at all, is unusable rather than empty, so the
    /// JSON migration still runs and the first autosave cannot replace
    /// JSON-era settings with defaults. When neither source is usable the INI
    /// result (defaults) is returned.
    fn load_from_dir(dir: &Path) -> Self {
        let ini = dir.join("config.ini");
        let (from_ini, ini_usable) = Self::load_from_checked(&ini);
        if ini_usable {
            return from_ini;
        }
        // One-time migration from the legacy JSON settings of older builds.
        let json = dir.join("settings.json");
        if json.exists() {
            let legacy = read_capped(&json, MAX_SETTINGS_BYTES).and_then(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
            });
            match legacy {
                Ok(text) => match serde_json::from_str::<Settings>(&text) {
                    Ok(mut s) => {
                        // Never inherit a stale autosave flag from JSON-era
                        // builds; the field simply didn't exist there.
                        s.save_config = true;
                        tracing::info!(
                            json = %json.display(),
                            ini = %ini.display(),
                            "migrated legacy settings.json; config.ini written on next save"
                        );
                        return s;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "legacy settings.json unreadable; ignoring");
                    }
                },
                Err(e) => tracing::warn!(error = %e, "cannot read legacy settings.json"),
            }
        }
        from_ini
    }

    // --------------------------------------------------------------- saving

    /// The whole `config.ini` text for these settings: the `[general]` block,
    /// then the column, sort, row spacing and rule sections rendered by [`render_ini`].
    fn to_ini_text(&self) -> String {
        let g = &[
            ("save_config", self.save_config.to_string()),
            ("language", self.language.as_cfg().to_string()),
            ("theme", self.theme.as_cfg().to_string()),
            ("update_speed", self.update_speed.as_cfg().to_string()),
            ("always_on_top", self.always_on_top.to_string()),
            ("graph_seconds", self.graph_seconds.to_string()),
            ("ui_zoom", self.ui_zoom.to_string()),
            ("remember_window", self.remember_window.to_string()),
            ("window_size", write_window_size(self.window_size)),
            ("default_start_page", self.default_start_page.clone()),
            ("sidebar_collapsed", self.sidebar_collapsed.to_string()),
            ("perf_card_width", self.perf_card_width.to_string()),
            ("cpu_graph_mode", self.cpu_graph_mode.clone()),
            ("gpu_graph_mode", self.gpu_graph_mode.clone()),
            ("gpu_multi_engine", self.gpu_multi_engine.to_string()),
            ("gpu_graph_engines", self.gpu_graph_engines.join(",")),
            ("show_kernel_times", self.show_kernel_times.to_string()),
            ("wifi_details", self.wifi_details.to_string()),
            (
                "file_io_tracking",
                self.file_io_tracking.as_cfg().to_string(),
            ),
            ("perf_selected_key", self.perf_selected_key.clone()),
            (
                "details_tree_hierarchical",
                self.details_tree_hierarchical.to_string(),
            ),
            ("close_to_tray", self.close_to_tray.to_string()),
            ("start_with_windows", self.start_with_windows.to_string()),
            ("start_elevated", self.start_elevated.to_string()),
            (
                "startup_advanced_view",
                self.startup_advanced_view.to_string(),
            ),
            (
                "autoruns_hide_microsoft",
                self.autoruns_hide_microsoft.to_string(),
            ),
            (
                "autoruns_hide_windows",
                self.autoruns_hide_windows.to_string(),
            ),
            ("mica_titlebar", self.mica_titlebar.to_string()),
            ("mica_sidebar", self.mica_sidebar.to_string()),
            ("mica_header", self.mica_header.to_string()),
            ("mica_content", self.mica_content.to_string()),
            (
                "accent_color_mode",
                self.accent_color_mode.as_cfg().to_string(),
            ),
            (
                "accent_custom_color",
                write_hex_rgb(self.accent_custom_color),
            ),
            (
                "live_kernel_dump_abort_low_mem",
                self.live_kernel_dump
                    .abort_if_memory_insufficient
                    .to_string(),
            ),
            (
                "live_kernel_dump_hypervisor_pages",
                self.live_kernel_dump.capture_hypervisor_pages.to_string(),
            ),
            (
                "live_kernel_dump_non_essential_pages",
                self.live_kernel_dump
                    .include_non_essential_pages
                    .to_string(),
            ),
            (
                "live_kernel_dump_user_pages",
                self.live_kernel_dump.capture_user_pages.to_string(),
            ),
            ("text_smoothing", self.text_smoothing.as_cfg().to_string()),
            ("render_mode", self.render_mode.as_cfg().to_string()),
            (
                "taskbar_monitor_enabled",
                self.taskbar_monitor_enabled.to_string(),
            ),
            ("taskbar_show_cpu", self.taskbar_show_cpu.to_string()),
            ("taskbar_show_ram", self.taskbar_show_ram.to_string()),
            (
                "taskbar_show_network",
                self.taskbar_show_network.to_string(),
            ),
            ("taskbar_show_disk", self.taskbar_show_disk.to_string()),
            ("taskbar_disk_volumes", self.taskbar_disk_volumes.join(",")),
            ("taskbar_font_family", self.taskbar_font_family.clone()),
            ("taskbar_font_size", self.taskbar_font_size.to_string()),
            (
                "taskbar_net_unit_bits",
                self.taskbar_net_unit_bits.to_string(),
            ),
            (
                "taskbar_net_unit_mode",
                self.taskbar_net_unit_mode.as_cfg().to_string(),
            ),
            (
                "taskbar_color_mode",
                self.taskbar_color_mode.as_cfg().to_string(),
            ),
            (
                "taskbar_custom_color",
                write_hex_rgb(self.taskbar_custom_color),
            ),
        ];
        let mut body = String::from("[general]\n");
        for (k, v) in g {
            body.push_str(&format!("{k}={}\n", escape_ini(v)));
        }
        render_ini(
            body,
            &self.col_widths,
            &self.col_visible,
            &self.col_order,
            &self.table_sort,
            &self.row_spacing,
            &self.process_rules,
        )
    }

    /// Write settings to `path` as INI. Always writes, regardless of the
    /// `save_config` switch (used by tests and explicit exports).
    ///
    /// Durable atomic write (implement.md §17.3): same-dir temp file synced
    /// to disk, then renamed over the destination (`crate::persist`).
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let text = self.to_ini_text();
        crate::persist::replace_file(path, "ini.tmp", |out| {
            std::io::Write::write_all(out, text.as_bytes())
        })?;
        tracing::debug!(path = %path.display(), "settings saved");
        Ok(())
    }

    fn default_path() -> Option<PathBuf> {
        if let Some(dir) = test_path_override()
            && let Some(dir) = dir.as_ref()
        {
            return Some(dir.join("config.ini"));
        }
        Some(taskman_config_dir().join("config.ini"))
    }

    /// Direct save that bypasses the autosave gate. Nothing in the GUI calls
    /// it any more — [`SettingsWriter`] owns `config.ini`, and it is the
    /// writer that remembers what it last wrote — so this is the escape hatch
    /// for tests and explicit exports, plus the answer to "write these
    /// settings now, no matter what".
    pub fn save_forced(&self) {
        if let Some(p) = Self::default_path()
            && let Err(e) = self.save_to(&p)
        {
            tracing::warn!(error = %e, "failed to save settings (forced)");
        }
    }
}

fn is_valid_gpu_engine_mode(mode: &str) -> bool {
    !mode.is_empty()
        && mode.len() <= 32
        && mode
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == ' ')
}

static TEST_PATH_OVERRIDE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Tests that flip the process-global path override take this lock so they
/// cannot interleave.
#[cfg(test)]
static TEST_OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn test_path_override() -> Option<std::sync::MutexGuard<'static, Option<PathBuf>>> {
    TEST_PATH_OVERRIDE.lock().ok()
}

/// Redirect [`Settings::save_forced`] / [`Settings::save_to`] for the whole
/// process.
/// Test isolation only — production code must not call this.
#[doc(hidden)]
pub fn set_default_path_override_for_tests(dir: Option<PathBuf>) {
    if let Ok(mut g) = TEST_PATH_OVERRIDE.lock() {
        *g = dir;
    }
}

// ----------------------------------------------------------- settings writer

/// Single serialized settings writer thread (implement.md §17.1).
///
/// UI threads hand over immutable snapshots; the writer coalesces bursts
/// (~250 ms) into one atomic disk write, so a slow disk / antivirus cannot
/// hitch a frame. One thread total — never a thread per setting change.
pub struct SettingsWriter {
    tx: std::sync::mpsc::Sender<WriteMsg>,
    join: Option<std::thread::JoinHandle<()>>,
}

enum WriteMsg {
    /// Autosave write (already gated by the caller).
    Write(std::sync::Arc<Settings>),
    /// Unconditional write that ignores the autosave gate.
    Force(std::sync::Arc<Settings>),
    Flush(std::sync::mpsc::Sender<()>),
    Shutdown,
}

const COALESCE_WINDOW: std::time::Duration = std::time::Duration::from_millis(250);

impl SettingsWriter {
    pub fn start() -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<WriteMsg>();
        let join = std::thread::Builder::new()
            .name("tm-settings-writer".into())
            .spawn(move || settings_writer_loop(rx))
            .map_err(|error| {
                // Without the thread the channel has no receiver: every later
                // enqueue/flush is dropped and nothing reaches the disk, so
                // this failure has to be visible in the log.
                tracing::error!(
                    %error,
                    "cannot start the settings writer thread; settings will not persist"
                );
            })
            .ok();
        Self { tx, join }
    }

    /// Queue an autosave (gating happens at the call site).
    pub fn enqueue(&self, settings: &Settings) {
        let _ = self
            .tx
            .send(WriteMsg::Write(std::sync::Arc::new(settings.clone())));
    }

    /// Queue an unconditional write (bypasses the autosave gate) — used when
    /// the user turns autosave off, presses Reset, or closes the dialog.
    ///
    /// "Unconditional" is about the GATE, not about the disk: the writer still
    /// skips a snapshot whose text is byte-identical to what it wrote last.
    pub fn force(&self, settings: &Settings) {
        let _ = self
            .tx
            .send(WriteMsg::Force(std::sync::Arc::new(settings.clone())));
    }

    /// Blocking flush of everything queued so far (bounded wait).
    pub fn flush(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        if self.tx.send(WriteMsg::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(3));
        }
    }
}

impl Drop for SettingsWriter {
    fn drop(&mut self) {
        let _ = self.tx.send(WriteMsg::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Write `text` to `path` unless it is exactly what this writer last put
/// there, and report whether the disk was touched.
///
/// The comparison is against the text this process last wrote, not against the
/// file: reading `config.ini` back at startup would cost more than the write it
/// saves. A skipped write is worth having because the alternative is a rename
/// plus an fsync — a session that has already saved once would otherwise pay
/// that again for ~2.5 KB of unchanged settings every time it flushes.
fn write_text_if_changed(
    path: &Path,
    text: &str,
    last_written: &mut Option<String>,
) -> std::io::Result<bool> {
    if last_written.as_deref() == Some(text) {
        return Ok(false);
    }
    crate::persist::replace_file(path, "ini.tmp", |out| {
        std::io::Write::write_all(out, text.as_bytes())
    })?;
    *last_written = Some(text.to_string());
    Ok(true)
}

/// Save one snapshot to the default config path, skipping the filesystem when
/// its text is what this writer already wrote. Failures are logged, never
/// fatal: a lost save is bad, a dead writer thread is worse.
fn write_settings_if_changed(settings: &Settings, last_written: &mut Option<String>) {
    let Some(path) = Settings::default_path() else {
        return;
    };
    let text = settings.to_ini_text();
    if let Err(e) = write_text_if_changed(&path, &text, last_written) {
        tracing::warn!(error = %e, "failed to save settings (forced)");
    }
}

fn settings_writer_loop(rx: std::sync::mpsc::Receiver<WriteMsg>) {
    // Newest queued snapshot. Both message kinds drain through the same save
    // path on purpose: the autosave gate is applied at the CALL SITE
    // (`TaskManApp::save_settings`), so a snapshot that reached this queue has
    // already been approved for writing. Re-checking `save_config` here would
    // additionally break the one case that must always persist — the write
    // that records the user turning autosave OFF.
    //
    // `last_written` starts empty on purpose: the first save of a session
    // always writes, so startup never pays for a read of the file just to seed
    // the comparison.
    let mut pending: Option<std::sync::Arc<Settings>> = None;
    let mut last_written: Option<String> = None;
    loop {
        let msg = if pending.is_some() {
            // Coalesce everything arriving within the window.
            match rx.recv_timeout(COALESCE_WINDOW) {
                Ok(m) => m,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(s) = pending.take() {
                        write_settings_if_changed(&s, &mut last_written);
                    }
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            }
        };
        match msg {
            WriteMsg::Write(s) | WriteMsg::Force(s) => pending = Some(s),
            WriteMsg::Flush(reply) => {
                // The reply goes out even when nothing was written: `flush()`
                // blocks on it, and an identical snapshot must not turn into
                // its 3 s timeout.
                if let Some(s) = pending.take() {
                    write_settings_if_changed(&s, &mut last_written);
                }
                let _ = reply.send(());
            }
            WriteMsg::Shutdown => {
                if let Some(s) = pending.take() {
                    write_settings_if_changed(&s, &mut last_written);
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn render_mode_round_trips_and_migrates_legacy_preferences() {
        for mode in [
            RenderMode::Cpu,
            RenderMode::D3d12,
            RenderMode::Vulkan,
            RenderMode::Metal,
        ] {
            assert_eq!(RenderMode::from_cfg(mode.as_cfg()), Some(mode));
        }
        for old in ["auto", "software", "off", "on"] {
            assert_eq!(RenderMode::from_cfg(old), Some(RenderMode::Cpu));
        }
        let s = Settings::from_ini_text("[general]\ngpu_acceleration=off\nrender_mode=vulkan\n");
        assert_eq!(s.render_mode, RenderMode::Vulkan);
        let legacy = Settings::from_ini_text("[general]\nrender_mode=compatibility\n");
        assert_eq!(legacy.render_mode, RenderMode::OpenGl);
        assert_eq!(Settings::default().render_mode, RenderMode::Cpu);
    }

    /// The Performance page's selected resource card survives a restart; a
    /// stale or malformed key falls back to the default instead of breaking
    /// the page (the UI additionally falls back when the key is unknown).
    #[test]
    fn perf_selected_key_round_trips_and_rejects_junk() {
        assert_eq!(Settings::default().perf_selected_key, "cpu");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        let s = Settings {
            perf_selected_key: "gpu:0".into(),
            ..Settings::default()
        };
        s.save_to(&path).unwrap();
        assert_eq!(
            Settings::load_from(&path).perf_selected_key,
            "gpu:0",
            "the selected Performance card must survive a save/load round trip"
        );
        // Empty and oversized keys are ignored, not stored.
        for junk in ["", "   "] {
            let ini = format!(
                "[general]
perf_selected_key={junk}
"
            );
            assert_eq!(Settings::from_ini_text(&ini).perf_selected_key, "cpu");
        }
        let long = "x".repeat(65);
        let ini = format!(
            "[general]
perf_selected_key={long}
"
        );
        assert_eq!(Settings::from_ini_text(&ini).perf_selected_key, "cpu");
    }

    #[test]
    fn gpu_multi_engine_and_slot_engines_round_trip_and_reject_junk() {
        let def = Settings::default();
        assert!(def.gpu_multi_engine);
        assert_eq!(
            def.gpu_graph_engines,
            ["3D", "Copy", "VideoEncode", "VideoDecode"]
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        let s = Settings {
            gpu_multi_engine: false,
            gpu_graph_engines: [
                "3D".into(),
                "High Priority Compute".into(),
                "JPEG_Decode_0".into(),
                "overall".into(),
            ],
            ..Settings::default()
        };
        s.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path);
        assert!(!loaded.gpu_multi_engine);
        assert_eq!(loaded.gpu_graph_engines, s.gpu_graph_engines);

        // Wrong slot count or invalid characters fall back to defaults.
        for bad in [
            "3D,Copy,VideoEncode",
            "3D,Copy,VideoEncode,VideoDecode,Compute",
            "3D,,VideoEncode,VideoDecode",
            "3D,Copy,bad=engine,VideoDecode",
        ] {
            let ini = format!("[general]\ngpu_graph_engines={bad}\n");
            assert_eq!(
                Settings::from_ini_text(&ini).gpu_graph_engines,
                def.gpu_graph_engines
            );
        }
    }

    #[test]
    fn text_smoothing_round_trips_and_defaults_to_sharp() {
        for mode in [
            TextSmoothing::Sharp,
            TextSmoothing::Standard,
            TextSmoothing::Smooth,
        ] {
            assert_eq!(TextSmoothing::from_cfg(mode.as_cfg()), Some(mode));
        }
        assert_eq!(Settings::default().text_smoothing, TextSmoothing::Sharp);
        let s = Settings::from_ini_text(
            "[general]
text_smoothing=smooth
",
        );
        assert_eq!(s.text_smoothing, TextSmoothing::Smooth);
        // Unknown values never corrupt the setting.
        let s = Settings::from_ini_text(
            "[general]
text_smoothing=banana
",
        );
        assert_eq!(s.text_smoothing, TextSmoothing::Sharp);
    }
    use super::*;

    #[test]
    fn ini_roundtrip_preserves_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("config.ini");
        let mut s = Settings {
            theme: ThemeMode::Dark,
            update_speed: UpdateSpeed::High,
            graph_seconds: 120,
            ui_zoom: 1.25,
            window_size: [800.0, 600.0],
            ..Settings::default()
        };
        s.save_config = false;
        s.always_on_top = true;
        s.remember_window = true;
        s.sidebar_collapsed = true;
        s.language = crate::i18n::LangChoice::De;
        s.perf_card_width = 300.5;
        s.cpu_graph_mode = "logical".into();
        s.show_kernel_times = true;
        s.wifi_details = true;
        s.file_io_tracking = FileIoTrackingMode::Always;
        s.perf_selected_key = "gpu:0".into();
        s.details_tree_hierarchical = true;
        s.close_to_tray = true;
        s.start_with_windows = true;
        s.start_elevated = true;
        s.set_row_density("users", RowDensity::Normal);
        s.set_row_density("details", RowDensity::Normal);
        s.col_widths.insert(
            "processes".into(),
            BTreeMap::from([("name".into(), 340.0), ("cpu".into(), 110.5)]),
        );
        s.col_widths
            .insert("details".into(), BTreeMap::from([("pid".into(), 80.0)]));
        s.col_visible.insert(
            "details".into(),
            BTreeMap::from([("threads".into(), true), ("uac".into(), false)]),
        );
        s.col_order.insert(
            "details".into(),
            vec!["pid".into(), "name".into(), "cpu".into()],
        );
        s.table_sort.insert(
            "details".into(),
            SortPreference {
                column: "cpu".into(),
                ascending: false,
            },
        );
        s.process_rules.insert(
            process_rule_key(Path::new(r"C:\Program Files\Example\worker.exe")),
            ProcessRule {
                priority: Some(PriorityClass::AboveNormal),
                affinity_mask: Some(0x35),
                child_priority: Some(ChildPriorityPolicy::Override(PriorityClass::Low)),
                core_type: Some(CoreTypePreference::Performance),
                child_core_type: Some(ChildCoreTypePolicy::Override(
                    CoreTypePreference::Efficiency,
                )),
            },
        );

        s.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!(loaded, s);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.ini");
        assert_eq!(Settings::load_from(&path), Settings::default());
    }

    /// Privacy default: the SSID/signal collection is the one place TaskMan
    /// touches a Windows location-gated API, so it must start OFF — OFF
    /// meaning "never query", not "query but hide". A config file that never
    /// mentions the key keeps it off too.
    #[test]
    fn wifi_details_is_opt_in_and_defaults_off() {
        assert!(!Settings::default().wifi_details);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        std::fs::write(&path, "[general]\nshow_kernel_times=true\n").unwrap();
        assert!(!Settings::load_from(&path).wifi_details);
    }

    #[test]
    fn file_io_tracking_mode_defaults_and_round_trips() {
        assert_eq!(
            Settings::default().file_io_tracking,
            FileIoTrackingMode::WhileRunning
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        for mode in [
            FileIoTrackingMode::OnDemand,
            FileIoTrackingMode::WhileRunning,
            FileIoTrackingMode::Always,
        ] {
            let s = Settings {
                file_io_tracking: mode,
                ..Settings::default()
            };
            s.save_to(&path).unwrap();
            assert_eq!(Settings::load_from(&path).file_io_tracking, mode);
        }
        // Unknown values fall back to default rather than corrupting load.
        std::fs::write(&path, "[general]\nfile_io_tracking=bogus\n").unwrap();
        assert_eq!(
            Settings::load_from(&path).file_io_tracking,
            FileIoTrackingMode::WhileRunning
        );
    }

    #[test]
    fn oversized_settings_fail_closed_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        std::fs::write(&path, vec![b'x'; MAX_SETTINGS_BYTES + 1]).unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        // ...and the unusable file is kept aside, so the first autosave of
        // those defaults cannot destroy what it held.
        assert!(!path.exists());
        assert_eq!(
            std::fs::metadata(dir.path().join("config.ini.bad"))
                .unwrap()
                .len(),
            (MAX_SETTINGS_BYTES + 1) as u64
        );
    }

    /// A successful legacy migration must survive an INI that exists but is
    /// unusable. Returning defaults there would let the first autosave write
    /// them into config.ini and shadow the user's JSON-era settings forever.
    #[test]
    fn unusable_ini_still_migrates_the_legacy_json_settings() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"Dark","update_speed":"High","graph_seconds":90}"#,
        )
        .unwrap();
        let path = dir.path().join("config.ini");
        std::fs::write(&path, vec![b'x'; MAX_SETTINGS_BYTES + 1]).unwrap();

        let loaded = Settings::load_from_dir(dir.path());

        // The JSON values, not the defaults (System/Normal/60).
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.update_speed, UpdateSpeed::High);
        assert_eq!(loaded.graph_seconds, 90);
        // The unusable INI is still kept aside instead of being overwritten.
        assert!(!path.exists());
        assert_eq!(
            std::fs::metadata(dir.path().join("config.ini.bad"))
                .unwrap()
                .len(),
            (MAX_SETTINGS_BYTES + 1) as u64
        );
    }

    /// An empty config.ini is readable, which used to be mistaken for usable:
    /// the JSON migration was skipped and the next autosave wrote defaults
    /// over the user's JSON-era settings. It holds nothing, so it is unusable
    /// like any other failed write, and it is dropped instead of being kept
    /// aside: an empty file must never land on a `.bad` that still holds
    /// settings.
    #[test]
    fn empty_ini_still_migrates_the_legacy_json_settings() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"Dark","update_speed":"High","graph_seconds":90}"#,
        )
        .unwrap();
        let path = dir.path().join("config.ini");
        std::fs::write(&path, b"").unwrap();

        let loaded = Settings::load_from_dir(dir.path());

        // The JSON values, not the defaults (System/Normal/60).
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.update_speed, UpdateSpeed::High);
        assert_eq!(loaded.graph_seconds, 90);
        // Dropped instead of being left for the first autosave to overwrite.
        assert!(!path.exists());
        assert!(
            !dir.path().join("config.ini.bad").exists(),
            "an empty file holds nothing worth keeping aside"
        );
    }

    /// The aside copy is the user's last recoverable settings, so an empty
    /// config.ini must not replace it — that was the data loss this guards.
    #[test]
    fn an_empty_ini_does_not_replace_an_existing_aside_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        let aside = dir.path().join("config.ini.bad");
        let recoverable = "[general]\ntheme=dark\nupdate_speed=high\n";
        std::fs::write(&aside, recoverable).unwrap();
        std::fs::write(&path, b"").unwrap();

        let (loaded, usable) = Settings::load_from_checked(&path);

        assert_eq!(loaded, Settings::default());
        assert!(!usable, "a file that holds no settings is not usable");
        assert!(!path.exists(), "the empty INI must leave the load path");
        assert_eq!(
            std::fs::read_to_string(&aside).unwrap(),
            recoverable,
            "an empty INI must not clobber the recoverable copy"
        );
    }

    /// The other half of the same rule, and the harder one: "holds no
    /// settings" is not "is zero bytes". A power loss can leave a NUL-filled
    /// config.ini, an editor a bare BOM or whitespace, and a file whose pairs
    /// all sit before the first header carries nothing the parser keeps. Each
    /// still parses to nothing, so none may take the `.bad` name.
    #[test]
    fn a_contentless_ini_never_replaces_an_existing_aside_copy() {
        let recoverable = "[general]\ntheme=dark\nupdate_speed=high\n";
        let cases: [(&str, Vec<u8>); 4] = [
            ("nul-filled", vec![0u8; 512]),
            ("bom-only", "\u{feff}".as_bytes().to_vec()),
            ("whitespace-only", b" \r\n\t\r\n\n".to_vec()),
            // `theme` and `update_speed` before any header belong to no
            // section, so the parser drops them and the file says nothing.
            (
                "pairs-before-the-first-header",
                b"theme=dark\nupdate_speed=high\n".to_vec(),
            ),
        ];
        for (name, contents) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.ini");
            let aside = dir.path().join("config.ini.bad");
            std::fs::write(&aside, recoverable).unwrap();
            std::fs::write(&path, &contents).unwrap();

            let (loaded, usable) = Settings::load_from_checked(&path);

            assert_eq!(loaded, Settings::default(), "{name}");
            assert!(
                !usable,
                "{name}: a file that holds no settings is not usable"
            );
            assert!(
                !path.exists(),
                "{name}: the contentless INI must leave the load path"
            );
            assert_eq!(
                std::fs::read_to_string(&aside).unwrap(),
                recoverable,
                "{name}: a file that says nothing must not clobber the recoverable copy"
            );
        }
    }

    /// The same bytes, one pair later: a pair under a header makes the file
    /// real, so nothing is dropped and no aside copy is touched.
    #[test]
    fn one_pair_after_the_header_makes_the_file_usable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        let aside = dir.path().join("config.ini.bad");
        std::fs::write(&aside, "stale").unwrap();
        std::fs::write(&path, "theme=dark\n[general]\nupdate_speed=low\n").unwrap();

        let (loaded, usable) = Settings::load_from_checked(&path);

        assert!(usable, "a pair under a section is a real setting");
        assert_eq!(loaded.update_speed, UpdateSpeed::Low);
        assert_eq!(
            loaded.theme,
            Settings::default().theme,
            "the pair before the header belongs to no section"
        );
        assert!(
            path.exists(),
            "a usable INI stays where the next save writes it"
        );
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "stale");
    }

    /// A non-empty unusable INI is real data, so it still takes the aside
    /// name: the newest recoverable file wins, without versioning.
    #[test]
    fn a_non_empty_unusable_ini_replaces_the_aside_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        let aside = dir.path().join("config.ini.bad");
        std::fs::write(&aside, "stale").unwrap();
        std::fs::write(&path, vec![b'x'; MAX_SETTINGS_BYTES + 1]).unwrap();

        assert_eq!(Settings::load_from(&path), Settings::default());

        assert!(!path.exists());
        assert_eq!(
            std::fs::metadata(&aside).unwrap().len(),
            (MAX_SETTINGS_BYTES + 1) as u64
        );
    }

    /// The other half of the rule: an INI with one key is a normal file, not a
    /// lost one, so the current format wins and the stale JSON is ignored.
    #[test]
    fn a_usable_ini_wins_over_the_legacy_json_settings() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"Dark","update_speed":"High","graph_seconds":90}"#,
        )
        .unwrap();
        let path = dir.path().join("config.ini");
        std::fs::write(&path, "[general]\nupdate_speed=low\n").unwrap();

        let loaded = Settings::load_from_dir(dir.path());

        assert_eq!(loaded.update_speed, UpdateSpeed::Low);
        assert_eq!(loaded.theme, ThemeMode::System);
        assert_eq!(loaded.graph_seconds, 60);
        assert!(path.exists(), "a usable INI must not be moved aside");
    }

    #[test]
    fn lenient_parsing_skips_garbage_and_unknown_keys() {
        let text = "\
# comment
[general]
theme=dark
theme=light
bogus line without equals
unknown_key=42
graph_seconds=99999
ui_zoom=7.0
window_size=not-a-size

[stranger_section]
whatever=yes
";
        let s = Settings::from_ini_text(text);
        // Later duplicate wins.
        assert_eq!(s.theme, ThemeMode::Light);
        // Out-of-range values are clamped (graph_seconds), or fall back to
        // defaults when no sensible clamp exists (ui_zoom).
        assert_eq!(s.graph_seconds, 600);
        assert_eq!(s.ui_zoom, Settings::default().ui_zoom);
        assert_eq!(s.window_size, Settings::default().window_size);
        // Unknown keys/sections are ignored without failing the file.
        assert_eq!(s.update_speed, Settings::default().update_speed);
    }

    #[test]
    fn value_aliases_are_accepted() {
        let s = Settings::from_ini_text(
            "[general]\nsave_config=off\nalways_on_top=YES\nwindow_size=640X480\n",
        );
        assert!(!s.save_config);
        assert!(s.always_on_top);
        assert_eq!(s.window_size, [640.0, 480.0]);
    }

    /// The first start shows the advanced Startup view; after that the view
    /// used last comes back.
    #[test]
    fn the_startup_view_starts_advanced_and_keeps_the_last_choice() {
        let defaults = Settings::default();
        assert_eq!(defaults.startup_advanced_view, cfg!(target_os = "windows"));
        assert_eq!(
            Settings::from_ini_text("").startup_advanced_view,
            defaults.startup_advanced_view
        );
        for advanced in [false, true] {
            let saved = Settings {
                startup_advanced_view: advanced,
                ..Settings::default()
            }
            .to_ini_text();
            assert_eq!(
                Settings::from_ini_text(&saved).startup_advanced_view,
                advanced
            );
        }
    }

    #[test]
    fn mica_titlebar_defaults_on_and_round_trips() {
        // Default is on: Windows 11 users get the material unless they opt out.
        assert!(Settings::default().mica_titlebar);
        // Absent key keeps the default.
        let s = Settings::from_ini_text("[general]\nalways_on_top=1\n");
        assert!(s.mica_titlebar);
        // Explicit off parses and survives a save/load round trip.
        let s = Settings::from_ini_text("[general]\nmica_titlebar=off\n");
        assert!(!s.mica_titlebar);
        let text = s.to_ini_text();
        assert!(text.contains("mica_titlebar=false"), "saved: {text}");
        let reloaded = Settings::from_ini_text(&text);
        assert!(!reloaded.mica_titlebar);
        // Explicit on also round-trips.
        let s = Settings::from_ini_text("[general]\nmica_titlebar=on\n");
        assert!(s.mica_titlebar);
        let reloaded = Settings::from_ini_text(&s.to_ini_text());
        assert!(reloaded.mica_titlebar);
    }

    #[test]
    fn mica_areas_default_and_round_trip() {
        // Everything except the content area defaults on.
        let defaults = Settings::default();
        assert!(defaults.mica_titlebar);
        assert!(defaults.mica_sidebar);
        assert!(defaults.mica_header);
        assert!(!defaults.mica_content);
        // Absent keys keep the defaults, and legacy `mica_topbar` is ignored.
        let s = Settings::from_ini_text("[general]\nalways_on_top=1\nmica_topbar=true\n");
        assert!(s.mica_sidebar);
        assert!(s.mica_header);
        assert!(!s.mica_content);
        // Each area parses independently and survives a save/load round trip.
        let s = Settings::from_ini_text(
            "[general]\nmica_sidebar=off\nmica_header=on\nmica_content=off\n",
        );
        assert!(!s.mica_sidebar);
        assert!(s.mica_header);
        assert!(!s.mica_content);
        let text = s.to_ini_text();
        assert!(text.contains("mica_sidebar=false"), "saved: {text}");
        assert!(text.contains("mica_header=true"), "saved: {text}");
        assert!(text.contains("mica_content=false"), "saved: {text}");
        let reloaded = Settings::from_ini_text(&text);
        assert!(!reloaded.mica_sidebar);
        assert!(reloaded.mica_header);
        assert!(!reloaded.mica_content);
        // Another combination round-trips too.
        let s = Settings::from_ini_text(
            "[general]\nmica_sidebar=on\nmica_header=off\nmica_content=on\n",
        );
        let reloaded = Settings::from_ini_text(&s.to_ini_text());
        assert!(reloaded.mica_sidebar);
        assert!(!reloaded.mica_header);
        assert!(reloaded.mica_content);
    }

    #[test]
    fn accent_color_settings_default_and_round_trip() {
        let defaults = Settings::default();
        assert_eq!(defaults.accent_color_mode, AccentColorMode::System);
        assert_eq!(defaults.accent_custom_color, DEFAULT_ACCENT_COLOR);

        let custom = Settings {
            accent_color_mode: AccentColorMode::Custom,
            accent_custom_color: [0x88, 0x17, 0x98],
            ..Settings::default()
        };
        let ini = custom.to_ini_text();
        assert!(ini.contains("accent_color_mode=custom"), "saved: {ini}");
        assert!(ini.contains("accent_custom_color=#881798"), "saved: {ini}");
        let reloaded = Settings::from_ini_text(&ini);
        assert_eq!(reloaded.accent_color_mode, AccentColorMode::Custom);
        assert_eq!(reloaded.accent_custom_color, [0x88, 0x17, 0x98]);

        let invalid = Settings::from_ini_text(
            "[general]\naccent_color_mode=bogus\naccent_custom_color=nope\n",
        );
        assert_eq!(invalid.accent_color_mode, AccentColorMode::System);
        assert_eq!(invalid.accent_custom_color, DEFAULT_ACCENT_COLOR);
    }

    #[test]
    fn live_kernel_dump_options_default_and_round_trip() {
        let defaults = Settings::default();
        assert!(defaults.live_kernel_dump.abort_if_memory_insufficient);
        assert!(!defaults.live_kernel_dump.capture_hypervisor_pages);
        assert!(!defaults.live_kernel_dump.include_non_essential_pages);
        assert!(!defaults.live_kernel_dump.capture_user_pages);

        let custom = Settings {
            live_kernel_dump: crate::model::LiveKernelDumpOptions {
                abort_if_memory_insufficient: false,
                capture_hypervisor_pages: true,
                include_non_essential_pages: true,
                capture_user_pages: true,
            },
            ..Settings::default()
        };
        let ini = custom.to_ini_text();
        assert!(ini.contains("live_kernel_dump_abort_low_mem=false"));
        assert!(ini.contains("live_kernel_dump_hypervisor_pages=true"));
        assert!(ini.contains("live_kernel_dump_non_essential_pages=true"));
        assert!(ini.contains("live_kernel_dump_user_pages=true"));
        let reloaded = Settings::from_ini_text(&ini);
        assert_eq!(reloaded.live_kernel_dump, custom.live_kernel_dump);
    }

    #[test]
    fn column_visibility_and_order_sections_parse() {
        let s = Settings::from_ini_text(
            "[columns.details]\nname=340\n\
             [columns.details.visible]\nthreads=1\nuac=0\nbogus=maybe\n\
             [columns.details.order]\norder=pid, name ,cpu\n\
             [columns.users.visible]\npid=1\n",
        );
        // Width sections keep parsing alongside the new sub-sections.
        assert_eq!(
            s.col_widths.get("details").and_then(|m| m.get("name")),
            Some(&340.0)
        );
        let dv = s
            .col_visible
            .get("details")
            .expect("details visibility overrides");
        assert_eq!(dv.get("threads"), Some(&true));
        assert_eq!(dv.get("uac"), Some(&false));
        assert!(!dv.contains_key("bogus"), "unparsable flags are ignored");
        assert_eq!(
            s.col_order.get("details"),
            Some(&vec!["pid".to_string(), "name".into(), "cpu".into()])
        );
        assert_eq!(
            s.col_visible.get("users").and_then(|m| m.get("pid")),
            Some(&true)
        );
    }

    #[test]
    /// The Details tree switch has been renamed twice — `process_tree_view`
    /// then `details_tree_view` — and is now the Name column's third sort
    /// state (`details_tree_hierarchical`). Each rename must carry the older
    /// preference forward, with the newest key present winning.
    fn legacy_process_tree_settings_migrate_to_the_hierarchical_sort() {
        let oldest = Settings::from_ini_text(
            "[general]
process_tree_view=true
[sort]
details=name,true
",
        );
        assert!(oldest.details_tree_hierarchical);
        let middle = Settings::from_ini_text(
            "[general]
process_tree_view=true
details_tree_view=false
[sort]
details=name,true
",
        );
        assert!(
            !middle.details_tree_hierarchical,
            "newer key wins over the older alias"
        );
        let newest = Settings::from_ini_text(
            "[general]
details_tree_view=false
details_tree_hierarchical=true
[sort]
details=name,true
",
        );
        assert!(newest.details_tree_hierarchical, "current key wins");
    }

    /// Older builds wrote their default, the flat list, into every file.
    #[test]
    fn details_shows_the_tree_unless_the_user_chose_a_sort() {
        let tree = |text: &str| Settings::from_ini_text(text).details_tree_hierarchical;
        assert!(Settings::default().details_tree_hierarchical);
        assert!(tree(""));
        assert!(tree("[general]\ndetails_tree_hierarchical=false\n"));
        assert!(!tree(
            "[general]\ndetails_tree_hierarchical=false\n[sort]\ndetails=name,true\n"
        ));
        assert!(!tree("[sort]\ndetails=name,true\n"));
        assert!(tree(
            "[general]\ndetails_tree_hierarchical=true\n[sort]\ndetails=name,true\n"
        ));
    }

    #[test]
    fn child_priority_policy_serialization_round_trips() {
        for (policy, expected) in [
            (ChildPriorityPolicy::Inherit, r#"{"mode":"inherit"}"#),
            (ChildPriorityPolicy::NoInherit, r#"{"mode":"no_inherit"}"#),
            (
                ChildPriorityPolicy::Override(PriorityClass::High),
                r#"{"mode":"override","priority":"High"}"#,
            ),
        ] {
            let json = serde_json::to_string(&policy).unwrap();
            assert_eq!(json, expected);
            assert_eq!(
                serde_json::from_str::<ChildPriorityPolicy>(&json).unwrap(),
                policy
            );
        }
    }

    #[test]
    fn child_core_type_policy_serialization_round_trips() {
        for (policy, expected) in [
            (ChildCoreTypePolicy::Inherit, r#"{"mode":"inherit"}"#),
            (ChildCoreTypePolicy::NoInherit, r#"{"mode":"no_inherit"}"#),
            (
                ChildCoreTypePolicy::Override(CoreTypePreference::Performance),
                r#"{"mode":"override","core_type":"performance"}"#,
            ),
            (
                ChildCoreTypePolicy::Override(CoreTypePreference::ForceAll),
                r#"{"mode":"override","core_type":"force_all"}"#,
            ),
        ] {
            let json = serde_json::to_string(&policy).unwrap();
            assert_eq!(json, expected);
            assert_eq!(
                serde_json::from_str::<ChildCoreTypePolicy>(&json).unwrap(),
                policy
            );
        }
    }

    #[test]
    fn core_type_preference_serialization_round_trips() {
        for (preference, expected) in [
            (CoreTypePreference::Both, r#""both""#),
            (CoreTypePreference::Performance, r#""performance""#),
            (CoreTypePreference::Efficiency, r#""efficiency""#),
            (CoreTypePreference::ForceAll, r#""force_all""#),
        ] {
            let json = serde_json::to_string(&preference).unwrap();
            assert_eq!(json, expected);
            assert_eq!(
                serde_json::from_str::<CoreTypePreference>(&json).unwrap(),
                preference
            );
        }
    }

    #[test]
    fn process_rule_emptiness_includes_child_priority() {
        let mut rule = ProcessRule::default();
        assert!(rule.is_empty());

        rule.child_priority = Some(ChildPriorityPolicy::Inherit);
        assert!(!rule.is_empty());

        rule.child_priority = None;
        rule.priority = Some(PriorityClass::Normal);
        assert!(!rule.is_empty());

        rule.priority = None;
        rule.affinity_mask = Some(1);
        assert!(!rule.is_empty());

        rule.affinity_mask = None;
        rule.core_type = Some(CoreTypePreference::Efficiency);
        assert!(!rule.is_empty());

        rule.core_type = None;
        rule.child_core_type = Some(ChildCoreTypePolicy::Inherit);
        assert!(!rule.is_empty());

        let legacy: ProcessRule =
            serde_json::from_str(r#"{"priority":"High","affinity_mask":3}"#).unwrap();
        assert_eq!(legacy.child_priority, None);
        assert_eq!(legacy.core_type, None);
        assert_eq!(legacy.child_core_type, None);
    }

    #[test]
    fn invalid_sort_and_process_rules_are_ignored() {
        let s = Settings::from_ini_text(
            r#"[sort]
details=cpu,false
broken=no-comma
[process-rules]
rule.0=not-json
rule.1=["c:\\\\ok.exe",{"priority":"High","affinity_mask":3}]
"#,
        );
        assert_eq!(
            s.table_sort.get("details"),
            Some(&SortPreference {
                column: "cpu".into(),
                ascending: false,
            })
        );
        assert_eq!(s.process_rules.len(), 1);
    }

    #[test]
    fn broken_column_line_is_dropped_whole() {
        let s = Settings::from_ini_text("[columns]\nprocesses=40,oops,60\nother=30,70\n");
        // The broken line contributes nothing...
        assert!(!s.col_widths.contains_key("processes"));
        // ...and unknown legacy tables have no historical column order to
        // migrate against, so they are dropped rather than guessed.
        assert!(
            s.col_widths.get("other").is_none_or(|m| m.is_empty()),
            "no invented mapping for unknown tables"
        );
    }

    #[test]
    fn table_preferences_migrate_positional_widths_to_ids() {
        // Old builds wrote: processes=42,110,90  → name,status,cpu,...
        let s = Settings::from_ini_text("[columns]\nprocesses=340,190,110\n");
        let p = s.col_widths.get("processes").expect("migrated");
        assert_eq!(p.get("name"), Some(&340.0));
        assert_eq!(p.get("status"), Some(&190.0));
        assert_eq!(p.get("cpu"), Some(&110.0));
        assert!(!p.contains_key("mem"));
    }

    #[test]
    fn unknown_future_column_ids_do_not_break_settings_load() {
        let s = Settings::from_ini_text("[columns.details]\nnpu_engine=120\nname=300\n");
        let d = s.col_widths.get("details").expect("details present");
        assert_eq!(d.get("npu_engine"), Some(&120.0));
        assert_eq!(d.get("name"), Some(&300.0));
    }

    #[test]
    fn save_to_writes_regardless_of_the_autosave_gate() {
        // The gate lives at the CALL SITE now (`TaskManApp::save_settings`
        // checks `save_config` before enqueueing on the writer thread), so
        // every tm-core write primitive must ignore it — including the
        // "autosave off" choice persisting itself through save_forced.
        let dir = tempfile::tempdir().unwrap();

        let off = Settings {
            save_config: false,
            ..Settings::default()
        };
        let path = dir.path().join("manual.ini");
        off.save_to(&path).unwrap();
        assert!(path.exists());
        assert!(!Settings::load_from(&path).save_config);

        // On (the default).
        let on = Settings::default();
        assert!(on.save_config);
        let path2 = dir.path().join("auto.ini");
        on.save_to(&path2).unwrap();
        assert_eq!(Settings::load_from(&path2), on);
    }

    /// The writer thread skips a save whose text it already wrote, so the
    /// shutdown flush costs no rename and no fsync when nothing changed. The
    /// skip has to be observable: the file is scribbled over between the two
    /// identical calls, and only a skipped write can leave the scribble there.
    #[test]
    fn identical_settings_text_is_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dedupe.ini");
        let mut last = None;

        let text = Settings::default().to_ini_text();
        assert!(write_text_if_changed(&path, &text, &mut last).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

        std::fs::write(&path, b"scribbled over").unwrap();
        assert!(
            !write_text_if_changed(&path, &text, &mut last).unwrap(),
            "identical text must not be written again"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "scribbled over",
            "a skipped write must leave the file untouched"
        );

        let changed = format!("{text}# edited\n");
        assert!(write_text_if_changed(&path, &changed, &mut last).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), changed);
    }

    /// The writer THREAD must skip an identical snapshot, not just the helper:
    /// this test fails if the loop is reverted to `save_forced`, and it hangs
    /// on the 3 s flush timeout if a skipped write stops answering `Flush`.
    #[test]
    fn the_writer_skips_an_identical_snapshot_and_still_answers_flush() {
        let _serial = TEST_OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        set_default_path_override_for_tests(Some(dir.path().to_path_buf()));
        let writer = SettingsWriter::start();

        let first = Settings::default();
        writer.enqueue(&first);
        writer.flush();
        let written = std::fs::read_to_string(&path).expect("the first save reaches the disk");
        assert_eq!(written, first.to_ini_text());

        // Only a skipped write can leave this scribble in place.
        std::fs::write(&path, b"scribbled over").unwrap();
        writer.enqueue(&first);
        writer.flush();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "scribbled over",
            "an identical snapshot must not be written again"
        );

        // A snapshot that really differs still goes through, `force` included.
        let changed = Settings {
            show_kernel_times: !first.show_kernel_times,
            ..Settings::default()
        };
        writer.force(&changed);
        writer.flush();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            changed.to_ini_text()
        );

        drop(writer);
        set_default_path_override_for_tests(None);
    }

    #[test]
    fn settings_save_config_false_persists_itself() {
        // Turning autosave off must persist that preference even though the
        // gate would normally block writes (implement.md §12/§17.2):
        // save_forced bypasses the gate and the flag round-trips.
        let _serial = TEST_OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        set_default_path_override_for_tests(Some(dir.path().to_path_buf()));

        let mut s = Settings::default();
        s.save_to(&path).unwrap(); // initial state on disk: autosave on
        s.save_config = false;
        s.save_forced(); // what toggling the checkbox off must do
        let reloaded = Settings::load_from(&path);
        assert!(
            !reloaded.save_config,
            "autosave-off choice must survive restart"
        );
        // The gate still blocks ordinary saves (no way to observe on disk
        // without changing the file — verified by the writer tests above).
    }

    #[test]
    fn remember_window_false_does_not_restore_or_persist_geometry() {
        let s = Settings::from_ini_text("[general]\nremember_window=false\nwindow_size=999x888\n");
        assert!(!s.remember_window);
        assert_eq!(
            s.window_size,
            Settings::default().window_size,
            "saved geometry must not be restored"
        );

        // And persistence skips geometry while disabled.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.ini");
        let s2 = Settings {
            remember_window: false,
            window_size: [1234.0, 777.0],
            ..Settings::default()
        };
        s2.save_to(&path).unwrap();
        let l = Settings::load_from(&path);
        assert_eq!(l.window_size, Settings::default().window_size);
    }

    #[test]
    fn legacy_json_is_still_readable_for_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"theme":"Dark","update_speed":"High","graph_seconds":90}"#,
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut s: Settings = serde_json::from_slice(&bytes).unwrap();
        // The flag didn't exist in JSON-era builds; migration forces it on.
        s.save_config = true;
        assert_eq!(s.theme, ThemeMode::Dark);
        assert_eq!(s.update_speed, UpdateSpeed::High);
        assert_eq!(s.graph_seconds, 90);
    }

    #[test]
    fn intervals_sane() {
        assert_eq!(
            UpdateSpeed::High.interval(),
            std::time::Duration::from_millis(500)
        );
        assert_eq!(
            UpdateSpeed::Normal.interval(),
            std::time::Duration::from_secs(1)
        );
        assert_eq!(
            UpdateSpeed::TwoSeconds.interval(),
            std::time::Duration::from_secs(2)
        );
        assert_eq!(
            UpdateSpeed::Low.interval(),
            std::time::Duration::from_secs(4)
        );
    }

    #[test]
    fn two_seconds_speed_roundtrips_through_config() {
        let s = Settings::from_ini_text(
            "[general]
update_speed=2s
",
        );
        assert_eq!(s.update_speed, UpdateSpeed::TwoSeconds);
        assert_eq!(UpdateSpeed::TwoSeconds.as_cfg(), "2s");
    }

    #[test]
    fn writer_coalesces_and_flushes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        let _serial = TEST_OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_default_path_override_for_tests(Some(dir.path().to_path_buf()));
        let writer = SettingsWriter::start();

        let s = Settings {
            graph_seconds: 30,
            ..Settings::default()
        };
        writer.enqueue(&s);
        let mut s2 = s.clone();
        s2.graph_seconds = 45;
        writer.enqueue(&s2); // newer generation wins
        writer.flush();

        let loaded = Settings::load_from(&path);
        assert_eq!(loaded.graph_seconds, 45);
    }

    #[test]
    fn every_page_is_compact_until_the_user_says_otherwise() {
        let mut s = Settings::default();
        assert_eq!(s.row_density("processes"), RowDensity::Compact);
        s.set_row_density("processes", RowDensity::Normal);
        assert_eq!(s.row_density("processes"), RowDensity::Normal);
        assert_eq!(s.row_density("details"), RowDensity::Compact);

        let mut reloaded = Settings::from_ini_text(&s.to_ini_text());
        assert_eq!(reloaded.row_density("processes"), RowDensity::Normal);
        reloaded.set_row_density("processes", RowDensity::Compact);
        assert!(!reloaded.to_ini_text().contains("[row_spacing]"));

        let bogus = Settings::from_ini_text("[row_spacing]\nusers=bogus\nstartup=NORMAL\n");
        assert_eq!(bogus.row_density("users"), RowDensity::Compact);
        assert_eq!(bogus.row_density("startup"), RowDensity::Normal);
    }

    #[test]
    fn old_row_spacing_keys_keep_choices_but_not_the_old_default() {
        let old = Settings::from_ini_text(
            "[general]\nprocesses_row_density=normal\ndetails_row_density=normal\n",
        );
        assert_eq!(old.row_density("processes"), RowDensity::Compact);
        assert_eq!(old.row_density("details"), RowDensity::Normal);
    }

    #[test]
    fn taskbar_monitor_settings_round_trip_and_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.ini");
        let s = Settings {
            taskbar_monitor_enabled: true,
            taskbar_show_cpu: true,
            taskbar_show_ram: false,
            taskbar_show_network: true,
            taskbar_show_disk: true,
            taskbar_disk_volumes: vec!["C:\\".into(), "D:\\".into()],
            taskbar_font_family: "Consolas".into(),
            taskbar_font_size: 11.0,
            taskbar_net_unit_bits: true,
            taskbar_net_unit_mode: TaskbarNetUnit::FixedMB,
            taskbar_color_mode: TaskbarColorMode::Custom,
            taskbar_custom_color: [0x12, 0xab, 0xef],
            ..Settings::default()
        };
        s.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path);
        assert!(loaded.taskbar_monitor_enabled);
        assert!(loaded.taskbar_show_cpu);
        assert!(!loaded.taskbar_show_ram);
        assert!(loaded.taskbar_show_network);
        assert!(loaded.taskbar_show_disk);
        assert_eq!(loaded.taskbar_disk_volumes, ["C:\\", "D:\\"]);
        assert_eq!(loaded.taskbar_font_family, "Consolas");
        assert_eq!(loaded.taskbar_font_size, 11.0);
        assert!(loaded.taskbar_net_unit_bits);
        assert_eq!(loaded.taskbar_net_unit_mode, TaskbarNetUnit::FixedMB);
        assert_eq!(loaded.taskbar_color_mode, TaskbarColorMode::Custom);
        assert_eq!(loaded.taskbar_custom_color, [0x12, 0xab, 0xef]);

        let invalid = Settings::from_ini_text(
            "[general]\ntaskbar_font_family=\ntaskbar_font_size=99\ntaskbar_net_unit_mode=bad\ntaskbar_color_mode=bad\ntaskbar_custom_color=xyz\n",
        );
        assert_eq!(invalid.taskbar_font_family, "Segoe UI");
        assert_eq!(invalid.taskbar_font_size, 18.0);
        assert_eq!(invalid.taskbar_net_unit_mode, TaskbarNetUnit::Auto);
        assert_eq!(invalid.taskbar_color_mode, TaskbarColorMode::Auto);
        assert_eq!(invalid.taskbar_custom_color, [255, 255, 255]);

        let legacy = Settings::from_ini_text("[general]\ntaskbar_disk_volume=D:\\\n");
        assert_eq!(legacy.taskbar_disk_volumes, ["D:\\"]);
    }
}
