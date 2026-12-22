//! Process Properties → I/O: process I/O activity page showing rolling read,
//! write, and inter-process (IPC / Other) charts matching the Performance page
//! theming, cumulative counters, interval deltas, and per-file read/written activity.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Stroke, Vec2};
use tm_core::format;
use tm_core::i18n::{self, K};
use tm_core::model::ProcessEntry;
use tm_platform::actions::{FileIoAccounting, FileIoAccountingState, ProcessFileIoSnapshot};

use crate::app::{ProcessIdentity, TaskManApp};
use crate::tabs::inspector::{self, Poll};
use crate::theme;
use crate::widgets::chart::{self, MultiSeries, TimeAxis, ValueFmt};
use crate::widgets::tablekit::{self, TmColumn, TmTable};

const MAX_RETAINED_IO_ROWS: usize = 4096;

/// One historical sample of a process's I/O activity.
#[derive(Clone, Copy, Debug)]
pub struct IoSample {
    pub t_ms: u64,
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    pub other_bps: Option<f64>,
    pub read_delta: Option<u64>,
    pub write_delta: Option<u64>,
    pub other_delta: Option<u64>,
}

/// Column to sort the file I/O list by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSortColumn {
    File,
    Path,
    Read,
    Written,
    Total,
    Size,
    LastIo,
}

/// One tracked file for the inspected process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedFileIo {
    pub path: String,
    pub name: String,
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub offset: Option<u64>,
    pub file_size: Option<u64>,
    pub access_known: bool,
    pub is_read: bool,
    pub is_write: bool,
    pub open_handles: u32,
    /// When the process last read or wrote the file, as measured by the
    /// per-file trace; `None` when no transfer was measured.
    pub last_io_at: Option<Instant>,
}

/// State of the I/O page within the Process Properties dialog.
#[derive(Debug)]
pub struct State {
    history: Vec<IoSample>,
    last_sample_t_ms: u64,
    pub show_other_graph: bool,
    pub unit_is_rate: bool,

    poll: Poll<ProcessFileIoSnapshot>,
    pub files: Vec<TrackedFileIo>,
    pub accounting: Option<FileIoAccounting>,
    /// Whether this view ever dropped rows at [`MAX_RETAINED_IO_ROWS`].
    ///
    /// The cap is a presentation limit, so the table is incomplete from then
    /// on — and the flag has to live HERE rather than only in
    /// [`Self::accounting`], because every poll replaces that copy wholesale:
    /// a `handles_complete = false` written by the trim survived exactly one
    /// frame and the page then reported a trimmed list as complete. Sticky on
    /// purpose: a dropped row's per-file bytes are never re-derived, so an
    /// empty spot in the list cannot be filled in again later.
    retention_truncated: bool,
    pub file_filter: String,
    /// Show only files the process still holds open. A view filter: the
    /// closed rows stay retained, and the totals above the table keep
    /// counting them.
    pub hide_closed: bool,
    pub file_sort_column: FileSortColumn,
    pub file_sort_ascending: bool,
    pub selected_path: Option<String>,
    /// The file table's column the keyboard is on, and whether to scroll to it.
    header_column: Option<usize>,
    reveal_header_column: bool,
    pub file_error: Option<String>,
    pub file_stale: Option<String>,
    pub file_loading: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            history: Vec::with_capacity(128),
            last_sample_t_ms: 0,
            show_other_graph: true,
            unit_is_rate: true,
            poll: Poll::default(),
            files: Vec::new(),
            accounting: None,
            retention_truncated: false,
            file_filter: String::new(),
            hide_closed: false,
            file_sort_column: FileSortColumn::Written,
            file_sort_ascending: false,
            selected_path: None,
            header_column: None,
            reveal_header_column: false,
            file_error: None,
            file_stale: None,
            file_loading: false,
        }
    }
}

pub(crate) fn extract_file_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if let Some(pos) = trimmed.rfind(['/', '\\']) {
        trimmed[pos + 1..].to_string()
    } else {
        trimmed.to_string()
    }
}

impl State {
    pub fn tick(
        &mut self,
        app: &TaskManApp,
        ctx: &egui::Context,
        identity: &ProcessIdentity,
        active: bool,
    ) {
        if let Some(snapshot) = app.latest_snapshot()
            && snapshot.timestamp_ms != self.last_sample_t_ms
        {
            self.last_sample_t_ms = snapshot.timestamp_ms;
            if let Some(process) =
                crate::tabs::details::process_properties_target(&snapshot, identity)
            {
                let sample = IoSample {
                    t_ms: snapshot.timestamp_ms,
                    read_bps: Some(process.disk_read_bps),
                    write_bps: Some(process.disk_write_bps),
                    other_bps: process.io_other_bps,
                    read_delta: process.io_read_bytes_delta,
                    write_delta: process.io_write_bytes_delta,
                    other_delta: process.io_other_bytes_delta,
                };

                let cap = (app.shared.settings.graph_seconds as usize * 2).max(120);
                while self.history.len() >= cap {
                    self.history.remove(0);
                }
                self.history.push(sample);
            }
        }

        // Poll file I/O results
        if let Some(result) = self.poll.take() {
            self.file_loading = false;
            match result {
                Ok(snapshot) => {
                    self.file_error = None;
                    self.file_stale = None;
                    self.merge_files(snapshot);
                }
                Err(err) => {
                    if self.files.is_empty() {
                        self.file_error = Some(err);
                    } else {
                        self.file_stale = Some(err);
                    }
                }
            }
        }

        // Only enumerate files if the I/O tab is actively viewed and supported
        if !active || !app.actions.capabilities().process_file_io || !app.identity_is_live(identity)
        {
            return;
        }

        let every =
            inspector::page_interval(app.shared.settings.update_speed, Duration::from_secs(1));
        if self.poll.due(Instant::now(), every) {
            let actions = app.actions.clone();
            let pid = identity.pid;
            let start_epoch = identity.start_epoch_s;
            self.file_loading = self.files.is_empty();
            self.poll.start(ctx, "tm-process-file-io", move || {
                actions
                    .list_process_file_io(pid, start_epoch)
                    .map_err(|e| e.to_string())
            });
        }
        if let Some(every) = every {
            ctx.request_repaint_after(every);
        }
    }

    pub fn request_refresh(&mut self) {
        self.poll.request();
    }

    #[allow(dead_code)]
    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    pub fn merge_files(&mut self, snapshot: ProcessFileIoSnapshot) {
        self.merge_files_at(snapshot, Instant::now());
    }

    /// [`Self::merge_files`] with the arrival instant the rows' idle times
    /// are anchored to.
    fn merge_files_at(&mut self, snapshot: ProcessFileIoSnapshot, received: Instant) {
        let handles_complete = snapshot.accounting.handles_complete;
        self.accounting = Some(snapshot.accounting);
        let mut seen = HashSet::new();
        let mut index_by_path: HashMap<String, usize> = self
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| (file.path.clone(), index))
            .collect();
        for file in snapshot.files {
            seen.insert(file.path.clone());
            let last_io_at = file
                .idle_ms
                .and_then(|idle_ms| received.checked_sub(Duration::from_millis(idle_ms)));
            if let Some(&index) = index_by_path.get(&file.path) {
                let existing = &mut self.files[index];
                if handles_complete {
                    existing.open_handles = file.open_handles;
                    existing.is_read = file.is_read;
                    existing.is_write = file.is_write;
                    existing.offset = file.offset;
                    existing.access_known = file.access_known;
                } else {
                    // A denied/incomplete enumeration may omit or default
                    // individual handles. Only apply positive facts.
                    existing.open_handles = existing.open_handles.max(file.open_handles);
                    existing.is_read |= file.is_read;
                    existing.is_write |= file.is_write;
                    existing.access_known |= file.access_known;
                    if let Some(offset) = file.offset {
                        existing.offset = Some(
                            existing
                                .offset
                                .map_or(offset, |current| current.max(offset)),
                        );
                    }
                }
                existing.read_bytes = match (existing.read_bytes, file.read_bytes) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                existing.write_bytes = match (existing.write_bytes, file.write_bytes) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                existing.total_bytes = measured_total(existing.read_bytes, existing.write_bytes);
                // Like the byte counts, a snapshot without the fact does not
                // erase a known one, and a later transfer always wins.
                existing.last_io_at = existing.last_io_at.max(last_io_at);
                if handles_complete {
                    existing.file_size = file.file_size;
                } else if let Some(size) = file.file_size {
                    existing.file_size = Some(
                        existing
                            .file_size
                            .map_or(size, |previous| previous.max(size)),
                    );
                }
            } else {
                let name = extract_file_name(&file.path);
                let total_bytes = measured_total(file.read_bytes, file.write_bytes);
                index_by_path.insert(file.path.clone(), self.files.len());
                self.files.push(TrackedFileIo {
                    path: file.path,
                    name,
                    read_bytes: file.read_bytes,
                    write_bytes: file.write_bytes,
                    total_bytes,
                    offset: file.offset,
                    file_size: file.file_size,
                    access_known: file.access_known,
                    is_read: file.is_read,
                    is_write: file.is_write,
                    open_handles: file.open_handles,
                    last_io_at,
                });
            }
        }
        if handles_complete {
            for file in &mut self.files {
                if !seen.contains(&file.path) {
                    file.open_handles = 0;
                    file.access_known = true;
                    file.is_read = false;
                    file.is_write = false;
                    file.offset = None;
                }
            }
        }
        let per_file_measured = self
            .accounting
            .as_ref()
            .is_some_and(|accounting| accounting.state == FileIoAccountingState::Measured);
        if !per_file_measured {
            // Without per-file counters, a closed row carries no history worth
            // retaining. Keeping it would let temporary-file churn grow the
            // page without bound.
            self.files.retain(|file| file.open_handles > 0);
        }
        if self.files.len() > MAX_RETAINED_IO_ROWS {
            if let Some(accounting) = self.accounting.as_mut() {
                // The cap is a presentation/retention limit, so the table is
                // intentionally incomplete even when the backend enumeration
                // itself succeeded.
                accounting.handles_complete = false;
            }
            // ...and the reason has to outlive this snapshot: the next poll
            // assigns a fresh accounting over this one. See
            // [`State::retention_truncated`].
            self.retention_truncated = true;
            let mut open = Vec::new();
            let mut closed = Vec::new();
            for file in self.files.drain(..) {
                if file.open_handles > 0 {
                    open.push(file);
                } else if per_file_measured {
                    closed.push(file);
                }
            }
            open.truncate(MAX_RETAINED_IO_ROWS);
            let remaining = MAX_RETAINED_IO_ROWS.saturating_sub(open.len());
            // The largest closed rows stay, so what the cap drops is the
            // smallest tail, not whichever rows happened to arrive last.
            closed.sort_by(|a, b| {
                cmp_known_last(a.total_bytes, b.total_bytes, false)
                    .then_with(|| a.path.cmp(&b.path))
            });
            closed.truncate(remaining);
            open.extend(closed);
            self.files = open;
        }
    }

    /// Read and written bytes summed over every row the page holds, whatever
    /// the filter shows: the pair the file-list title prints and the share
    /// note measures its remainder against.
    fn table_sums(&self) -> (Option<u64>, Option<u64>) {
        (
            measured_sum(self.files.iter().map(|f| f.read_bytes)),
            measured_sum(self.files.iter().map(|f| f.write_bytes)),
        )
    }

    pub fn sorted_and_filtered_files(&self) -> Vec<&TrackedFileIo> {
        let filter = self.file_filter.trim().to_lowercase();
        let mut result: Vec<&TrackedFileIo> = self
            .files
            .iter()
            .filter(|f| !self.hide_closed || f.open_handles > 0)
            .filter(|f| {
                if filter.is_empty() {
                    true
                } else {
                    f.name.to_lowercase().contains(&filter)
                        || f.path.to_lowercase().contains(&filter)
                }
            })
            .collect();

        let col = self.file_sort_column;
        let asc = self.file_sort_ascending;
        result.sort_by(|a, b| match col {
            FileSortColumn::Written => cmp_known_last(a.write_bytes, b.write_bytes, asc)
                .then_with(|| cmp_known_last(a.read_bytes, b.read_bytes, asc))
                .then_with(|| a.name.cmp(&b.name)),
            FileSortColumn::Read => cmp_known_last(a.read_bytes, b.read_bytes, asc)
                .then_with(|| cmp_known_last(a.write_bytes, b.write_bytes, asc))
                .then_with(|| a.name.cmp(&b.name)),
            FileSortColumn::Total => {
                cmp_known_last(a.total_bytes, b.total_bytes, asc).then_with(|| a.name.cmp(&b.name))
            }
            FileSortColumn::Size => {
                cmp_known_last(a.file_size, b.file_size, asc).then_with(|| a.name.cmp(&b.name))
            }
            // Descending — the numeric default — puts the most recent first.
            FileSortColumn::LastIo => {
                cmp_known_last(a.last_io_at, b.last_io_at, asc).then_with(|| a.name.cmp(&b.name))
            }
            FileSortColumn::Path => {
                let ord = a
                    .path
                    .to_lowercase()
                    .cmp(&b.path.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name));
                if asc { ord } else { ord.reverse() }
            }
            FileSortColumn::File => {
                let ord = a
                    .name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.path.cmp(&b.path));
                if asc { ord } else { ord.reverse() }
            }
        });
        result
    }
}

fn measured_total(read: Option<u64>, written: Option<u64>) -> Option<u64> {
    match (read, written) {
        (Some(read), Some(written)) => Some(read.saturating_add(written)),
        _ => None,
    }
}

/// One per-file counter summed over every listed file, or `None` when ANY of
/// them is unmeasured.
///
/// Adding up only the rows that happen to report a counter prints a smaller
/// number than the process actually moved, and the page then states it as THE
/// total. The rows already say "—" for what they never measured, so the total
/// has to say the same instead of quietly understating it. A sum that does not
/// fit in `u64` is unknown rather than saturated for the same reason.
fn measured_sum(values: impl Iterator<Item = Option<u64>>) -> Option<u64> {
    let mut total = 0u64;
    let mut measured = false;
    for value in values {
        total = total.checked_add(value?)?;
        measured = true;
    }
    measured.then_some(total)
}

/// Whether raising the token can give the per-file byte columns a source.
///
/// The line explains a privilege gap, so it is only true where that remedy
/// exists. Windows has two hosts for the per-file trace — the installed
/// service and an elevated GUI. The Linux backend reports per-file bytes as
/// [`FileIoAccountingState::Unavailable`] for every snapshot by construction
/// and has no elevated host at all, so the line there would name a remedy that
/// does not exist on a table that is not broken.
const ELEVATION_IS_A_REMEDY: bool = cfg!(windows);

/// What the page says above the file table about per-file byte accounting, or
/// `None` when the table speaks for itself.
///
/// Every state but [`FileIoAccountingState::Measured`] means the Read and
/// Written columns hold "—" for reasons the table cannot show, and the three of
/// them are different answers:
///
/// * `Unavailable` — no source at all. This is the one a user can act on: a
///   per-file trace requires elevation and either the installed service or an
///   elevated process, so without them the columns are a gap in privilege, not
///   in time. `elevation_is_a_remedy` keeps the line off a platform where that
///   remedy does not exist, where it would blame the token for a platform
///   without a trace.
/// * `Undelivered` — a trace is running and has not decoded a completed
///   transfer anywhere yet. A silent window cannot be told apart from a broken
///   subscription, so the page reports which one it is stuck in instead of an
///   unexplained dash.
/// * `Undecodable` — records arrived and none of them parsed: the payload layout
///   is not what this build expects.
/// * `KernelLoggerInUse` — no session could be started because another
///   application owns the single global NT Kernel Logger, the fallback when the
///   private file session is refused. Nothing is running, so this must not
///   read as a silent window: it is the one state here that names an owner the
///   user can close.
///
/// Before, one line covered `Unavailable` only, so a trace that started and
/// delivered nothing looked exactly like a working session on a quiet process.
///
/// `rows_measured` suppresses the line when a row still carries a count.
/// [`State::merge_files`] replaces the accounting wholesale while keeping the
/// larger of two row counts, so a snapshot without a source can arrive over
/// rows measured a moment earlier; the rows are the measurement then, and a "no
/// trace" or "nothing delivered yet" line under them would contradict what the
/// table shows.
///
/// Language is a parameter rather than the process-global active one so the
/// rendered text is pinned by tests in both languages.
fn per_file_accounting_note(
    accounting: Option<&FileIoAccounting>,
    rows_measured: bool,
    elevation_is_a_remedy: bool,
    lang: i18n::Lang,
) -> Option<String> {
    if rows_measured {
        return None;
    }
    let accounting = accounting?;
    let state = match accounting.state {
        FileIoAccountingState::Measured => return None,
        FileIoAccountingState::Unavailable if !elevation_is_a_remedy => return None,
        FileIoAccountingState::Unavailable => i18n::tr_in(lang, K::PropIoPerFileNoTrace),
        FileIoAccountingState::Undelivered => i18n::tr_in(lang, K::PropIoPerFileUndelivered),
        FileIoAccountingState::Undecodable => i18n::tr_in(lang, K::PropIoPerFileUndecodable),
        FileIoAccountingState::KernelLoggerInUse => {
            i18n::tr_in(lang, K::PropIoPerFileKernelLoggerInUse)
        }
    };
    match accounting_losses(accounting, lang) {
        Some(losses) => Some(format!("{state} ({losses})")),
        None => Some(state.to_string()),
    }
}

/// What the file table says when the row list is EMPTY, or `None` when
/// [`per_file_accounting_note`] already carries the answer.
///
/// An empty list is only a measurement of "this process did no file I/O" when
/// the handle enumeration covered the table AND the per-file trace measured the
/// process: then the trace saw every request on the machine and named none of
/// them for it. Every other answer is a gap, and "no file activity detected"
/// would state a definite negative about file I/O nothing here observed — the
/// same rule the Read and Written columns follow, which read "—" rather than 0.
///
/// A platform without a per-file source at all keeps the plain list answer
/// (`elevation_is_a_remedy` is false there): the handle list IS the whole
/// feature there, so nothing that could have been shown is missing.
///
/// **Availability outranks the filter.** A list that could not be enumerated
/// (or was trimmed) is not a filtered list, so "no matches" would blame the
/// search box for a gap the enumeration caused. `filter_active` also has to
/// mean "a filter is set over a list that HAD candidates": with nothing to
/// filter, an empty list says the same thing it would without the filter.
fn empty_file_list_message(
    accounting: Option<&FileIoAccounting>,
    handles_complete: bool,
    filter_active: bool,
    elevation_is_a_remedy: bool,
    lang: i18n::Lang,
) -> Option<String> {
    let Some(accounting) = accounting.filter(|_| handles_complete) else {
        return Some(i18n::tr_in(lang, K::PropIoFilesUnavailable).to_string());
    };
    if filter_active {
        return Some(i18n::tr_in(lang, K::NoMatches).to_string());
    }
    if accounting.state == FileIoAccountingState::Measured || !elevation_is_a_remedy {
        return Some(i18n::tr_in(lang, K::PropIoNoFiles).to_string());
    }
    None
}

/// How much of the process's own I/O over the traced window went to files, or
/// `None` when that cannot be said.
///
/// The I/O graphs plot the process's kernel counters, which count EVERY read
/// and write call — files, pipes, devices, consoles, the network stack. The
/// file table only ever sees files, so a process that talks to its GUI over a
/// pipe shows busy graphs over a table of zeros. This line says so with
/// numbers, over exactly the window the per-file counts cover: the process's
/// whole life when the trace saw it start, otherwise since tracing began.
/// Only for a measured answer whose counter window is known; a count larger
/// than the counter (records of a request still in flight) is shown as all of
/// it rather than as more than everything.
///
/// The totals include bytes the tracer counted against something it could not
/// name — a pipe, a device, an unlinked inode — and rows a capacity limit
/// dropped. Those can never appear in the table, so the note states how much
/// of the total that is: without it the table's own sum sat beside a total
/// thousands of times larger and read as a broken column (a process with
/// 4,9 MB written whose largest visible writer showed 4,9 KB).
///
/// `process_totals` is the process's own lifetime read/written byte count, the
/// same pair the Disk I/O block above the table prints. When the trace covered
/// the process's whole life both sides measure the same span, and using the
/// accounting's own copy of the counter printed "of 66,6 MB" directly under a
/// "Read bytes 67,2 MB" that was one sampling tick fresher — a contradiction
/// the reader has no way to resolve.
///
/// `table_sums` is the read/written pair the file-list title prints, summed
/// over every row the page holds. When a side is known, the part without a row
/// is the file total minus it, so the title and this note add up to the file
/// total by construction. The answer's own unnamed and omitted counts describe
/// the rows of ONE answer, while the page keeps rows across answers (a closed
/// row an answer no longer carries stays, and the page's own retention cap
/// drops rows the answer did carry): adding those counts to the title double
/// counted the first kind and lost the second, and the two numbers never met.
fn file_share_note(
    accounting: Option<&FileIoAccounting>,
    process_totals: Option<(u64, u64)>,
    table_sums: (Option<u64>, Option<u64>),
    lang: i18n::Lang,
) -> Option<String> {
    let accounting = accounting?;
    if accounting.state != FileIoAccountingState::Measured {
        return None;
    }
    let (read_total, write_total) = match (accounting.traced_since_process_start, process_totals) {
        (true, Some((read, write))) => (read, write),
        _ => (
            accounting.counter_window_read_bytes?,
            accounting.counter_window_write_bytes?,
        ),
    };
    let scope = if accounting.traced_since_process_start {
        i18n::tr_in(lang, K::PropIoCoverageSinceStart).to_string()
    } else {
        format!(
            "{} ({})",
            i18n::tr_in(lang, K::PropIoCoverageSinceTrace),
            format::format_uptime(accounting.since_ms / 1_000)
        )
    };
    let mut share = i18n::tr_in(lang, K::PropIoFileShare).to_string();
    for value in [
        accounting.read_bytes.min(read_total),
        read_total,
        accounting.write_bytes.min(write_total),
        write_total,
    ] {
        share = share.replacen("{}", &format::format_bytes_loc(value), 1);
    }
    let without_row = |total: u64, on_rows: Option<u64>, unnamed: u64, omitted: u64| {
        on_rows
            .map_or_else(
                || unnamed.saturating_add(omitted),
                |on_rows| total.saturating_sub(on_rows),
            )
            .min(total)
    };
    let unnamed_read = without_row(
        accounting.read_bytes,
        table_sums.0,
        accounting.unnamed_read_bytes,
        accounting.omitted_read_bytes,
    );
    let unnamed_write = without_row(
        accounting.write_bytes,
        table_sums.1,
        accounting.unnamed_write_bytes,
        accounting.omitted_write_bytes,
    );
    if unnamed_read > 0 || unnamed_write > 0 {
        let mut clause = i18n::tr_in(lang, K::PropIoFileShareUnnamed).to_string();
        for value in [unnamed_read, unnamed_write] {
            clause = clause.replacen("{}", &format::format_bytes_loc(value), 1);
        }
        share.push(' ');
        share.push_str(&clause);
    }
    Some(format!("{scope}: {share}"))
}

/// The non-zero loss and cap counters of one answer as one phrase.
///
/// Each of them makes the counts on screen lower bounds: events ETW reports as
/// dropped, paths never tracked because a capacity limit was full, and names
/// discarded from the trace's map (whose later transfers land in the unnamed
/// remainder). A zero or an unqueried `events_lost` is left out rather than
/// printed, so a healthy session keeps a plain line and an unknown loss count
/// stays unknown.
fn accounting_losses(accounting: &FileIoAccounting, lang: i18n::Lang) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(lost) = accounting.events_lost.filter(|lost| *lost > 0) {
        parts.push(format!(
            "{} {}",
            format::format_thousands(lost),
            i18n::tr_in(lang, K::PropIoEventsLost)
        ));
    }
    if accounting.dropped_paths > 0 {
        parts.push(format!(
            "{} {}",
            format::format_thousands(accounting.dropped_paths),
            i18n::tr_in(lang, K::PropIoPathsDropped)
        ));
    }
    if accounting.cleared_file_objects > 0 {
        parts.push(format!(
            "{} {}",
            format::format_thousands(accounting.cleared_file_objects),
            i18n::tr_in(lang, K::PropIoFileNamesCleared)
        ));
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn cmp_known_last<T: Ord>(a: Option<T>, b: Option<T>, ascending: bool) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) if ascending => a.cmp(&b),
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// Slice of process I/O history visible in the current graph window,
/// including one lead-in point left of the axis cutoff.
pub fn visible_io_slice(history: &[IoSample], seconds: u32) -> &[IoSample] {
    crate::widgets::chart::visible_window(history, seconds, |sample| sample.t_ms)
}

fn fmt_io_rate(v: f64) -> String {
    format::format_rate(v)
}

fn fmt_io_bytes(v: f64) -> String {
    format::format_bytes_loc(v.max(0.0) as u64)
}

/// Time since a file's last measured transfer, compact: "4 s", "12 min",
/// "3 h", "2 d". `None` (no transfer measured) reads as unavailable.
fn fmt_last_io(last_io_at: Option<Instant>, now: Instant, lang: i18n::Lang) -> String {
    let Some(last) = last_io_at else {
        return "\u{2014}".to_string();
    };
    let secs = now.saturating_duration_since(last).as_secs();
    match secs {
        0..60 => format!("{secs} s"),
        60..3_600 => format!("{} min", secs / 60),
        3_600..172_800 => format!("{} h", secs / 3_600),
        _ => format!(
            "{} {}",
            secs / 86_400,
            i18n::tr_in(lang, K::PropIoDaysShort)
        ),
    }
}

fn fmt_optional_count(value: Option<u64>) -> String {
    value.map_or_else(|| "\u{2014}".into(), format::format_thousands)
}

fn fmt_optional_bytes(value: Option<u64>) -> String {
    value.map_or_else(|| "\u{2014}".into(), format::format_bytes_loc)
}

/// Why the "Other (IPC)" counter behind `label` reads "\u{2014}" instead of a
/// number. The two cumulative counters are unknown exactly when the kernel has
/// none; the delta is also unknown on a process's first sample, where the
/// counter does exist, so a tip there would blame the platform for a value it
/// does report.
fn other_counter_tip(label: K, measured: Option<u64>) -> Option<&'static str> {
    match label {
        K::PropIoOther | K::PropIoOtherBytes if measured.is_none() => {
            Some(i18n::tr(K::PropIoOtherUnavailable))
        }
        _ => None,
    }
}

/// Summary totals beside the file-list title, or `None` while nothing was
/// measured (an empty list, or every row's counters unknown).
///
/// A measured zero is a number and prints "0 B"; the summary disappears only
/// when there is nothing to state, never to hide a zero. A list measured on
/// one side only states that side and "\u{2014}" for the other.
fn files_summary(read: Option<u64>, written: Option<u64>) -> Option<String> {
    if read.is_none() && written.is_none() {
        return None;
    }
    Some(format!(
        "({}: {}, {}: {})",
        i18n::tr(K::PropIoColRead),
        fmt_optional_bytes(read),
        i18n::tr(K::PropIoColWritten),
        fmt_optional_bytes(written),
    ))
}

/// Paint one rolling I/O graph section matching the Performance page disk theming.
#[allow(clippy::too_many_arguments)]
fn paint_io_graph_section(
    ui: &mut egui::Ui,
    id: &'static str,
    title: &str,
    current_val: Option<f64>,
    samples: Vec<Option<f64>>,
    color: Color32,
    axis: Option<TimeAxis<'_>>,
    unit_is_rate: bool,
    pal: &theme::Palette,
) {
    let min_floor = if unit_is_rate { 4096.0 } else { 1024.0 };
    let peak = format::nice_rate_max(
        samples
            .iter()
            .flatten()
            .copied()
            .filter(|value| value.is_finite())
            .fold(0.0f64, f64::max),
    )
    .max(min_floor);

    let current_str = match current_val.filter(|value| value.is_finite()) {
        None => "\u{2014}".into(),
        Some(value) if value <= 0.0 => {
            if unit_is_rate {
                "0 B/s".into()
            } else {
                "0 B".into()
            }
        }
        Some(value) if unit_is_rate => format::format_rate(value),
        Some(value) => format::format_bytes_loc(value as u64),
    };
    let peak_str = if unit_is_rate {
        format::format_rate(peak)
    } else {
        format::format_bytes_loc(peak as u64)
    };

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;

        // Caption row matching performance page: title & live rate left, scale peak right
        let (caption_rect, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 16.0), egui::Sense::hover());
        let font = egui::FontId::proportional(11.5);
        let left_text = format!("{title}  \u{2014}  {current_str}");
        ui.painter().text(
            Pos2::new(caption_rect.left(), caption_rect.center().y),
            egui::Align2::LEFT_CENTER,
            left_text,
            font.clone(),
            pal.text_dim,
        );
        ui.painter().text(
            Pos2::new(caption_rect.right(), caption_rect.center().y),
            egui::Align2::RIGHT_CENTER,
            peak_str,
            font,
            pal.text_dim,
        );

        // Chart widget matching performance page
        let chart_w = ui.available_width();
        let chart_h = 90.0;
        let series = [MultiSeries::with_gaps(title, samples, color)];
        let fmt: ValueFmt = if unit_is_rate {
            fmt_io_rate
        } else {
            fmt_io_bytes
        };

        ui.push_id(id, |ui| {
            chart::chart_multi_with_bg(
                ui,
                egui::vec2(chart_w, chart_h),
                &series,
                peak,
                axis,
                fmt,
                pal.card_bg_sunken,
            );
        });
    });
}

/// Show the entire I/O tab page.
pub fn show(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    state: &mut State,
    process: &ProcessEntry,
    pal: &theme::Palette,
) {
    ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

    let seconds = app.shared.settings.graph_seconds;
    let win = visible_io_slice(&state.history, seconds);
    let stamps: Vec<u64> = win.iter().map(|s| s.t_ms).collect();
    let axis = (!stamps.is_empty()).then(|| TimeAxis::new(&stamps, seconds));

    // 1. Read graph (matching disk read theming)
    let read_current = if state.unit_is_rate {
        Some(process.disk_read_bps)
    } else {
        process.io_read_bytes_delta.map(|value| value as f64)
    };
    let read_samples: Vec<Option<f64>> = win
        .iter()
        .map(|s| {
            if state.unit_is_rate {
                s.read_bps
            } else {
                s.read_delta.map(|value| value as f64)
            }
        })
        .collect();

    paint_io_graph_section(
        ui,
        "prop-io-read",
        i18n::tr(K::PropIoGraphRead),
        read_current,
        read_samples,
        pal.disk_graph,
        axis,
        state.unit_is_rate,
        pal,
    );

    // 2. Write graph (matching disk write theming)
    let write_current = if state.unit_is_rate {
        Some(process.disk_write_bps)
    } else {
        process.io_write_bytes_delta.map(|value| value as f64)
    };
    let write_samples: Vec<Option<f64>> = win
        .iter()
        .map(|s| {
            if state.unit_is_rate {
                s.write_bps
            } else {
                s.write_delta.map(|value| value as f64)
            }
        })
        .collect();

    paint_io_graph_section(
        ui,
        "prop-io-write",
        i18n::tr(K::PropIoGraphWrite),
        write_current,
        write_samples,
        pal.disk_write_graph,
        axis,
        state.unit_is_rate,
        pal,
    );

    // 3. Other / Inter-process (IPC) graph (optional via toggle)
    if state.show_other_graph {
        let other_current = if state.unit_is_rate {
            process.io_other_bps
        } else {
            process.io_other_bytes_delta.map(|value| value as f64)
        };
        let other_samples: Vec<Option<f64>> = win
            .iter()
            .map(|s| {
                if state.unit_is_rate {
                    s.other_bps
                } else {
                    s.other_delta.map(|value| value as f64)
                }
            })
            .collect();

        paint_io_graph_section(
            ui,
            "prop-io-other",
            i18n::tr(K::PropIoGraphOther),
            other_current,
            other_samples,
            pal.network_send_graph,
            axis,
            state.unit_is_rate,
            pal,
        );
    }

    // 4. Statistics Box: "Disk & Inter-Process I/O"
    let ppp = ui.ctx().pixels_per_point();
    let hair = if ppp > 0.0 { 1.0 / ppp } else { 1.0 };
    egui::Frame::group(ui.style())
        .fill(pal.card_bg)
        .stroke(Stroke::new(hair, pal.stroke))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong(i18n::tr(K::PropIoSectionDisk));
                ui.add_space(8.0);
                ui.label(egui::RichText::new("ℹ").color(pal.text_dim).size(12.0))
                    .on_hover_text(i18n::tr(K::PropIoOtherTooltip));
            });
            ui.add_space(4.0);

            // Columns layout for stats
            let read_ops_str = fmt_optional_count(process.io_read_ops);
            let read_bytes_str = format::format_bytes_loc(process.disk_read_total);
            let read_delta_str = fmt_optional_bytes(process.io_read_bytes_delta);

            let write_ops_str = fmt_optional_count(process.io_write_ops);
            let write_bytes_str = format::format_bytes_loc(process.disk_write_total);
            let write_delta_str = fmt_optional_bytes(process.io_write_bytes_delta);

            let other_ops_str = fmt_optional_count(process.io_other_ops);
            let other_bytes_str = fmt_optional_bytes(process.io_other_total);
            let other_delta_str = fmt_optional_bytes(process.io_other_bytes_delta);

            // The two cumulative counters are absent only when the kernel has
            // none; the delta is also absent on a process's first sample, so
            // it stays unexplained.
            let other_ops_tip = other_counter_tip(K::PropIoOther, process.io_other_ops);
            let other_bytes_tip = other_counter_tip(K::PropIoOtherBytes, process.io_other_total);

            let font = egui::FontId::proportional(13.0);
            let text_w = |s: &str| {
                ui.painter()
                    .layout_no_wrap(s.to_owned(), font.clone(), pal.text)
                    .size()
                    .x
            };
            let read_val_w = text_w(&read_ops_str)
                .max(text_w(&read_bytes_str))
                .max(text_w(&read_delta_str))
                .ceil();
            let write_val_w = text_w(&write_ops_str)
                .max(text_w(&write_bytes_str))
                .max(text_w(&write_delta_str))
                .ceil();
            let other_val_w = text_w(&other_ops_str)
                .max(text_w(&other_bytes_str))
                .max(text_w(&other_delta_str))
                .ceil();

            let show_val = |ui: &mut egui::Ui, text: &str, width: f32| {
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 18.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        ui.label(text);
                    },
                );
            };

            egui::Grid::new("process-io-stats-grid")
                .num_columns(6)
                .spacing(Vec2::new(16.0, 6.0))
                .striped(false)
                .show(ui, |ui| {
                    // Row 1: Operations
                    ui.weak(i18n::tr(K::PropIoReads));
                    show_val(ui, &read_ops_str, read_val_w);

                    ui.weak(i18n::tr(K::PropIoWrites));
                    show_val(ui, &write_ops_str, write_val_w);

                    let other_ops_label = ui.weak(i18n::tr(K::PropIoOther));
                    if let Some(tip) = other_ops_tip {
                        other_ops_label.on_hover_text(tip);
                    }
                    show_val(ui, &other_ops_str, other_val_w);
                    ui.end_row();

                    // Row 2: Bytes
                    ui.weak(i18n::tr(K::PropIoReadBytes));
                    show_val(ui, &read_bytes_str, read_val_w);

                    ui.weak(i18n::tr(K::PropIoWriteBytes));
                    show_val(ui, &write_bytes_str, write_val_w);

                    let other_bytes_label = ui.weak(i18n::tr(K::PropIoOtherBytes));
                    if let Some(tip) = other_bytes_tip {
                        other_bytes_label.on_hover_text(tip);
                    }
                    show_val(ui, &other_bytes_str, other_val_w);
                    ui.end_row();

                    // Row 3: Delta
                    ui.weak(i18n::tr(K::PropIoReadDelta));
                    show_val(ui, &read_delta_str, read_val_w);

                    ui.weak(i18n::tr(K::PropIoWriteDelta));
                    show_val(ui, &write_delta_str, write_val_w);

                    ui.weak(i18n::tr(K::PropIoOtherDelta));
                    show_val(ui, &other_delta_str, other_val_w);
                    ui.end_row();
                });
        });

    // 5. File I/O Section: list of files read from and written to
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(4.0);

    // Section header with title, summary totals and search filter
    ui.horizontal(|ui| {
        let open_count = state.files.iter().filter(|f| f.open_handles > 0).count();
        let title = if state.files.is_empty() {
            i18n::tr(K::PropIoFiles).to_string()
        } else {
            format!("{} ({} open)", i18n::tr(K::PropIoFiles), open_count)
        };
        ui.strong(title)
            .on_hover_text(i18n::tr(K::PropIoFilesTooltip));

        let (total_read, total_written) = state.table_sums();
        if let Some(summary) = files_summary(total_read, total_written) {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(summary).color(pal.text_dim).size(12.0));
        }

        ui.add_space(16.0);
        ui.add(
            egui::TextEdit::singleline(&mut state.file_filter)
                .margin(crate::theme::FIELD_MARGIN)
                .hint_text(i18n::tr(K::PropIoSearchPlaceholder))
                .desired_width(160.0),
        );
        if !state.file_filter.is_empty() && ui.small_button("×").clicked() {
            state.file_filter.clear();
        }
        ui.add_space(8.0);
        ui.checkbox(&mut state.hide_closed, i18n::tr(K::PropIoHideClosed))
            .on_hover_text(i18n::tr(K::PropIoHideClosedTooltip));
    });

    if let Some(stale) = state.file_stale.as_deref() {
        ui.add_space(2.0);
        ui.label(egui::RichText::new(stale).small().color(pal.heat_high));
    }

    if state.file_loading {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(i18n::tr(K::GatheringData));
        });
        return;
    }

    if let Some(err) = state.file_error.as_deref() {
        ui.add_space(6.0);
        ui.colored_label(pal.heat_high, err);
        return;
    }

    let display_files = state.sorted_and_filtered_files();
    // A trimmed list is incomplete for as long as this view lives, not only for
    // the frame the trim happened in: `merge_files` keeps that in the tab state
    // because every poll replaces `accounting`.
    let handles_incomplete = state.retention_truncated
        || state
            .accounting
            .as_ref()
            .is_some_and(|accounting| !accounting.handles_complete);
    if handles_incomplete && !display_files.is_empty() {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(i18n::tr(K::PropIoFilesUnavailable))
                .small()
                .color(pal.text_dim),
        );
    }
    if display_files.is_empty() {
        ui.add_space(6.0);
        // Per-file byte/op accounting is normally Unavailable, but the file
        // LIST is still a measured fact when handle enumeration completed. An
        // EMPTY list is only "no file activity" when the per-file trace
        // measured the process as well; otherwise the page states which state
        // it is in, because a negative nothing observed is the one thing the
        // Read and Written columns must never become.
        if let Some(msg) = empty_file_list_message(
            state.accounting.as_ref(),
            !handles_incomplete,
            // "No matches" only over a list that HAD candidates: with nothing
            // to filter, the search box (or the closed-file toggle) is not why
            // the table is empty.
            (!state.file_filter.trim().is_empty() || state.hide_closed) && !state.files.is_empty(),
            ELEVATION_IS_A_REMEDY,
            i18n::lang(),
        ) {
            ui.weak(msg);
        } else if let Some(note) = per_file_accounting_note(
            state.accounting.as_ref(),
            false,
            ELEVATION_IS_A_REMEDY,
            i18n::lang(),
        ) {
            ui.label(egui::RichText::new(note).small().color(pal.text_dim));
        }
        if process.disk_read_bps > 0.0
            || process.disk_write_bps > 0.0
            || process.io_other_bps.unwrap_or(0.0) > 0.0
        {
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(i18n::tr(K::PropIoNonFileNote))
                    .small()
                    .color(pal.text_dim),
            );
        }
        return;
    }

    // Above the table, so the Read and Written columns are explained rather
    // than left to look broken: without a trace there is nothing to show in
    // them for any row, and a trace that has delivered or decoded nothing says
    // which of the two it is.
    let rows_measured = display_files
        .iter()
        .any(|file| file.read_bytes.is_some() || file.write_bytes.is_some());
    if let Some(note) = per_file_accounting_note(
        state.accounting.as_ref(),
        rows_measured,
        ELEVATION_IS_A_REMEDY,
        i18n::lang(),
    ) {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(note).small().color(pal.text_dim));
    }
    if let Some(note) = file_share_note(
        state.accounting.as_ref(),
        Some((process.disk_read_total, process.disk_write_total)),
        state.table_sums(),
        i18n::lang(),
    ) {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(note).small().color(pal.text_dim));
    }

    ui.add_space(4.0);

    let mut sort_change = None;
    let mut selected_clicked = None;
    // The file list is ONE keyboard stop, like every other list: the selection
    // is where the keyboard is.
    let ctx = ui.ctx().clone();
    crate::search::set_active_content(&ctx, FILE_LIST_ID);
    let mut selected_path = state.selected_path.clone();
    let mut moved = false;
    if let Some(nav) = crate::search::list_nav(&ctx, app.modal_open()) {
        let current = selected_path
            .as_deref()
            .and_then(|path| display_files.iter().position(|file| file.path == path));
        if let Some(file) = crate::search::moved_index(display_files.len(), current, nav, 10)
            .and_then(|index| display_files.get(index))
        {
            selected_path = Some(file.path.clone());
            moved = true;
        }
    }
    let list_focused = crate::search::content_has_focus(&ctx);
    let keyboard_menu = list_focused && crate::widgets::menu::keyboard_menu_requested(&ctx);
    let copy_row = list_focused
        && ctx.input(|input| input.events.iter().any(|e| matches!(e, egui::Event::Copy)))
        && egui::text_selection::LabelSelectionState::active_selection(&ctx).is_none();
    let mut selected_shown = false;
    let now = Instant::now();
    let lang = i18n::lang();

    let mut table = app
        .make_table(FILE_LIST_ID, file_table_columns())
        .with_row_height(FILE_ROW_H);
    if tablekit::auto_fit_wanted(ui) {
        let widths = file_table_fit(ui, &display_files, now, lang);
        table.apply_auto_fit(widths);
    }
    let sorted = FILE_COLUMNS
        .iter()
        .position(|column| *column == state.file_sort_column)
        .unwrap_or(0);
    let list_id = crate::search::content_focus_id(FILE_LIST_ID);
    // The header and the rows name this node as their parent, so it has to
    // exist before them.
    let describe_list = |row_count: usize| {
        ctx.accesskit_node_builder(list_id, |node| {
            node.set_role(egui::accesskit::Role::Table);
            node.set_label(i18n::tr(K::PropIoFiles));
            node.set_row_count(row_count);
            node.set_column_count(FILE_COLUMNS.len());
        });
    };
    let file_count = display_files.len();
    describe_list(file_count);
    let mut header_column = None;
    let mut reveal_header_column = false;

    let list_rect = ui
        .scope(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let header = egui::Rect::from_min_size(
                ui.cursor().min,
                egui::vec2(table.total_width(), tablekit::HEADER_H1),
            );
            sort_change = table
                .header(ui, pal, Some((sorted, state.file_sort_ascending)), None)
                .and_then(|column| FILE_COLUMNS.get(column).copied());
            // The page scrolls sideways, not the table, so the keyboard has to
            // take the page along. One frame later, because the page scrolls to
            // the whole header in the frame that focuses it.
            header_column = table.focused_column(&ctx);
            if let Some(column) = header_column {
                if state.reveal_header_column {
                    ui.scroll_to_rect(table.col_rect(column, header), None);
                }
                let resized = table.changed_this_frame() && !ctx.input(|i| i.pointer.any_down());
                reveal_header_column = resized || header_column != state.header_column;
                if reveal_header_column {
                    ctx.request_repaint();
                }
            }

            for (index, file) in display_files.into_iter().enumerate() {
                let is_selected = selected_path.as_deref() == Some(&file.path);
                if index % 2 == 0 {
                    let stripe = egui::Rect::from_min_size(
                        ui.cursor().min,
                        egui::vec2(table.total_width(), FILE_ROW_H),
                    );
                    ui.painter()
                        .rect_filled(stripe, 0.0, ui.visuals().faint_bg_color);
                }
                let (row, row_resp) = table.row(ui, pal, is_selected, &file.path);
                table.describe_row(ui, &row_resp, &file.name, index);
                // The cells lie on top of the row, so it never counts as
                // hovered itself.
                if row_resp.contains_pointer() && !is_selected {
                    ui.painter()
                        .rect_filled(row, 0.0, tablekit::row_hover_fill(pal));
                }
                if is_selected {
                    selected_shown = true;
                    if moved {
                        // Only up or down: the row can be wider than the page.
                        let x = egui::Rangef::point(ui.clip_rect().center().x);
                        ui.scroll_to_rect(egui::Rect::from_x_y_ranges(x, row.y_range()), None);
                    }
                    if copy_row {
                        ui.ctx().copy_text(file_row_text(file, now, lang));
                        app.shared.toast(i18n::tr(K::Copied));
                    }
                }

                let hover_info = format!(
                    "{}\nAccess: {}{}\nPosition: {}\nSize: {}",
                    file.path,
                    if !file.access_known {
                        "Unknown"
                    } else if file.is_read && file.is_write {
                        "Read / Write"
                    } else if file.is_write {
                        "Write"
                    } else if file.is_read {
                        "Read"
                    } else {
                        "None"
                    },
                    if file.open_handles == 0 {
                        " (closed)"
                    } else {
                        ""
                    },
                    file.offset
                        .map_or("—".to_string(), format::format_bytes_loc),
                    file.file_size
                        .map_or("—".to_string(), format::format_bytes_loc),
                );

                for (column, value) in file_cells(file, now, lang).into_iter().enumerate() {
                    table.describe_cell(ui, column, &value);
                    let (cell, label) = show_file_cell(
                        ui,
                        &table,
                        column,
                        row,
                        row_resp.id.with(("cell", column)),
                        &value,
                        (column == 0).then(|| handle_note(file)).flatten(),
                    );
                    if cell.clicked()
                        || label.clicked()
                        || cell.secondary_clicked()
                        || label.secondary_clicked()
                    {
                        selected_clicked = Some(file.path.clone());
                    }
                    for (resp, keyboard_open) in [
                        (&cell, column == 1 && is_selected && keyboard_menu),
                        (&label, false),
                    ] {
                        resp.clone().on_hover_text(&hover_info);
                        file_entry_cell_context_menu(
                            app,
                            resp,
                            &label,
                            &value,
                            &file.path,
                            keyboard_open,
                        );
                    }
                }
            }
            // Room to grab the last column's separator when scrolled to the end.
            ui.expand_to_include_x(header.left() + table.total_width() + 6.0);
            egui::Rect::from_min_max(
                header.left_bottom(),
                egui::pos2(header.left() + table.total_width(), ui.min_rect().bottom()),
            )
        })
        .inner;
    app.persist_table(&table);
    state.header_column = header_column;
    state.reveal_header_column = reveal_header_column;

    if let Some(col) = sort_change {
        if state.file_sort_column == col {
            state.file_sort_ascending = !state.file_sort_ascending;
        } else {
            state.file_sort_column = col;
            state.file_sort_ascending = col == FileSortColumn::File || col == FileSortColumn::Path;
        }
    }
    // Interacted after the header, so Tab goes header, then list.
    let list = ui.interact(list_rect, list_id, egui::Sense::focusable_noninteractive());
    list.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Unknown, true, i18n::tr(K::PropIoFiles))
    });
    describe_list(file_count);
    if list.has_focus() {
        ctx.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                list.id,
                egui::EventFilter {
                    vertical_arrows: true,
                    ..Default::default()
                },
            )
        });
        // The selected row shows where the keyboard is; without one, the list does.
        if !selected_shown {
            ui.painter().rect_stroke(
                list.rect.expand(2.0),
                2.0,
                Stroke::new(1.5, pal.accent),
                egui::StrokeKind::Outside,
            );
        }
    }
    if let Some(path) = selected_clicked {
        ctx.memory_mut(|memory| {
            memory.request_focus(crate::search::content_focus_id(FILE_LIST_ID))
        });
        state.selected_path = Some(path);
    } else {
        state.selected_path = selected_path;
    }
}

const FILE_LIST_ID: &str = "proc_io_files";

/// Height of a file row.
const FILE_ROW_H: f32 = 24.0;
/// Space between a cell's edge and its text, as in the other tables.
const FILE_CELL_PAD: f32 = 10.0;

/// The file table's columns in display order.
const FILE_COLUMNS: [FileSortColumn; 7] = [
    FileSortColumn::File,
    FileSortColumn::Path,
    FileSortColumn::Read,
    FileSortColumn::Written,
    FileSortColumn::Total,
    FileSortColumn::Size,
    FileSortColumn::LastIo,
];
/// Default widths of [`FILE_COLUMNS`].
const FILE_COLUMN_WIDTHS: [f32; 7] = [180.0, 280.0, 100.0, 115.0, 110.0, 100.0, 100.0];
/// Width of the file table with the default column widths; the Process
/// Properties window opens at least this wide (plus its chrome).
pub(crate) const FILE_TABLE_WIDTH: f32 = {
    let mut total = 0.0;
    let mut i = 0;
    while i < FILE_COLUMN_WIDTHS.len() {
        total += FILE_COLUMN_WIDTHS[i];
        i += 1;
    }
    total
};

fn file_table_columns() -> Vec<TmColumn> {
    let [name, path, read, written, total, size, last_io] = FILE_COLUMN_WIDTHS;
    vec![
        TmColumn::text("name", i18n::tr(K::PropIoColFile), name),
        TmColumn::text("path", i18n::tr(K::ColPath), path),
        TmColumn::num("read", i18n::tr(K::PropIoColRead), read),
        TmColumn::num("written", i18n::tr(K::PropIoColWritten), written),
        TmColumn::num("total", i18n::tr(K::PropIoColTotal), total),
        TmColumn::num("size", i18n::tr(K::PropIoColSize), size),
        TmColumn::num("last_io", i18n::tr(K::PropIoColLastIo), last_io)
            .with_tooltip(i18n::tr(K::PropIoLastIoTooltip)),
    ]
}

/// The cells of one file row, in the order of [`FILE_COLUMNS`].
fn file_cells(file: &TrackedFileIo, now: Instant, lang: i18n::Lang) -> [String; 7] {
    [
        file.name.clone(),
        file.path.clone(),
        fmt_optional_bytes(file.read_bytes),
        fmt_optional_bytes(file.write_bytes),
        fmt_optional_bytes(file.total_bytes),
        file.file_size
            .map_or_else(|| "\u{2014}".to_string(), format::format_bytes_loc),
        fmt_last_io(file.last_io_at, now, lang),
    ]
}

/// The whole row as Ctrl+C copies it: the keyboard's counterpart of the
/// per-cell Copy entries.
fn file_row_text(file: &TrackedFileIo, now: Instant, lang: i18n::Lang) -> String {
    file_cells(file, now, lang).join("\t")
}

/// What the File column says after the name, unless it is one open handle.
fn handle_note(file: &TrackedFileIo) -> Option<String> {
    match file.open_handles {
        0 => Some("(closed)".to_owned()),
        1 => None,
        handles => Some(format!("({handles} handles)")),
    }
}

fn file_cell_text(ui: &egui::Ui, column: usize, value: &str) -> egui::RichText {
    let text = egui::RichText::new(value);
    match FILE_COLUMNS[column] {
        FileSortColumn::File | FileSortColumn::Total => {
            text.font(theme::font_semibold_in(ui, tablekit::FONT_ROW))
        }
        _ => text,
    }
}

fn rich_text_width(ui: &egui::Ui, text: egui::RichText) -> f32 {
    egui::WidgetText::from(text)
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Body,
        )
        .size()
        .x
}

/// Space between a file name and its [`handle_note`].
const HANDLE_NOTE_GAP: f32 = 8.0;

/// Widths that show every value of `files` in full, for a double-click on a
/// column separator.
fn file_table_fit(
    ui: &egui::Ui,
    files: &[&TrackedFileIo],
    now: Instant,
    lang: i18n::Lang,
) -> [f32; 7] {
    let mut widths = [0.0f32; 7];
    for (width, column) in widths.iter_mut().zip(file_table_columns()) {
        // Padding and the sort arrow.
        *width = tablekit::text_width(ui, column.label, tablekit::FONT_HDR_LABEL) + 34.0;
    }
    for file in files {
        for (column, value) in file_cells(file, now, lang).iter().enumerate() {
            let mut width = rich_text_width(ui, file_cell_text(ui, column, value));
            if column == 0
                && let Some(note) = handle_note(file)
            {
                width += HANDLE_NOTE_GAP + rich_text_width(ui, egui::RichText::new(note));
            }
            widths[column] = widths[column].max(width + 2.0 * FILE_CELL_PAD + 1.0);
        }
    }
    widths
}

/// One cell of a file row: its text can be selected, and a value that does not
/// fit ends in "…". Returns the responses of the cell and of its text.
fn show_file_cell(
    ui: &mut egui::Ui,
    table: &TmTable,
    column: usize,
    row: egui::Rect,
    id: egui::Id,
    value: &str,
    note: Option<String>,
) -> (egui::Response, egui::Response) {
    let rect = table.col_rect(column, row);
    let cell = ui.interact(rect, id, egui::Sense::CLICK);
    let layout = if table.cols[column].numeric {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    let text = file_cell_text(ui, column, value);
    let note = note.map(|note| {
        let note = egui::RichText::new(note).weak();
        (HANDLE_NOTE_GAP + rich_text_width(ui, note.clone()), note)
    });
    let mut label = |salt: &str, x: egui::Rangef, text: egui::RichText| {
        let area = egui::Rect::from_x_y_ranges(x, rect.y_range());
        // Ids of the file, not of the position: a new sort order must not hand
        // a text selection or an open menu to another file.
        let builder = egui::UiBuilder::new()
            .scope_id(id.with(salt))
            .max_rect(area)
            .layout(layout);
        let mut child = ui.new_child(builder);
        child.shrink_clip_rect(area);
        child.add(
            egui::Label::new(text)
                .selectable(true)
                .truncate()
                // The row's tooltip has the full name and path already.
                .show_tooltip_when_elided(column > 1),
        )
    };
    let inner = rect.shrink2(egui::vec2(FILE_CELL_PAD, 0.0)).x_range();
    let Some((note_width, note)) = note else {
        return (cell, label("text", inner, text));
    };
    // The name gives way to the note, not the other way round.
    let name_max = (inner.max - note_width).max(inner.min);
    let name = label("text", egui::Rangef::new(inner.min, name_max), text);
    let note_min = (name.rect.right() + HANDLE_NOTE_GAP).min(inner.max);
    label("note", egui::Rangef::new(note_min, inner.max), note);
    (cell, name)
}

fn file_entry_cell_context_menu(
    app: &mut TaskManApp,
    resp: &egui::Response,
    label_resp: &egui::Response,
    fallback_text: &str,
    file_path: &str,
    keyboard_open: bool,
) {
    // The item only reports the pick: dispatching it needs `app` mutably,
    // which the toast callback below has borrowed for the menu's lifetime.
    let reveal: std::cell::Cell<Option<String>> = std::cell::Cell::new(None);
    file_entry_cell_context_menu_actions(
        &|msg| app.shared.toast(msg),
        &|path| reveal.set(Some(path.to_owned())),
        resp,
        label_resp,
        fallback_text,
        file_path,
        keyboard_open,
    );
    if let Some(path) = reveal.take() {
        let actions = app.actions.clone();
        app.run_shell_action(&resp.ctx, move || actions.open_file_location(&path));
    }
}

fn file_entry_cell_context_menu_actions(
    toast: &dyn Fn(&str),
    reveal_in_explorer: &dyn Fn(&str),
    resp: &egui::Response,
    label_resp: &egui::Response,
    fallback_text: &str,
    file_path: &str,
    keyboard_open: bool,
) {
    crate::widgets::menu::context_menu_kb(resp, keyboard_open, |ui| {
        let active_sel = egui::text_selection::LabelSelectionState::active_selection(ui.ctx());
        if crate::widgets::menu::item(ui, i18n::tr(K::Copy)).clicked() {
            if let Some(sel) = active_sel {
                ui.ctx().copy_text(sel);
            } else {
                ui.ctx().copy_text(fallback_text.to_owned());
            }
            toast(i18n::tr(K::Copied));
            ui.close();
        }
        if crate::widgets::menu::item(ui, i18n::tr(K::SelectAll)).clicked() {
            egui::text_selection::LabelSelectionState::select_all_in_widget(
                ui.ctx(),
                label_resp.layer_id,
                label_resp.id,
            );
            ui.close();
        }
        let has_path = !file_path.trim().is_empty();
        if crate::widgets::menu::item_enabled(ui, i18n::tr(K::OpenFileLocation), has_path).clicked()
        {
            reveal_in_explorer(file_path);
            ui.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_platform::actions::ProcessFileIo;

    #[test]
    fn state_defaults_and_clear() {
        let mut state = State::default();
        assert!(state.show_other_graph);
        assert!(state.unit_is_rate);
        assert!(state.history.is_empty());
        assert_eq!(state.file_sort_column, FileSortColumn::Written);
        assert!(!state.file_sort_ascending);

        state.history.push(IoSample {
            t_ms: 100,
            read_bps: Some(1024.0),
            write_bps: Some(512.0),
            other_bps: Some(256.0),
            read_delta: Some(1024),
            write_delta: Some(512),
            other_delta: Some(256),
        });
        assert_eq!(state.history.len(), 1);

        state.clear_history();
        assert!(state.history.is_empty());
    }

    #[test]
    fn extract_file_name_handles_various_paths() {
        assert_eq!(extract_file_name(r"C:\Windows\System32\cmd.exe"), "cmd.exe");
        assert_eq!(extract_file_name(r"/usr/bin/bash"), "bash");
        assert_eq!(extract_file_name(r"C:\dir\sub\"), "sub");
        assert_eq!(extract_file_name("single_name"), "single_name");
    }

    /// The header total covers the whole list or states "—".
    ///
    /// Regression: it summed `filter_map(read_bytes)`, so a list in which one
    /// file reported its counters and the next did not printed the first
    /// file's traffic as the page total — a smaller number than the process
    /// moved, presented as the measured one. A measured zero is still a number.
    #[test]
    fn the_file_totals_are_unavailable_rather_than_partial() {
        use std::iter;
        assert_eq!(measured_sum(iter::empty()), None);
        assert_eq!(measured_sum([Some(0), Some(0)].into_iter()), Some(0));
        assert_eq!(measured_sum([Some(1000), Some(24)].into_iter()), Some(1024));
        assert_eq!(
            measured_sum([Some(1000), None, Some(24)].into_iter()),
            None,
            "one unknown counter makes the whole total unknown"
        );
        assert_eq!(
            measured_sum([Some(u64::MAX), Some(1)].into_iter()),
            None,
            "an overflowing sum is unknown, never saturated"
        );
    }

    /// The summary beside the file-list title renders only when at least one
    /// total was measured: a measured zero prints "0 B", a list with nothing
    /// measured prints no summary at all (the list body states the
    /// unavailable form).
    ///
    /// Pins both ends of that condition. The rule used to be `total > 0`,
    /// which hid a measured zero; it is now "any total known", which shows
    /// it — a visible change that has to stay deliberate.
    #[test]
    fn the_file_summary_states_measured_totals_and_skips_an_unmeasured_list() {
        use std::iter;

        // An empty list and an all-unknown list have nothing to state.
        assert_eq!(files_summary(measured_sum(iter::empty()), None), None);
        assert_eq!(files_summary(None, None), None);

        // Measured zeros are numbers, so both totals print.
        let zero_bytes = fmt_optional_bytes(Some(0));
        let zero = files_summary(Some(0), Some(0)).expect("a measured zero states its totals");
        assert_eq!(zero.matches(zero_bytes.as_str()).count(), 2);
        assert!(!zero.contains('\u{2014}'));

        // One side unknown still states the other, and marks the gap.
        let read_bytes = fmt_optional_bytes(Some(1024));
        let half = files_summary(Some(1024), None).expect("a measured read total is stated");
        assert!(half.contains(read_bytes.as_str()));
        assert!(half.contains('\u{2014}'));
    }

    /// The page says how much of the process's own I/O over the traced window
    /// went to files — the case of a service that talks to its GUI over a pipe
    /// and shows busy graphs over a table of zeros. Text pinned literally.
    #[test]
    fn the_file_share_line_compares_files_with_the_process_counters() {
        use tm_core::i18n::Lang;

        let measured = FileIoAccounting {
            state: FileIoAccountingState::Measured,
            since_ms: 3_723_000,
            read_bytes: 1_000,
            write_bytes: 0,
            counter_window_read_bytes: Some(4_000),
            counter_window_write_bytes: Some(98_480),
            ..Default::default()
        };
        let line = file_share_note(Some(&measured), None, (None, None), Lang::En).expect("a line");
        assert_eq!(
            line,
            format!(
                "Since tracing began (0:01:02:03): files got {} of {} read and {} of {} \
                 written, the rest went to pipes, devices or the network",
                format::format_bytes_loc(1_000),
                format::format_bytes_loc(4_000),
                format::format_bytes_loc(0),
                format::format_bytes_loc(98_480),
            )
        );
        let lifetime = FileIoAccounting {
            traced_since_process_start: true,
            ..measured.clone()
        };
        assert!(
            file_share_note(Some(&lifetime), None, (None, None), Lang::En)
                .expect("a line")
                .starts_with("Since process start: ")
        );
        // A trace that covered the process's whole life compares against the
        // process's own lifetime counters - the pair the Disk I/O block above
        // the table prints. Using the accounting's older copy printed "of
        // 66,6 MB" under a "Read bytes 67,2 MB" that was one tick fresher.
        let skewed = file_share_note(
            Some(&lifetime),
            Some((8_000_000, 900_000)),
            (None, None),
            Lang::En,
        )
        .expect("a line");
        assert!(
            skewed.contains(&format!("of {} read", format::format_bytes_loc(8_000_000))),
            "the denominator must be the block's own counter: {skewed}"
        );
        // A trace that began after the process did keeps its own window: those
        // bytes are all it has counted, and the scope says so.
        let windowed = file_share_note(
            Some(&measured),
            Some((8_000_000, 900_000)),
            (None, None),
            Lang::En,
        )
        .expect("a line");
        assert!(
            windowed.contains(&format!("of {} read", format::format_bytes_loc(4_000))),
            "a late trace compares against its own window: {windowed}"
        );
        // Bytes the tracer counted but cannot name are inside the total and can
        // never be a row: the note has to say so, or the table's own sum beside
        // it reads as a broken column. Regression: a process with 4,9 MB
        // written whose largest visible writer showed 4,9 KB, explained away as
        // "the rest went to pipes" while the pipes were inside the total.
        let unnamed = FileIoAccounting {
            write_bytes: 4_900_000,
            unnamed_write_bytes: 4_800_000,
            omitted_write_bytes: 50_000,
            ..measured.clone()
        };
        let unnamed_line =
            file_share_note(Some(&unnamed), None, (None, None), Lang::En).expect("a line");
        assert!(
            unnamed_line.contains(&format!(
                "{} written of it have no name",
                format::format_bytes_loc(4_850_000)
            )),
            "the unnamed part must be stated: {unnamed_line}"
        );
        // The German line carries the same two facts.
        let unnamed_de =
            file_share_note(Some(&unnamed), None, (None, None), Lang::De).expect("a line");
        assert!(
            unnamed_de.contains("ohne Dateinamen") && unnamed_de.contains("gelöschte"),
            "the German clause does not name the gap: {unnamed_de}"
        );
        // Named-only traffic states nothing extra: that is the line above.
        assert!(
            !file_share_note(Some(&measured), None, (None, None), Lang::En)
                .expect("a line")
                .contains("have no name")
        );
        // A portion larger than its own total (a row dropped twice, a stale
        // field) never exceeds the total it belongs to.
        let over = FileIoAccounting {
            unnamed_write_bytes: u64::MAX,
            ..unnamed.clone()
        };
        let over_line = file_share_note(Some(&over), None, (None, None), Lang::En).expect("a line");
        assert!(
            over_line.contains(&format!(
                "{} written of it have no name",
                format::format_bytes_loc(4_900_000)
            )),
            "the unnamed part is clamped to the total: {over_line}"
        );

        // More file bytes than the counter says (a request still in flight)
        // reads as all of it, never as more than everything.
        let ahead = FileIoAccounting {
            read_bytes: 9_000,
            ..measured.clone()
        };
        let ahead_line =
            file_share_note(Some(&ahead), None, (None, None), Lang::En).expect("a line");
        assert!(ahead_line.contains(&format!(
            "{} of {} read",
            format::format_bytes_loc(4_000),
            format::format_bytes_loc(4_000)
        )));
        // No line without a measurement or without a known counter window.
        for unknown in [
            FileIoAccounting {
                counter_window_write_bytes: None,
                ..measured.clone()
            },
            FileIoAccounting {
                state: FileIoAccountingState::Undelivered,
                ..measured.clone()
            },
        ] {
            assert_eq!(
                file_share_note(Some(&unknown), None, (None, None), Lang::En),
                None
            );
        }
        assert_eq!(file_share_note(None, None, (None, None), Lang::En), None);
    }

    /// Every accounting state the file table can be in renders one exact line,
    /// and only `Measured` renders none.
    ///
    /// Regression: one line covered `Unavailable` and the other two states got
    /// nothing at all, so a trace that started and delivered nothing printed
    /// exactly what a working session on a quiet process prints — a column of
    /// "—" with no explanation. Text is pinned literally, not against the
    /// translation table, so a reworded key or a broken composition fails here.
    #[test]
    fn the_file_table_renders_one_line_per_accounting_state() {
        use tm_core::i18n::Lang;

        let plain = |state| FileIoAccounting {
            state,
            ..Default::default()
        };
        let note = |state| per_file_accounting_note(Some(&plain(state)), false, true, Lang::En);

        let cases = [
            (
                FileIoAccountingState::Unavailable,
                Some("no trace is running: needs administrator rights or the installed service"),
            ),
            (
                FileIoAccountingState::Undelivered,
                Some("a trace is running but has not delivered a file event yet"),
            ),
            (
                FileIoAccountingState::Undecodable,
                Some("file events arrived but could not be decoded"),
            ),
            (
                FileIoAccountingState::KernelLoggerInUse,
                Some(
                    "another application is using the NT Kernel Logger, \
                     so per-file I/O cannot be traced",
                ),
            ),
            (FileIoAccountingState::Measured, None),
        ];
        for (state, expected) in cases {
            assert_eq!(note(state).as_deref(), expected, "{state:?}");
        }

        // The German wording is pinned once, with a counter, because the line is
        // the only place a capped session is visible in that language too.
        let capped = FileIoAccounting {
            state: FileIoAccountingState::Unavailable,
            events_lost: Some(12),
            ..Default::default()
        };
        assert_eq!(
            per_file_accounting_note(Some(&capped), false, true, Lang::De).as_deref(),
            Some(
                "Es läuft keine Ablaufverfolgung: erfordert Administratorrechte oder den \
                 installierten Dienst (12 Ereignisse verloren)"
            )
        );
    }

    /// An EMPTY file table renders the same rule as a dashed column: "no file
    /// activity detected" is a measurement, and without a per-file source the
    /// row list cannot make it.
    ///
    /// Regression: the empty branch keyed on `handles_complete` alone and
    /// returned before the state line, so an unelevated GUI with no service —
    /// where an empty list means "no open handles", not "no file I/O" — read
    /// exactly like a measured zero and never named the missing source.
    #[test]
    fn an_empty_file_table_states_the_reason_instead_of_claiming_no_activity() {
        use tm_core::i18n::Lang;

        let no_files = Some(i18n::tr_in(Lang::En, K::PropIoNoFiles).to_string());
        let unavailable = Some(i18n::tr_in(Lang::En, K::PropIoFilesUnavailable).to_string());
        let no_trace = FileIoAccounting {
            state: FileIoAccountingState::Unavailable,
            ..Default::default()
        };
        let measured = FileIoAccounting {
            state: FileIoAccountingState::Measured,
            ..Default::default()
        };
        assert_eq!(
            empty_file_list_message(Some(&no_trace), true, false, true, Lang::En),
            None,
            "the state line says why, not the list"
        );
        assert_eq!(
            empty_file_list_message(Some(&measured), true, false, true, Lang::En),
            no_files,
            "a measured process that named no file is a measured zero"
        );
        assert_eq!(
            empty_file_list_message(Some(&measured), false, false, true, Lang::En),
            unavailable,
            "the enumeration, not the trace, is why the list is unknown"
        );
        assert_eq!(
            empty_file_list_message(None, true, false, true, Lang::En),
            unavailable
        );
        assert_eq!(
            empty_file_list_message(Some(&no_trace), true, false, false, Lang::En),
            no_files,
            "a platform without a per-file source keeps the plain list answer"
        );
        assert_eq!(
            empty_file_list_message(Some(&no_trace), true, true, true, Lang::En),
            Some(i18n::tr_in(Lang::En, K::NoMatches).to_string()),
            "a filter that matches nothing is its own answer"
        );
        // ...but availability outranks it: a list that could not be
        // enumerated is not a filtered list, and blaming the search box for
        // that gap would name the wrong cause.
        assert_eq!(
            empty_file_list_message(Some(&measured), false, true, true, Lang::En),
            unavailable,
            "an un-enumerated list is not a filtered list"
        );
        assert_eq!(
            empty_file_list_message(None, true, true, true, Lang::En),
            unavailable,
            "an un-enumerated list is not a filtered list"
        );
    }

    /// The loss and cap counters ride on the same line, and only when they are
    /// non-zero: a healthy session keeps a plain line, an unqueried loss count
    /// stays unknown rather than becoming a zero.
    #[test]
    fn the_file_table_appends_losses_and_caps_to_the_state() {
        use tm_core::i18n::Lang;

        let undelivered = FileIoAccounting {
            state: FileIoAccountingState::Undelivered,
            ..Default::default()
        };
        let line = |accounting: &FileIoAccounting| {
            per_file_accounting_note(Some(accounting), false, true, Lang::En)
        };
        assert_eq!(
            line(&undelivered).as_deref(),
            Some("a trace is running but has not delivered a file event yet")
        );

        // One counter at a time, then all three in a fixed order.
        let mut lost = undelivered.clone();
        lost.events_lost = Some(12);
        assert_eq!(
            line(&lost).as_deref(),
            Some("a trace is running but has not delivered a file event yet (12 events lost)")
        );

        let mut dropped = undelivered.clone();
        dropped.dropped_paths = 3;
        assert_eq!(
            line(&dropped).as_deref(),
            Some("a trace is running but has not delivered a file event yet (3 paths dropped)")
        );

        let mut cleared = undelivered.clone();
        cleared.cleared_file_objects = 5;
        assert_eq!(
            line(&cleared).as_deref(),
            Some(
                "a trace is running but has not delivered a file event yet (5 file names cleared)"
            )
        );

        let mut all = undelivered.clone();
        all.events_lost = Some(12);
        all.dropped_paths = 3;
        all.cleared_file_objects = 5;
        assert_eq!(
            line(&all).as_deref(),
            Some(
                "a trace is running but has not delivered a file event yet \
                 (12 events lost, 3 paths dropped, 5 file names cleared)"
            )
        );

        // Zeros are not losses, and a counter that could not be queried is not a
        // zero: neither may print.
        let mut healthy = undelivered.clone();
        healthy.events_lost = Some(0);
        assert_eq!(line(&healthy), line(&undelivered));

        // `Measured` carries no line at all, counters or not.
        let measured_with_losses = FileIoAccounting {
            state: FileIoAccountingState::Measured,
            events_lost: Some(12),
            dropped_paths: 3,
            cleared_file_objects: 5,
            ..Default::default()
        };
        assert_eq!(line(&measured_with_losses), None);
    }

    /// A line is suppressed by a measured row, and by a platform on which
    /// elevation is not the remedy — but only for `Unavailable`, which is the
    /// state that names it.
    #[test]
    fn a_measured_row_or_a_remediless_platform_suppresses_the_line() {
        use tm_core::i18n::Lang;

        let with = |state| FileIoAccounting {
            state,
            ..Default::default()
        };
        for state in [
            FileIoAccountingState::Unavailable,
            FileIoAccountingState::Undelivered,
            FileIoAccountingState::Undecodable,
            FileIoAccountingState::KernelLoggerInUse,
        ] {
            // merge_files keeps the larger of two row counts while replacing the
            // accounting, so an unmeasured snapshot can arrive over measured
            // rows. Those rows ARE the source; a line would deny them.
            assert_eq!(
                per_file_accounting_note(Some(&with(state)), true, true, Lang::En),
                None,
                "{state:?} must stay silent under a measured row"
            );
        }

        // Linux reports Unavailable for every snapshot and has no elevated host,
        // so the line would name a remedy the platform does not have.
        assert_eq!(
            per_file_accounting_note(
                Some(&with(FileIoAccountingState::Unavailable)),
                false,
                false,
                Lang::En
            ),
            None
        );
        // The remaining states describe what the trace could not do, not that
        // the token needs rights, so they do not depend on the remedy.
        for state in [
            FileIoAccountingState::Undelivered,
            FileIoAccountingState::Undecodable,
            FileIoAccountingState::KernelLoggerInUse,
        ] {
            assert!(
                per_file_accounting_note(Some(&with(state)), false, false, Lang::En).is_some(),
                "{state:?} states what the trace did, not what it needs"
            );
        }

        // No answer yet is not the same as no source.
        assert_eq!(
            per_file_accounting_note(None, false, true, Lang::En),
            None,
            "an unchecked process has nothing to explain yet"
        );
    }

    #[test]
    fn file_merge_accumulates_and_preserves_closed_handles() {
        let mut state = State::default();
        let batch1 = vec![
            ProcessFileIo {
                path: r"C:\data\input.txt".to_string(),
                read_bytes: Some(1000),
                write_bytes: Some(0),
                read_ops: None,
                write_ops: None,
                offset: Some(1000),
                file_size: Some(5000),
                access_known: true,
                is_read: true,
                is_write: false,
                open_handles: 1,
                idle_ms: None,
            },
            ProcessFileIo {
                path: r"C:\data\output.log".to_string(),
                read_bytes: Some(0),
                write_bytes: Some(500),
                read_ops: None,
                write_ops: None,
                offset: Some(500),
                file_size: Some(500),
                access_known: true,
                is_read: false,
                is_write: true,
                open_handles: 1,
                idle_ms: None,
            },
        ];
        state.merge_files(ProcessFileIoSnapshot {
            files: batch1,
            accounting: FileIoAccounting {
                state: FileIoAccountingState::Measured,
                handles_complete: true,
                ..Default::default()
            },
        });
        assert_eq!(state.files.len(), 2);
        assert_eq!(state.files[0].read_bytes, Some(1000));
        assert_eq!(state.files[0].open_handles, 1);
        assert_eq!(state.files[1].write_bytes, Some(500));

        // Batch 2: input.txt closed, output.log grew, new file opened
        let batch2 = vec![
            ProcessFileIo {
                path: r"C:\data\output.log".to_string(),
                read_bytes: Some(0),
                write_bytes: Some(1500),
                read_ops: None,
                write_ops: None,
                offset: Some(1500),
                file_size: Some(1500),
                access_known: true,
                is_read: false,
                is_write: true,
                open_handles: 1,
                idle_ms: None,
            },
            ProcessFileIo {
                path: r"C:\data\config.json".to_string(),
                read_bytes: Some(200),
                write_bytes: Some(0),
                read_ops: None,
                write_ops: None,
                offset: Some(200),
                file_size: Some(200),
                access_known: true,
                is_read: true,
                is_write: false,
                open_handles: 1,
                idle_ms: None,
            },
        ];
        state.merge_files(ProcessFileIoSnapshot {
            files: batch2,
            accounting: FileIoAccounting {
                state: FileIoAccountingState::Measured,
                handles_complete: true,
                ..Default::default()
            },
        });
        assert_eq!(state.files.len(), 3);

        let input = state
            .files
            .iter()
            .find(|f| f.path.contains("input.txt"))
            .unwrap();
        assert_eq!(input.read_bytes, Some(1000));
        assert_eq!(
            input.open_handles, 0,
            "closed file must have 0 open handles"
        );

        let output = state
            .files
            .iter()
            .find(|f| f.path.contains("output.log"))
            .unwrap();
        assert_eq!(output.write_bytes, Some(1500));
        assert_eq!(output.open_handles, 1);
    }

    fn idle_row(path: &str, open_handles: u32, idle_ms: Option<u64>) -> ProcessFileIo {
        ProcessFileIo {
            path: path.to_string(),
            read_bytes: Some(10),
            write_bytes: Some(0),
            read_ops: None,
            write_ops: None,
            offset: None,
            file_size: None,
            access_known: true,
            is_read: open_handles > 0,
            is_write: false,
            open_handles,
            idle_ms,
        }
    }

    fn measured_files(files: Vec<ProcessFileIo>) -> ProcessFileIoSnapshot {
        ProcessFileIoSnapshot {
            files,
            accounting: FileIoAccounting {
                state: FileIoAccountingState::Measured,
                handles_complete: true,
                ..Default::default()
            },
        }
    }

    /// A row's idle time is anchored to the snapshot's arrival, a later
    /// snapshot that does not carry it keeps the known one, and an older
    /// transfer never replaces a newer one.
    #[test]
    fn last_io_is_anchored_to_arrival_and_never_regresses() {
        let mut state = State::default();
        let t0 = Instant::now() + Duration::from_secs(3_600);
        state.merge_files_at(
            measured_files(vec![
                idle_row(r"C:\a.log", 1, Some(4_000)),
                idle_row(r"C:\b.db", 1, None),
            ]),
            t0,
        );
        let row = |state: &State, path: &str| {
            state
                .files
                .iter()
                .find(|file| file.path == path)
                .map(|file| file.last_io_at)
                .expect("a row")
        };
        assert_eq!(row(&state, r"C:\a.log"), Some(t0 - Duration::from_secs(4)));
        assert_eq!(row(&state, r"C:\b.db"), None, "no transfer, no time");

        // 10 s later: a.log without the fact, b.db moved 1 s ago.
        let t1 = t0 + Duration::from_secs(10);
        state.merge_files_at(
            measured_files(vec![
                idle_row(r"C:\a.log", 1, None),
                idle_row(r"C:\b.db", 1, Some(1_000)),
            ]),
            t1,
        );
        assert_eq!(row(&state, r"C:\a.log"), Some(t0 - Duration::from_secs(4)));
        assert_eq!(row(&state, r"C:\b.db"), Some(t1 - Duration::from_secs(1)));

        // A stale answer (an older transfer) arriving late changes nothing.
        state.merge_files_at(
            measured_files(vec![idle_row(r"C:\b.db", 1, Some(60_000))]),
            t1,
        );
        assert_eq!(row(&state, r"C:\b.db"), Some(t1 - Duration::from_secs(1)));
    }

    /// "Hide closed" filters the view only; Last I/O sorts the most recent
    /// first by default and keeps unmeasured rows last in both directions.
    #[test]
    fn hide_closed_and_last_io_sort() {
        let mut state = State::default();
        let t0 = Instant::now() + Duration::from_secs(3_600);
        state.merge_files_at(
            measured_files(vec![
                idle_row(r"C:\open-old.log", 1, Some(300_000)),
                idle_row(r"C:\closed-recent.tmp", 0, Some(2_000)),
                idle_row(r"C:\open-idle.db", 1, None),
                idle_row(r"C:\open-recent.log", 1, Some(1_000)),
            ]),
            t0,
        );
        let names = |state: &State| -> Vec<String> {
            state
                .sorted_and_filtered_files()
                .iter()
                .map(|file| file.name.clone())
                .collect()
        };
        state.file_sort_column = FileSortColumn::LastIo;
        state.file_sort_ascending = false;
        assert_eq!(
            names(&state),
            [
                "open-recent.log",
                "closed-recent.tmp",
                "open-old.log",
                "open-idle.db"
            ]
        );
        state.file_sort_ascending = true;
        assert_eq!(
            names(&state),
            [
                "open-old.log",
                "closed-recent.tmp",
                "open-recent.log",
                "open-idle.db"
            ]
        );

        state.hide_closed = true;
        assert!(names(&state).iter().all(|name| name != "closed-recent.tmp"));
        assert_eq!(state.files.len(), 4, "hidden, not dropped");
        assert_eq!(
            measured_sum(state.files.iter().map(|file| file.read_bytes)),
            Some(40),
            "the totals still count the hidden row"
        );
    }

    #[test]
    fn last_io_formats_compactly_and_unknown_as_a_dash() {
        use tm_core::i18n::Lang;
        let now = Instant::now() + Duration::from_secs(10 * 86_400);
        let ago = |secs: u64| Some(now - Duration::from_secs(secs));
        assert_eq!(fmt_last_io(None, now, Lang::En), "\u{2014}");
        assert_eq!(fmt_last_io(ago(0), now, Lang::En), "0 s");
        assert_eq!(fmt_last_io(ago(59), now, Lang::En), "59 s");
        assert_eq!(fmt_last_io(ago(60), now, Lang::En), "1 min");
        assert_eq!(fmt_last_io(ago(3_599), now, Lang::En), "59 min");
        assert_eq!(fmt_last_io(ago(3_600), now, Lang::En), "1 h");
        assert_eq!(fmt_last_io(ago(47 * 3_600), now, Lang::En), "47 h");
        assert_eq!(fmt_last_io(ago(3 * 86_400), now, Lang::En), "3 d");
        assert_eq!(fmt_last_io(ago(3 * 86_400), now, Lang::De), "3 T");
        // A stamp after `now` (a frame drawn before the merge) is not negative.
        assert_eq!(
            fmt_last_io(Some(now + Duration::from_secs(5)), now, Lang::En),
            "0 s"
        );
    }

    /// The explanation of an "Other (IPC)" dash belongs to the two cumulative
    /// counters, whose `None` is the missing-counter signal. The delta is also
    /// unknown on a process's first sample, where Windows does report the
    /// counter, so it carries no platform explanation; a measured value, zero
    /// included, carries none either.
    #[test]
    fn only_the_cumulative_other_counters_explain_a_dash() {
        let tip = i18n::tr(K::PropIoOtherUnavailable);
        assert_eq!(other_counter_tip(K::PropIoOther, None), Some(tip));
        assert_eq!(other_counter_tip(K::PropIoOtherBytes, None), Some(tip));
        assert_eq!(
            other_counter_tip(K::PropIoOtherDelta, None),
            None,
            "an absent previous sample is not a missing counter"
        );
        assert_eq!(
            other_counter_tip(K::PropIoOther, Some(0)),
            None,
            "a measured zero is a number"
        );
        assert_eq!(other_counter_tip(K::PropIoOtherBytes, Some(0)), None);
        assert_eq!(other_counter_tip(K::PropIoOtherDelta, Some(0)), None);
    }

    #[test]
    fn file_sorting_and_filtering() {
        let mut state = State {
            files: vec![
                TrackedFileIo {
                    path: r"C:\alpha\doc.pdf".to_string(),
                    name: "doc.pdf".to_string(),
                    read_bytes: Some(5000),
                    write_bytes: Some(100),
                    total_bytes: Some(5100),
                    offset: Some(5000),
                    file_size: Some(10000),
                    access_known: true,
                    is_read: true,
                    is_write: false,
                    open_handles: 1,
                    last_io_at: None,
                },
                TrackedFileIo {
                    path: r"C:\beta\heavy_write.dat".to_string(),
                    name: "heavy_write.dat".to_string(),
                    read_bytes: Some(100),
                    write_bytes: Some(9000),
                    total_bytes: Some(9100),
                    offset: Some(9000),
                    file_size: Some(9000),
                    access_known: true,
                    is_read: false,
                    is_write: true,
                    open_handles: 1,
                    last_io_at: None,
                },
                TrackedFileIo {
                    path: r"C:\gamma\notes.txt".to_string(),
                    name: "notes.txt".to_string(),
                    read_bytes: Some(2000),
                    write_bytes: Some(2000),
                    total_bytes: Some(4000),
                    offset: Some(2000),
                    file_size: Some(2000),
                    access_known: true,
                    is_read: true,
                    is_write: true,
                    open_handles: 1,
                    last_io_at: None,
                },
            ],
            ..Default::default()
        };

        // Sort by Written descending (written most first)
        state.file_sort_column = FileSortColumn::Written;
        state.file_sort_ascending = false;
        let sorted = state.sorted_and_filtered_files();
        assert_eq!(sorted[0].name, "heavy_write.dat");
        assert_eq!(sorted[1].name, "notes.txt");
        assert_eq!(sorted[2].name, "doc.pdf");

        // Sort by Read descending (read from most first)
        state.file_sort_column = FileSortColumn::Read;
        state.file_sort_ascending = false;
        let sorted_read = state.sorted_and_filtered_files();
        assert_eq!(sorted_read[0].name, "doc.pdf");
        assert_eq!(sorted_read[1].name, "notes.txt");
        assert_eq!(sorted_read[2].name, "heavy_write.dat");

        // Sort by Total descending
        state.file_sort_column = FileSortColumn::Total;
        state.file_sort_ascending = false;
        let sorted_total = state.sorted_and_filtered_files();
        assert_eq!(sorted_total[0].name, "heavy_write.dat");
        assert_eq!(sorted_total[1].name, "doc.pdf");
        assert_eq!(sorted_total[2].name, "notes.txt");

        // Filter by "write"
        state.file_filter = "write".to_string();
        let filtered = state.sorted_and_filtered_files();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "heavy_write.dat");

        // Sort by Path ascending
        state.file_filter.clear();
        state.file_sort_column = FileSortColumn::Path;
        state.file_sort_ascending = true;
        let sorted_path = state.sorted_and_filtered_files();
        assert_eq!(sorted_path[0].name, "doc.pdf"); // C:\alpha
        assert_eq!(sorted_path[1].name, "heavy_write.dat"); // C:\beta
        assert_eq!(sorted_path[2].name, "notes.txt"); // C:\gamma

        // Sort by Path descending
        state.file_sort_ascending = false;
        let sorted_path_desc = state.sorted_and_filtered_files();
        assert_eq!(sorted_path_desc[0].name, "notes.txt"); // C:\gamma
        assert_eq!(sorted_path_desc[1].name, "heavy_write.dat"); // C:\beta
        assert_eq!(sorted_path_desc[2].name, "doc.pdf"); // C:\alpha
    }

    #[test]
    fn unavailable_file_io_never_uses_offset_as_total() {
        assert_eq!(measured_total(None, None), None);
        assert_eq!(measured_total(Some(10), None), None);
        assert_eq!(measured_total(None, Some(20)), None);
        assert_eq!(measured_total(Some(10), Some(20)), Some(30));
        assert_eq!(fmt_optional_bytes(None), "\u{2014}");
        assert_eq!(fmt_optional_bytes(Some(0)), "0 B");
        assert_eq!(fmt_optional_count(None), "\u{2014}");
        assert_eq!(fmt_optional_count(Some(0)), "0");
    }

    #[test]
    fn incomplete_snapshot_does_not_close_or_retype_unseen_handles() {
        let mut state = State::default();
        state.files.push(TrackedFileIo {
            path: "/tmp/open".into(),
            name: "open".into(),
            read_bytes: None,
            write_bytes: None,
            total_bytes: None,
            offset: Some(7),
            file_size: Some(10),
            access_known: true,
            is_read: true,
            is_write: false,
            open_handles: 1,
            last_io_at: None,
        });
        state.merge_files(ProcessFileIoSnapshot {
            files: Vec::new(),
            accounting: FileIoAccounting {
                handles_complete: false,
                ..Default::default()
            },
        });
        let file = &state.files[0];
        assert_eq!(file.open_handles, 1);
        assert!(file.is_read);
        assert_eq!(file.offset, Some(7));

        state.merge_files(ProcessFileIoSnapshot {
            files: Vec::new(),
            accounting: FileIoAccounting {
                handles_complete: true,
                ..Default::default()
            },
        });
        assert!(
            state.files.is_empty(),
            "an unmeasured closed row is dropped instead of being retained forever"
        );
    }

    #[test]
    fn visible_io_slice_windowing() {
        let history: Vec<IoSample> = (0..100)
            .map(|i| IoSample {
                t_ms: i * 1_000,
                read_bps: Some(100.0),
                write_bps: Some(50.0),
                other_bps: Some(25.0),
                read_delta: Some(100),
                write_delta: Some(50),
                other_delta: Some(25),
            })
            .collect();

        // 30 second window from t=99_000: cutoff is 69_000.
        // Slice includes lead-in at index 68 (t=68_000) through 99.
        let slice = visible_io_slice(&history, 30);
        assert_eq!(slice.first().unwrap().t_ms, 68_000);
        assert_eq!(slice.last().unwrap().t_ms, 99_000);
        assert_eq!(slice.len(), 32);

        // Backward clock step must not retain pre-jump samples on top of post-jump data.
        let mut stepped = history;
        stepped.push(IoSample {
            t_ms: 85_000,
            read_bps: Some(1.0),
            write_bps: Some(1.0),
            other_bps: Some(1.0),
            read_delta: Some(1),
            write_delta: Some(1),
            other_delta: Some(1),
        });
        stepped.push(IoSample {
            t_ms: 86_000,
            read_bps: Some(2.0),
            write_bps: Some(2.0),
            other_bps: Some(2.0),
            read_delta: Some(2),
            write_delta: Some(2),
            other_delta: Some(2),
        });
        let post = visible_io_slice(&stepped, 30);
        assert_eq!(post.len(), 2);
        assert_eq!(post[0].t_ms, 85_000);
        assert_eq!(post[1].t_ms, 86_000);
    }

    #[test]
    fn io_chart_hover_and_pin_stability() {
        let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 400.0));
        let at = Pos2::new(200.0, 50.0);
        let ctx = egui::Context::default();
        let pal = theme::DARK;

        let render_frame =
            |ctx: &egui::Context, pointer: Option<Pos2>, samples: &[IoSample]| -> Vec<egui::Rect> {
                let mut input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                if let Some(p) = pointer {
                    input.events.push(egui::Event::PointerMoved(p));
                }
                let mut output = ctx.run_ui(input, |ui| {
                    let win = visible_io_slice(samples, 60);
                    let stamps: Vec<u64> = win.iter().map(|s| s.t_ms).collect();
                    let axis = (!stamps.is_empty()).then(|| TimeAxis::new(&stamps, 60));
                    let read_samples: Vec<Option<f64>> = win.iter().map(|s| s.read_bps).collect();

                    paint_io_graph_section(
                        ui,
                        "test-io-read",
                        "Read",
                        read_samples.last().copied().flatten(),
                        read_samples,
                        pal.disk_graph,
                        axis,
                        true,
                        &pal,
                    );
                });
                output.textures_delta.clear();
                output
                    .shapes
                    .iter()
                    .map(|clipped| clipped.shape.visual_bounding_rect())
                    .filter(|r| r.is_finite() && r.is_positive())
                    .collect()
            };

        let mut samples: Vec<IoSample> = (0..40)
            .map(|i| IoSample {
                t_ms: i * 1_000,
                read_bps: Some((i as f64) * 1000.0),
                write_bps: Some(0.0),
                other_bps: Some(0.0),
                read_delta: Some(0),
                write_delta: Some(0),
                other_delta: Some(0),
            })
            .collect();

        // Prime hover (egui resolves hovering against previous frame's interaction)
        let _ = render_frame(&ctx, Some(at), &samples);
        let hovered = render_frame(&ctx, Some(at), &samples);

        // Hover readout must appear near cursor
        let near = hovered.iter().any(|r| r.distance_to_pos(at) < 40.0);
        assert!(near, "readout must appear near cursor over I/O graph");

        // Add new sample as graph updates while pointer stays still
        samples.push(IoSample {
            t_ms: 40_000,
            read_bps: Some(99_999.0),
            write_bps: Some(0.0),
            other_bps: Some(0.0),
            read_delta: Some(0),
            write_delta: Some(0),
            other_delta: Some(0),
        });

        // Frame with identical pointer position
        let rolled = render_frame(&ctx, Some(at), &samples);
        let near_rolled = rolled.iter().any(|r| r.distance_to_pos(at) < 40.0);
        assert!(
            near_rolled,
            "readout remains visible near cursor after graph update"
        );
    }

    #[test]
    fn stats_grid_other_column_spacing_is_bounded() {
        let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0));
        let ctx = egui::Context::default();
        let mut other_lbl_rect = None;
        let mut other_val_rect = None;

        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let font = egui::FontId::proportional(13.0);
                let read_ops_str = "48.705";
                let write_ops_str = "5.290";
                let other_ops_str = "135.251";
                let text_w = |s: &str| {
                    ui.painter()
                        .layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)
                        .size()
                        .x
                };
                let read_val_w = text_w(read_ops_str).ceil();
                let write_val_w = text_w(write_ops_str).ceil();
                let other_val_w = text_w(other_ops_str).ceil();

                let show_val = |ui: &mut egui::Ui, text: &str, width: f32| -> egui::Response {
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, 18.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| ui.label(text),
                    )
                    .response
                };

                egui::Grid::new("test-stats-grid")
                    .num_columns(6)
                    .spacing(Vec2::new(16.0, 6.0))
                    .show(ui, |ui| {
                        ui.weak("Reads");
                        show_val(ui, read_ops_str, read_val_w);

                        ui.weak("Writes");
                        show_val(ui, write_ops_str, write_val_w);

                        let lbl_resp = ui.weak("Other (IPC)");
                        other_lbl_rect = Some(lbl_resp.rect);
                        let val_resp = show_val(ui, other_ops_str, other_val_w);
                        other_val_rect = Some(val_resp.rect);
                        ui.end_row();
                    });
            });
            output.textures_delta.clear();
        }

        let lbl = other_lbl_rect.unwrap();
        let val = other_val_rect.unwrap();
        let gap = val.left() - lbl.right();
        assert!(
            (gap - 16.0).abs() < 2.0,
            "gap between Other label and value must match grid spacing (16 px), was {gap}"
        );
    }

    #[test]
    fn file_io_grid_renders_without_panics() {
        let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 700.0));
        let ctx = egui::Context::default();
        let state = State {
            files: vec![
                TrackedFileIo {
                    path: r"C:\alpha\doc.pdf".to_string(),
                    name: "doc.pdf".to_string(),
                    read_bytes: Some(5000),
                    write_bytes: Some(100),
                    total_bytes: Some(5100),
                    offset: Some(5000),
                    file_size: Some(10000),
                    access_known: true,
                    is_read: true,
                    is_write: false,
                    open_handles: 1,
                    last_io_at: None,
                },
                TrackedFileIo {
                    path: r"C:\beta\heavy_write.dat".to_string(),
                    name: "heavy_write.dat".to_string(),
                    read_bytes: Some(100),
                    write_bytes: Some(9000),
                    total_bytes: Some(9100),
                    offset: Some(9000),
                    file_size: Some(9000),
                    access_known: true,
                    is_read: false,
                    is_write: true,
                    open_handles: 2,
                    last_io_at: None,
                },
            ],
            ..Default::default()
        };

        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };

        let mut output = ctx.run_ui(input, |ui| {
            let display_files = state.sorted_and_filtered_files();
            assert_eq!(display_files.len(), 2);
            egui::Grid::new("test-file-grid")
                .num_columns(6)
                .striped(true)
                .show(ui, |ui| {
                    ui.label("File");
                    ui.label("Path");
                    ui.label("Read");
                    ui.label("Written");
                    ui.label("Total");
                    ui.label("Size");
                    ui.end_row();

                    for f in display_files {
                        ui.label(&f.name);
                        ui.label(&f.path);
                        ui.label(f.read_bytes.map_or("—".into(), format::format_bytes_loc));
                        ui.label(f.write_bytes.map_or("—".into(), format::format_bytes_loc));
                        ui.label(f.total_bytes.map_or("—".into(), format::format_bytes_loc));
                        ui.label(f.file_size.map_or("—".into(), format::format_bytes_loc));
                        ui.end_row();
                    }
                });
        });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
    }

    #[test]
    fn empty_files_with_incomplete_handles_reports_unavailable() {
        let mut state = State::default();
        state.merge_files(ProcessFileIoSnapshot {
            files: Vec::new(),
            accounting: FileIoAccounting {
                handles_complete: false,
                counter_read_bytes: Some(1024),
                counter_write_bytes: Some(2048),
                ..Default::default()
            },
        });
        assert!(state.files.is_empty());
        assert_eq!(
            state.accounting.as_ref().map(|a| a.handles_complete),
            Some(false)
        );
    }

    /// A process past the page's retention cap: the rows dropped must be the
    /// smallest, and the "no name" remainder beside the title must be exactly
    /// what the title's sum is short of the file total. Regression: the cap
    /// kept whichever closed rows arrived first (a 1,1 MB writer arriving after
    /// thousands of tiny /proc reads vanished), and the remainder was the
    /// answer's own count, so title + remainder did not add up to the total.
    #[test]
    fn retention_keeps_the_largest_rows_and_the_remainder_closes_the_sum() {
        use tm_core::i18n::Lang;

        let closed = |path: String, write_bytes: u64| tm_platform::actions::ProcessFileIo {
            path,
            read_bytes: Some(0),
            write_bytes: Some(write_bytes),
            read_ops: Some(0),
            write_ops: Some(1),
            file_size: None,
            offset: None,
            access_known: true,
            is_read: false,
            is_write: false,
            open_handles: 0,
            idle_ms: None,
        };
        let small_total = MAX_RETAINED_IO_ROWS as u64 * 15;
        let big = 1_100_000u64;
        let accounting = FileIoAccounting {
            state: FileIoAccountingState::Measured,
            write_bytes: small_total + big,
            counter_window_read_bytes: Some(0),
            counter_window_write_bytes: Some(small_total + big),
            handles_complete: true,
            ..Default::default()
        };
        let mut state = State::default();
        state.merge_files(ProcessFileIoSnapshot {
            files: (0..MAX_RETAINED_IO_ROWS)
                .map(|index| closed(format!("/proc/{index}/comm"), 15))
                .collect(),
            accounting: accounting.clone(),
        });
        state.merge_files(ProcessFileIoSnapshot {
            files: vec![closed("/data/history.json.tmp".into(), big)],
            accounting: accounting.clone(),
        });

        assert_eq!(state.files.len(), MAX_RETAINED_IO_ROWS);
        assert!(
            state
                .files
                .iter()
                .any(|f| f.path == "/data/history.json.tmp"),
            "the largest closed row must survive the retention cap"
        );

        let (_, table_written) = state.table_sums();
        assert_eq!(table_written, Some(small_total - 15 + big));
        // The answer itself claims nothing is missing; the page dropped one
        // 15 B row, and the note must say exactly that much.
        let line = file_share_note(
            state.accounting.as_ref(),
            None,
            state.table_sums(),
            Lang::En,
        )
        .expect("a line");
        assert!(
            line.contains(&format!(
                "{} written of it have no name",
                format::format_bytes_loc(15)
            )),
            "the remainder must close the title's sum to the total: {line}"
        );
    }

    #[test]
    fn retained_row_cap_marks_the_presented_snapshot_incomplete() {
        let files = (0..=MAX_RETAINED_IO_ROWS)
            .map(|index| tm_platform::actions::ProcessFileIo {
                path: format!("/tmp/file-{index}"),
                read_bytes: None,
                write_bytes: None,
                read_ops: None,
                write_ops: None,
                file_size: None,
                offset: None,
                access_known: false,
                is_read: false,
                is_write: false,
                open_handles: 1,
                idle_ms: None,
            })
            .collect();
        let mut state = State::default();
        state.merge_files(ProcessFileIoSnapshot {
            files,
            accounting: FileIoAccounting {
                handles_complete: true,
                ..Default::default()
            },
        });

        assert_eq!(state.files.len(), MAX_RETAINED_IO_ROWS);
        assert_eq!(
            state.accounting.as_ref().map(|a| a.handles_complete),
            Some(false)
        );
        assert!(
            state.retention_truncated,
            "the trimmed list is flagged as incomplete"
        );

        // Every poll replaces `accounting` wholesale, so the flag has to live
        // in the tab state: a complete snapshot one frame later must not make
        // the page report the trimmed list as complete again.
        state.merge_files(ProcessFileIoSnapshot {
            files: Vec::new(),
            accounting: FileIoAccounting {
                handles_complete: true,
                ..Default::default()
            },
        });
        assert_eq!(
            state.accounting.as_ref().map(|a| a.handles_complete),
            Some(true),
            "the new snapshot really does report itself complete"
        );
        assert!(
            state.retention_truncated,
            "a complete snapshot does not undo a trim that already dropped rows"
        );
    }

    #[test]
    fn file_entry_cell_context_menu_renders_options() {
        let ctx = egui::Context::default();
        let val_rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let toast_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let toast_cb = {
            let tc = toast_called.clone();
            move |_: &str| {
                tc.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let reveal_requested = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let reveal_cb = {
            let rr = reveal_requested.clone();
            move |path: &str| {
                *tm_core::sync::lock(&rr) = Some(path.to_owned());
            }
        };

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
                let resp = ui.add(egui::Label::new("C:\\data\\test.txt").selectable(true));
                val_rect.set(resp.rect);
                file_entry_cell_context_menu_actions(
                    &toast_cb,
                    &reveal_cb,
                    &resp,
                    &resp,
                    "test.txt",
                    "C:\\data\\test.txt",
                    false,
                );
            });
            output.drop_without_applying_deltas();
        };

        // Frame 1: layout
        frame(Vec::new());

        // Frame 2: pointer move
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
            "right clicking file entry opens context menu"
        );
    }

    /// The window opens as wide as the default columns, so these have to fit
    /// their labels, with the sort arrow, and the widest usual values.
    #[test]
    fn the_default_columns_fit_their_labels_and_values() {
        let ctx = egui::Context::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (column, width) in FILE_COLUMN_WIDTHS.into_iter().enumerate() {
                let key = [
                    K::PropIoColFile,
                    K::ColPath,
                    K::PropIoColRead,
                    K::PropIoColWritten,
                    K::PropIoColTotal,
                    K::PropIoColSize,
                    K::PropIoColLastIo,
                ][column];
                for lang in [i18n::Lang::En, i18n::Lang::De] {
                    let label = i18n::tr_in(lang, key);
                    let needed = tablekit::text_width(ui, label, tablekit::FONT_HDR_LABEL) + 34.0;
                    assert!(needed <= width, "{label}: {needed} > {width}");
                }
                let value = rich_text_width(ui, file_cell_text(ui, column, "1,023.99 MB"));
                assert!(value + 2.0 * FILE_CELL_PAD <= width, "column {column}");
            }
        });
        output.drop_without_applying_deltas();
        assert_eq!(FILE_TABLE_WIDTH, FILE_COLUMN_WIDTHS.iter().sum::<f32>());
        assert_eq!(file_table_columns().len(), FILE_COLUMNS.len());
    }

    /// A narrow File column shortens the name, not the note behind it.
    #[test]
    fn a_narrow_file_column_keeps_the_handle_note() {
        let ctx = egui::Context::default();
        let mut table = TmTable::new(FILE_LIST_ID, file_table_columns(), None);
        table.cols[0].width = 120.0;
        let mut shown = Vec::new();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let row = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, FILE_ROW_H));
            let (cell, name) = show_file_cell(
                ui,
                &table,
                0,
                row,
                egui::Id::unique("cell"),
                "a_rather_long_file_name.log",
                Some("(closed)".to_owned()),
            );
            assert!(name.rect.right() < cell.rect.right() - 40.0);
        });
        for clipped in &output.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                shown.push((text.visual_bounding_rect(), text.galley.elided));
            }
        }
        output.drop_without_applying_deltas();
        let [(name, true), (note, false)] = shown[..] else {
            panic!("expected a shortened name and a whole note: {shown:?}");
        };
        assert!(name.right() < note.left() && note.right() <= 120.0 - FILE_CELL_PAD + 0.5);
    }

    #[test]
    fn file_header_draws_sort_caret_polygon_without_unicode_triangles() {
        let pal = theme::DARK;
        let render_header = |active_col: FileSortColumn, ascending: bool| {
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 100.0));
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let sorted = FILE_COLUMNS.iter().position(|c| *c == active_col);
                    TmTable::new(FILE_LIST_ID, file_table_columns(), None).header(
                        ui,
                        &pal,
                        sorted.map(|column| (column, ascending)),
                        None,
                    );
                },
            );
            let mut text_has_triangle = false;
            let mut triangles: Vec<Vec<Pos2>> = Vec::new();
            for clipped in &output.shapes {
                match &clipped.shape {
                    egui::Shape::Text(text) => {
                        let s = text.galley.job.text.as_str();
                        if s.contains('▲') || s.contains('▼') || s.contains('▴') || s.contains('▾')
                        {
                            text_has_triangle = true;
                        }
                    }
                    egui::Shape::Path(path)
                        if path.fill != Color32::TRANSPARENT && path.points.len() == 3 =>
                    {
                        triangles.push(path.points.clone());
                    }
                    _ => {}
                }
            }
            output.drop_without_applying_deltas();
            (text_has_triangle, triangles)
        };

        let (text_tri_desc, tris_desc) = render_header(FileSortColumn::Written, false);
        assert!(
            !text_tri_desc,
            "header must not rely on Unicode triangle glyphs that render as tofu boxes"
        );
        assert_eq!(
            tris_desc.len(),
            1,
            "active sort column must paint one vector caret"
        );
        // Descending caret points down: single tip vertex has larger y than the two-vertex base.
        let desc_ys: Vec<f32> = tris_desc[0].iter().map(|p| p.y).collect();
        let desc_min_y = desc_ys.iter().copied().fold(f32::INFINITY, f32::min);
        let desc_max_y = desc_ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(
            desc_ys
                .iter()
                .filter(|y| (**y - desc_max_y).abs() < 0.01)
                .count(),
            1
        );
        assert_eq!(
            desc_ys
                .iter()
                .filter(|y| (**y - desc_min_y).abs() < 0.01)
                .count(),
            2
        );

        let (text_tri_asc, tris_asc) = render_header(FileSortColumn::File, true);
        assert!(!text_tri_asc);
        assert_eq!(tris_asc.len(), 1);
        // Ascending caret points up: single tip vertex has smaller y than the two-vertex base.
        let asc_ys: Vec<f32> = tris_asc[0].iter().map(|p| p.y).collect();
        let asc_min_y = asc_ys.iter().copied().fold(f32::INFINITY, f32::min);
        let asc_max_y = asc_ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(
            asc_ys
                .iter()
                .filter(|y| (**y - asc_min_y).abs() < 0.01)
                .count(),
            1
        );
        assert_eq!(
            asc_ys
                .iter()
                .filter(|y| (**y - asc_max_y).abs() < 0.01)
                .count(),
            2
        );
    }
}
