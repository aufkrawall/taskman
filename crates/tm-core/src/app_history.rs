//! Persistent per-application resource usage history ("App history" tab).
//!
//! Mirrors the idea of Windows Task Manager's app history: cumulative CPU time
//! and network traffic per application since a given date, surviving restarts.
//! We track our own measurements (unlike TM which mines SRUM), so the date
//! shown is "since" our first observation.
//!
//! Correctness rules (implement.md §16):
//! * One long-lived writer thread owns the temp file; saves are coalesced by
//!   monotonic generation so an older snapshot can never overwrite a newer
//!   one after it.
//! * App identity is a normalized executable path (fallback: bare filename),
//!   so two different executables that share a filename never collide.
//! * PID reuse is detected by process identity (pid + start time): when it
//!   changes, the new process is treated as a first sighting regardless of
//!   counter direction.
//! * Missing per-process network telemetry is never accumulated as a fake
//!   zero measurement.
//!
//! Availability is one flag per application for every traffic class it used.
//! Windows counts kernel TCP *and* UDP byte events, so a reported zero there
//! means the app moved nothing in either class and is a measurement. The Linux
//! backend differences TCP socket counters out of `sock_diag`, and the kernel
//! keeps no per-socket UDP counters at all, so UDP-only traffic (QUIC and
//! HTTP/3, most games, DNS) is invisible and arrives as a delta of exactly
//! zero — indistinguishable from "used only UDP". Such an app reads as unknown
//! ("—") until this source is seen delivering bytes it does observe; from then
//! on its total is a proven lower bound instead of an invented one. A
//! per-class field in the model would say more, but availability is a single
//! flag, so the honest direction wins: a source never sets it from a zero it
//! cannot vouch for.

use crate::model::{ProcCategory, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

/// Upper bound for the persisted database. It is user-writable, so a corrupt
/// or hostile file must be ignored rather than read into memory unbounded.
const MAX_DB_BYTES: usize = 16 * 1024 * 1024;

/// Read the database text, capped at [`MAX_DB_BYTES`]. `None` means the file
/// is absent, unreadable, oversized, or not UTF-8; callers start fresh, which
/// is the documented corrupt-file behavior.
fn read_db_text(path: &std::path::Path) -> Option<String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "app-history db unreadable");
            crate::persist::set_aside(path, "app-history db");
            return None;
        }
    };
    let mut bytes = Vec::with_capacity(64 * 1024);
    let read = file.take((MAX_DB_BYTES + 1) as u64).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > MAX_DB_BYTES {
        tracing::warn!(
            path = %path.display(),
            "app-history db unreadable or larger than {MAX_DB_BYTES} bytes"
        );
        crate::persist::set_aside(path, "app-history db");
        return None;
    }
    let text = String::from_utf8(bytes).ok();
    if text.is_none() {
        crate::persist::set_aside(path, "app-history db");
    }
    text
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppUsage {
    pub cpu_seconds: f64,
    pub network_bytes: u64,
    /// This application's network traffic was measured: either the source saw
    /// bytes of a class it can observe, or it observes every class. False means
    /// unavailable, not a measured zero (module docs).
    #[serde(default)]
    pub network_available: bool,
}

/// Stable app identity: package-style id or normalized executable path;
/// lowercase filename only as last resort. Display name is stored separately.
fn entry_key(p: &crate::model::ProcessEntry) -> String {
    if let Some(path) = &p.exe_path {
        let norm = path.to_string_lossy().to_ascii_lowercase();
        if !norm.is_empty() {
            return norm;
        }
    }
    p.name.to_ascii_lowercase()
}

/// Whether the platform's per-process network counter observes every traffic
/// class that carries user-visible network I/O.
///
/// Windows reads kernel TCP and UDP byte events, so a reported zero covers
/// both classes and is a measurement. The Linux backend differences TCP socket
/// counters only; the module docs say what that costs and why a zero from it
/// never sets the flag.
const NETWORK_SOURCE_SEES_EVERY_CLASS: bool = cfg!(target_os = "windows");

fn history_eligible(category: ProcCategory, windows: bool) -> bool {
    // Windows has a real visible-window App classification. The Unix
    // collectors cannot establish that boundary (in particular on Wayland),
    // so keep non-system process history useful instead of leaving it empty.
    category == ProcCategory::App
        || (!windows && matches!(category, ProcCategory::Background | ProcCategory::Unknown))
}

/// Whether one tick is a real network measurement for an application.
///
/// A source that observes every traffic class makes a reported counter a
/// measurement, zero included. A class-limited source can only prove a
/// measurement by delivering bytes of a class it can see: its zero is
/// indistinguishable from traffic it cannot observe (module docs), and
/// recording it would turn "unknown" into a fabricated measured zero.
fn network_measured(source_sees_every_class: bool, reported: bool, delta: u64) -> bool {
    (source_sees_every_class && reported) || delta > 0
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DbFile {
    /// Epoch seconds when tracking started.
    since_epoch_s: i64,
    /// Keyed by stable [`entry_key`].
    entries: BTreeMap<String, AppUsage>,
    /// Friendliest display name seen for each key.
    #[serde(default)]
    names: BTreeMap<String, String>,
    /// Executable/icon path for each key when known. Only what is written is
    /// narrowed: a value that merely repeats its key in another ASCII case is
    /// left out, because the store is rewritten every 30 s and a key-length
    /// payload carried in three maps plus a case variant of the key is pure
    /// write amplification. [`entry_key`] lowercases the executable path, so
    /// for every entry this build creates the written map is empty; the loader
    /// rebuilds the value from the key. A stored value that says something
    /// else (an older key scheme, a hand-edited file) is kept as it is.
    #[serde(default)]
    #[serde(serialize_with = "serialize_icon_paths")]
    icon_paths: BTreeMap<String, String>,
}

/// Writes the icon paths that say something their key does not already say.
///
/// Dropping a value that only repeats its key in another ASCII case loses
/// nothing: `apply_loaded_file` re-creates the icon path from every absolute
/// entry key, so a dropped value comes back from its key on the next start.
/// On Windows that key resolves to the same file, since the filesystem ignores
/// case. On Linux the resolver never opens the path: it takes the basename for
/// a case-insensitive `.desktop` index and only a themeless fallback keeps the
/// basename's case, so a lowercased key costs at most a themed glyph for an app
/// that ships no desktop entry.
fn serialize_icon_paths<S>(map: &BTreeMap<String, String>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.collect_map(
        map.iter()
            .filter(|(key, value)| !value.as_str().eq_ignore_ascii_case(key.as_str())),
    )
}

/// Previous tick's counters keyed by pid, guarded by process identity.
#[derive(Debug, Clone)]
struct PrevTick {
    /// ProcessIdentity guard: start epoch of the observed process.
    start_epoch_s: Option<i64>,
    app_identity: String,
    /// `None` when the platform did not report the counter that tick: a
    /// later reading has nothing to be differenced against.
    cpu_time_s: Option<f64>,
    /// The newest total seen for this process, `None` before the first.
    net_total_bytes: Option<u64>,
}

/// Load state for the deferred open (implement.md §5.4).
struct LoadState {
    loading: bool,
    since: std::time::Instant,
    observing: bool,
}

impl Default for LoadState {
    fn default() -> Self {
        Self {
            loading: false,
            since: std::time::Instant::now(),
            observing: false,
        }
    }
}

pub struct AppHistoryDb {
    path: Option<PathBuf>,
    since_epoch_s: i64,
    entries: BTreeMap<String, AppUsage>,
    names: BTreeMap<String, String>,
    icon_paths: BTreeMap<String, String>,
    /// Previous tick's accumulated cpu-time/net-totals keyed by pid.
    prev: std::collections::HashMap<u32, PrevTick>,
    state: LoadState,
    /// Monotonic save generation; also guards against reordered writes.
    generation: u64,
    /// Monotonic data revision bumped whenever `entries`, `names`, or
    /// `icon_paths` change, so UI views can skip rebuilding unchanged tables.
    revision: u64,
    writer: Option<HistoryWriter>,
    load_rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    save_after_load: bool,
}

/// Single serialized writer thread owning the `.tmp` path.
struct HistoryWriter {
    tx: Sender<WriteCmd>,
}

enum WriteCmd {
    Save {
        generation: u64,
        snapshot: std::sync::Arc<DbFile>,
    },
    Flush(Sender<()>),
    Shutdown,
}

impl HistoryWriter {
    fn start(path: PathBuf) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<WriteCmd>();
        let spawned = std::thread::Builder::new()
            .name("tm-hist-writer".into())
            .spawn(move || history_writer_loop(path, rx));
        spawned.ok().map(|_| Self { tx })
    }

    fn save(&self, generation: u64, file: std::sync::Arc<DbFile>) {
        let _ = self.tx.send(WriteCmd::Save {
            generation,
            snapshot: file,
        });
    }

    /// Blocking flush of everything queued so far (bounded wait).
    fn flush(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        if self.tx.send(WriteCmd::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(3));
        }
    }
}

impl Drop for HistoryWriter {
    fn drop(&mut self) {
        let _ = self.tx.send(WriteCmd::Shutdown);
    }
}

/// The writer keeps only the newest pending generation; one thread owns the
/// tmp path, so an older save can never finish after a newer one and replace
/// it (implement.md §16.1/§25.18).
fn history_writer_loop(path: PathBuf, rx: Receiver<WriteCmd>) {
    // The pending slot is always replaced by higher generations before the
    // next write completes, because there is exactly one consumer.
    let mut pending: Option<(u64, std::sync::Arc<DbFile>)> = None;
    // Bytes that reached the disk last, so an unchanged snapshot costs no temp
    // file and no fsync. Only this thread touches it.
    let mut last_written: Option<Vec<u8>> = None;
    loop {
        let msg = match pending.as_ref() {
            Some(_) => match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(m) => m,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if let Some((_, file)) = pending.take() {
                        write_if_changed(&path, &file, &mut last_written);
                    }
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            },
        };
        match msg {
            WriteCmd::Save {
                generation,
                snapshot,
            } => {
                // Keep only the newest pending generation (coalescing).
                if pending.as_ref().is_none_or(|(g, _)| generation > *g) {
                    pending = Some((generation, snapshot));
                }
            }
            WriteCmd::Flush(reply) => {
                if let Some((_, file)) = pending.take() {
                    write_if_changed(&path, &file, &mut last_written);
                }
                let _ = reply.send(());
            }
            WriteCmd::Shutdown => break,
        }
    }
    // Final best-effort flush on shutdown.
    if let Some((_, file)) = pending.take() {
        write_if_changed(&path, &file, &mut last_written);
    }
}

/// Encode `file` once and put it on disk only when the bytes differ from the
/// last snapshot that got there. Returns whether bytes were written.
///
/// The GUI saves every 30 s while only a handful of entries move between saves
/// and `names`/`icon_paths` are usually byte-identical, so rewriting the whole
/// file (temp file + `sync_all` + rename) was almost all write amplification.
fn write_if_changed(path: &std::path::Path, file: &DbFile, last: &mut Option<Vec<u8>>) -> bool {
    let bytes = match serde_json::to_vec(file) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(%error, "failed to encode app-history db");
            return false;
        }
    };
    if last.as_deref() == Some(bytes.as_slice()) {
        return false;
    }
    match crate::persist::replace_file(path, "json.tmp", |out| {
        std::io::Write::write_all(out, &bytes)
    }) {
        Ok(()) => {
            *last = Some(bytes);
            true
        }
        Err(error) => {
            // `last` keeps what is actually on disk, so the next save retries
            // this snapshot instead of believing it is already there.
            tracing::warn!(error = %error, "failed to write app-history db");
            false
        }
    }
}

impl AppHistoryDb {
    /// Open synchronously (CLI/tests). For GUI startup prefer
    /// [`open_deferred`] so no disk I/O delays the first frame.
    pub fn open(path: PathBuf) -> Self {
        let mut db = Self::in_memory();
        db.path = Some(path.clone());
        db.attach_writer();
        if let Some(text) = read_db_text(&path) {
            db.apply_loaded_file(&text, &path);
        }
        db
    }

    /// GUI path: instant empty model; the JSON is read + parsed on a worker
    /// and merged as soon as it arrives — normally well before the first
    /// sampling tick publishes (sampling starts after the first frame too).
    /// Call [`poll_load`](Self::poll_load) from the UI loop.
    pub fn open_deferred(path: PathBuf) -> Self {
        let mut db = Self::in_memory();
        db.path = Some(path.clone());
        db.state = LoadState {
            loading: true,
            since: std::time::Instant::now(),
            observing: false,
        };
        db.attach_writer();
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        let spawned = std::thread::Builder::new()
            .name("tm-hist-load".into())
            .spawn(move || {
                let text = read_db_text(&path);
                let _ = tx.send(text);
            });
        if spawned.is_err() {
            // No worker → nothing will ever arrive; run ready immediately.
            db.state.loading = false;
        } else {
            db.load_rx = Some(rx);
        }
        db
    }

    fn apply_loaded_file(&mut self, text: &str, path: &std::path::Path) {
        match serde_json::from_str::<DbFile>(text) {
            Ok(mut dbf) => {
                // Files written before `network_available` existed can still
                // prove availability when they contain non-zero traffic.
                for usage in dbf.entries.values_mut() {
                    usage.network_available |= usage.network_bytes > 0;
                }
                // For files from older versions lacking `icon_paths`, any key
                // that is already an absolute path can serve as its icon path.
                for key in dbf.entries.keys() {
                    if std::path::Path::new(key).is_absolute() {
                        dbf.icon_paths
                            .entry(key.clone())
                            .or_insert_with(|| key.clone());
                    }
                }
                // Drop blank icon paths a previous build persisted: they made
                // the page ask the shell for an empty name, which answered with
                // the current directory's folder icon.
                dbf.icon_paths.retain(|_, path| !path.trim().is_empty());
                self.since_epoch_s = dbf.since_epoch_s;
                if self.state.observing {
                    // A slow load may have allowed new observations. Those
                    // counters cover time after startup, so add them to the
                    // persisted baseline instead of replacing either side.
                    for (key, current) in std::mem::take(&mut self.entries) {
                        let loaded = dbf.entries.entry(key).or_default();
                        loaded.cpu_seconds += current.cpu_seconds;
                        loaded.network_bytes =
                            loaded.network_bytes.saturating_add(current.network_bytes);
                        loaded.network_available |= current.network_available;
                    }
                    dbf.names.extend(std::mem::take(&mut self.names));
                    dbf.icon_paths.extend(std::mem::take(&mut self.icon_paths));
                }
                self.entries = dbf.entries;
                self.names = dbf.names;
                self.icon_paths = dbf.icon_paths;
                self.revision = self.revision.wrapping_add(1);
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "app-history db corrupt");
                // Whitespace or NULs parse to no entries at all, so this file
                // is removed instead of taking the `.bad` copy that an earlier
                // failure kept.
                if crate::persist::says_nothing(text) {
                    crate::persist::discard_contentless(path, "app-history db");
                } else {
                    crate::persist::set_aside(path, "app-history db");
                }
            }
        }
    }

    /// In-memory database (tests / selfcheck).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            since_epoch_s: unix_now(),
            entries: Default::default(),
            names: Default::default(),
            icon_paths: Default::default(),
            prev: Default::default(),
            state: LoadState::default(),
            generation: 0,
            revision: 0,
            writer: None,
            load_rx: None,
            save_after_load: false,
        }
    }

    fn attach_writer(&mut self) {
        if let Some(path) = self.path.clone() {
            self.writer = HistoryWriter::start(path);
        }
    }

    pub fn since_epoch_s(&self) -> i64 {
        self.since_epoch_s
    }

    /// Wipe all accumulated usage ("Auslastungsverlauf löschen").
    /// Mutates state and enqueues one save; no synchronous disk I/O here.
    pub fn clear(&mut self) {
        // A deliberate wipe outranks an unfinished disk read. Otherwise the
        // late loader could restore the entries the user just deleted.
        self.state.loading = false;
        self.load_rx = None;
        self.save_after_load = false;
        self.entries.clear();
        self.names.clear();
        self.icon_paths.clear();
        self.prev.clear();
        self.since_epoch_s = unix_now();
        self.revision = self.revision.wrapping_add(1);
        self.enqueue_save();
    }

    /// Monotonic counter incremented whenever entries, display names, or icon
    /// paths change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn entries(&self) -> &BTreeMap<String, AppUsage> {
        &self.entries
    }

    pub fn display_name(&self, key: &str) -> Option<&str> {
        self.names.get(key).map(String::as_str)
    }

    /// Clone of the identity → display-name map for UI rendering.
    pub fn display_name_map(&self) -> BTreeMap<String, String> {
        self.names.clone()
    }

    pub fn icon_path(&self, key: &str) -> Option<&str> {
        self.icon_paths.get(key).map(String::as_str)
    }

    /// Clone of the identity → icon-path map for UI rendering.
    pub fn icon_path_map(&self) -> BTreeMap<String, String> {
        self.icon_paths.clone()
    }

    /// Adopt asynchronously loaded file contents once ready. Returns true
    /// when this call completed the load or resumed observation. After two
    /// seconds observation may resume, but the late file is still adopted
    /// before any save can replace it.
    pub fn poll_load(&mut self) -> bool {
        if !self.state.loading {
            return false;
        }
        let timed_out = self.state.since.elapsed() > std::time::Duration::from_secs(2);
        let Some(rx) = &self.load_rx else {
            self.finish_load();
            return true;
        };
        match rx.try_recv() {
            Ok(text) => {
                if let Some(t) = text
                    && let Some(path) = self.path.clone()
                {
                    self.apply_loaded_file(&t, &path);
                    tracing::info!("app history loaded (deferred)");
                }
                self.finish_load();
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if timed_out {
                    let resumed = !self.state.observing;
                    if resumed {
                        tracing::warn!(
                            "app history load is slow; observing while preserving saved data"
                        );
                    }
                    self.state.observing = true;
                    resumed
                } else {
                    false
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.finish_load();
                true
            }
        }
    }

    fn finish_load(&mut self) {
        self.state.loading = false;
        self.load_rx = None;
        if std::mem::take(&mut self.save_after_load) {
            self.enqueue_save();
        }
    }

    fn snapshot_file(&self) -> DbFile {
        DbFile {
            since_epoch_s: self.since_epoch_s,
            entries: self.entries.clone(),
            names: self.names.clone(),
            icon_paths: self.icon_paths.clone(),
        }
    }

    /// Queue an autosave on the single writer thread; coalesces bursts. The
    /// caller never blocks and never clones on the UI thread beyond the
    /// entry map (small: one row per application).
    pub fn save_async(&mut self) {
        self.enqueue_save();
    }

    fn enqueue_save(&mut self) {
        if self.state.loading {
            self.save_after_load = true;
            return;
        }
        self.generation += 1;
        if let Some(w) = &self.writer {
            let generation = self.generation;
            w.save(generation, std::sync::Arc::new(self.snapshot_file()));
        }
    }

    /// Blocking synchronous save+flush (exit path / tests).
    pub fn save(&mut self) {
        self.enqueue_save();
        if self.state.loading {
            return;
        }
        if let Some(w) = &self.writer {
            w.flush();
        }
    }

    /// Fold one snapshot into the running totals. Windows tracks visible Apps;
    /// Unix tracks non-system processes because window ownership is unavailable.
    ///
    /// Observation waits briefly for a deferred load, then accumulates
    /// separately until the saved baseline arrives and is merged.
    pub fn observe(&mut self, snap: &Snapshot, interval_s: f64) {
        if self.state.loading && !self.state.observing {
            return;
        }
        let mut next_prev = std::collections::HashMap::with_capacity(self.prev.len());

        for p in &snap.processes {
            if !history_eligible(p.category, cfg!(target_os = "windows")) {
                continue;
            }
            // Network totals only when the platform provides real numbers.
            let net_total = match (p.net_recv_total, p.net_sent_total) {
                (Some(r), Some(s)) => Some(r + s),
                _ => None,
            };
            // A counter being present is not the same as every traffic class
            // being observable; see `NETWORK_SOURCE_SEES_EVERY_CLASS`.
            let net_reported =
                net_total.is_some() || p.net_recv_bps.is_some() || p.net_sent_bps.is_some();

            let key = entry_key(p);
            let prev = self.prev.get(&p.pid);

            // PID reuse / identity change → treat as first sighting no
            // matter which direction the raw counters moved.
            let same_process = prev.is_some_and(|prev| {
                prev.app_identity == key && prev.start_epoch_s == p.creation_identity()
            });

            // Cumulative counters are differenced only against a reading of
            // the SAME counter: the previous tick's, or for network the newest
            // one seen. A gap (per-process network is collected only while a
            // page shows it; the broker can miss a tick) used to difference
            // against zero and credit the process's whole lifetime total again
            // on every return. Without a pair, the rate covers this window; a first sighting of this
            // identity contributes nothing either way.
            let prev_cpu = prev.and_then(|prev| prev.cpu_time_s);
            let prev_net = prev.and_then(|prev| prev.net_total_bytes);
            let cores = snap.cpu.logical_count.max(1) as f64;
            let d_cpu = match (prev_cpu, p.cpu_time_s) {
                _ if !same_process => 0.0,
                (Some(before), Some(now)) => (now - before).max(0.0),
                _ => p.cpu_pct.map_or(0.0, |pct| {
                    (f64::from(pct).max(0.0) / 100.0) * interval_s.max(0.0) * cores
                }),
            };
            let d_net: u64 = match (prev_net, net_total) {
                _ if !same_process => 0,
                (Some(before), Some(now)) => now.saturating_sub(before),
                _ if p.net_recv_bps.is_some() || p.net_sent_bps.is_some() => {
                    ((p.net_recv_bps.unwrap_or(0.0) + p.net_sent_bps.unwrap_or(0.0))
                        * interval_s.max(0.0)) as u64
                }
                _ => 0,
            };

            let e = self.entries.entry(key.clone()).or_default();
            // Availability is state, not a delta. Record it even on a quiet
            // tick so a measured zero can never be mistaken for unsupported
            // telemetry in the App history table — but a zero is a measurement
            // only where the source observes every traffic class.
            let measured = network_measured(NETWORK_SOURCE_SEES_EVERY_CLASS, net_reported, d_net);
            e.network_available |= measured;
            if d_cpu > 1e-6 || d_net > 0 {
                e.cpu_seconds += d_cpu;
                e.network_bytes += d_net;
            }
            // Remember the friendliest display name for the tab.
            self.names
                .entry(key.clone())
                .or_insert_with(|| p.shown_name().to_string());
            if let Some(exe) = &p.exe_path {
                let path = exe.to_string_lossy();
                // A blank "path" is no path. Stored as-is it reached the shell
                // as an empty name, which answers with the current directory's
                // folder icon on the App history page.
                if !path.trim().is_empty() {
                    self.icon_paths
                        .entry(key.clone())
                        .or_insert_with(|| path.into_owned());
                }
            } else if std::path::Path::new(&key).is_absolute() {
                self.icon_paths
                    .entry(key.clone())
                    .or_insert_with(|| key.clone());
            }

            next_prev.insert(
                p.pid,
                PrevTick {
                    start_epoch_s: p.creation_identity(),
                    app_identity: key,
                    cpu_time_s: p.cpu_time_s,
                    // Kept across a tick without a reading: the counter is
                    // cumulative, so the next one still covers the gap.
                    net_total_bytes: net_total.or(prev_net.filter(|_| same_process)),
                },
            );
        }
        self.prev = next_prev;
        self.revision = self.revision.wrapping_add(1);
    }
}

// (the deferred loader communicates through a plain mpsc channel stored on
// the database; no global side channel is needed)

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn snap_with(pid: u32, name: &str, cat: ProcCategory, cpu_time: f64, net: u64) -> Snapshot {
        let mut p = ProcessEntry::new(pid, name);
        p.category = cat;
        p.cpu_time_s = Some(cpu_time);
        p.net_recv_total = Some(net);
        p.net_sent_total = Some(0);
        Snapshot {
            timestamp_ms: 1000,
            processes: vec![p],
            ..Default::default()
        }
    }

    #[test]
    fn accumulates_deltas_only_for_apps() {
        let mut db = AppHistoryDb::in_memory();
        db.observe(&snap_with(1, "app.exe", ProcCategory::App, 10.0, 1000), 1.0);
        db.observe(&snap_with(1, "app.exe", ProcCategory::App, 12.5, 1500), 1.0);
        db.observe(
            &snap_with(2, "svc.exe", ProcCategory::System, 50.0, 999_999),
            1.0,
        );

        let e = db.entries().get("app.exe").unwrap();
        assert!((e.cpu_seconds - 2.5).abs() < 1e-6);
        assert_eq!(e.network_bytes, 500);
        assert!(e.network_available);
        assert!(db.entries().get("svc.exe").is_none());
    }

    #[test]
    fn first_sighting_contributes_no_accumulated_jump() {
        let mut db = AppHistoryDb::in_memory();
        // Process already lived 500 s before we started watching.
        db.observe(
            &snap_with(3, "app.exe", ProcCategory::App, 500.0, 1 << 20),
            1.0,
        );
        let e = db.entries().get("app.exe").unwrap();
        assert_eq!(e.cpu_seconds, 0.0);
        assert_eq!(e.network_bytes, 0);
        // A first sighting has no delta, so on a class-limited source the zero
        // is unknown rather than measured; Windows sees TCP and UDP, so there
        // it is a real measurement.
        assert_eq!(e.network_available, cfg!(windows));
    }

    #[test]
    fn first_sighting_with_a_positive_rate_still_contributes_nothing() {
        let mut db = AppHistoryDb::in_memory();
        let mut snap = snap_with(3, "app.exe", ProcCategory::App, 500.0, 1 << 20);
        snap.processes[0].cpu_pct = Some(45.0);
        snap.processes[0].net_recv_bps = Some(1000.0);
        db.observe(&snap, 5.0);
        assert_eq!(db.entries()["app.exe"].cpu_seconds, 0.0);
        assert_eq!(db.entries()["app.exe"].network_bytes, 0);
    }

    #[test]
    fn unix_history_includes_background_processes_but_excludes_system_processes() {
        assert!(history_eligible(ProcCategory::Background, false));
        assert!(history_eligible(ProcCategory::App, false));
        assert!(history_eligible(ProcCategory::Unknown, false));
        assert!(!history_eligible(ProcCategory::System, false));
        assert!(!history_eligible(ProcCategory::Background, true));
        assert!(!history_eligible(ProcCategory::Unknown, true));
    }

    /// The App history page's "—" hangs on this rule: a zero is a measurement
    /// only where the source observes every traffic class.
    #[test]
    fn a_zero_counts_only_where_the_source_observes_every_class() {
        assert!(
            network_measured(true, true, 0),
            "both classes seen, zero real"
        );
        assert!(
            !network_measured(true, false, 0),
            "no counter, no measurement"
        );
        assert!(
            network_measured(true, false, 5),
            "bytes are always measured"
        );
        assert!(
            !network_measured(false, true, 0),
            "TCP-only zero is unknown"
        );
        assert!(network_measured(false, false, 5), "TCP bytes are measured");
    }

    #[test]
    fn a_slow_load_merges_new_observations_before_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let old = DbFile {
            since_epoch_s: 100,
            entries: BTreeMap::from([(
                "app.exe".into(),
                AppUsage {
                    cpu_seconds: 10.0,
                    network_bytes: 100,
                    network_available: true,
                },
            )]),
            ..Default::default()
        };
        write_if_changed(&path, &old, &mut None);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut db = AppHistoryDb::in_memory();
        db.path = Some(path.clone());
        db.attach_writer();
        db.load_rx = Some(rx);
        db.state.loading = true;
        db.state.since = std::time::Instant::now() - std::time::Duration::from_secs(3);
        assert!(db.poll_load(), "observation resumes after a slow load");
        db.observe(&snap_with(3, "app.exe", ProcCategory::App, 1.0, 100), 1.0);
        db.observe(&snap_with(3, "app.exe", ProcCategory::App, 3.0, 150), 1.0);
        db.save_async();
        assert_eq!(
            read_db_text(&path).unwrap(),
            serde_json::to_string(&old).unwrap()
        );

        tx.send(Some(serde_json::to_string(&old).unwrap())).unwrap();
        assert!(db.poll_load());
        db.save();
        let merged: DbFile = serde_json::from_str(&read_db_text(&path).unwrap()).unwrap();
        assert_eq!(merged.since_epoch_s, 100);
        assert_eq!(merged.entries["app.exe"].cpu_seconds, 12.0);
        assert_eq!(merged.entries["app.exe"].network_bytes, 150);
    }

    #[test]
    fn missing_network_remains_unavailable_until_a_real_counter_appears() {
        let mut p = ProcessEntry::new(4, "app.exe");
        p.category = ProcCategory::App;
        p.cpu_time_s = Some(0.0);
        let mut db = AppHistoryDb::in_memory();
        let mut snap = Snapshot {
            timestamp_ms: 1000,
            processes: vec![p],
            ..Default::default()
        };
        db.observe(&snap, 1.0);
        assert!(!db.entries()["app.exe"].network_available);

        snap.processes[0].net_recv_bps = Some(0.0);
        snap.timestamp_ms += 1000;
        db.observe(&snap, 1.0);
        // A zero from a source that cannot see every class proves nothing: the
        // TCP-only Linux counter says exactly as much about an app whose
        // traffic is UDP/QUIC as it does about a quiet one.
        assert_eq!(db.entries()["app.exe"].network_available, cfg!(windows));
        assert_eq!(db.entries()["app.exe"].network_bytes, 0);

        // Bytes the source did observe are a real measurement everywhere.
        snap.processes[0].net_recv_bps = Some(4096.0);
        snap.timestamp_ms += 1000;
        db.observe(&snap, 1.0);
        assert!(db.entries()["app.exe"].network_available);
        assert_eq!(db.entries()["app.exe"].network_bytes, 4096);
    }

    /// The Linux backend differences TCP socket counters only, so an app whose
    /// traffic is QUIC/HTTP-3 or a game accumulates a delta of exactly zero.
    /// That zero is unknown, not a measurement, and must stay unknown until
    /// the source is seen delivering bytes it can observe.
    #[cfg(not(windows))]
    #[test]
    fn a_tcp_only_source_reports_zero_as_unknown_until_bytes_appear() {
        let mut db = AppHistoryDb::in_memory();
        db.observe(&snap_with(6, "quic.exe", ProcCategory::App, 2.0, 0), 1.0);
        db.observe(&snap_with(6, "quic.exe", ProcCategory::App, 3.0, 0), 1.0);
        let e = &db.entries()["quic.exe"];
        assert_eq!(e.network_bytes, 0);
        assert!(
            !e.network_available,
            "a TCP-only zero cannot be told apart from UDP-only traffic"
        );
        assert!((e.cpu_seconds - 1.0).abs() < 1e-6, "{}", e.cpu_seconds);

        // Observed bytes are a measurement, and stay one on later quiet ticks
        // instead of falling back to "unknown".
        db.observe(&snap_with(6, "quic.exe", ProcCategory::App, 4.0, 900), 1.0);
        assert_eq!(db.entries()["quic.exe"].network_bytes, 900);
        assert!(db.entries()["quic.exe"].network_available);
        db.observe(&snap_with(6, "quic.exe", ProcCategory::App, 5.0, 900), 1.0);
        assert!(db.entries()["quic.exe"].network_available);
        assert_eq!(db.entries()["quic.exe"].network_bytes, 900);
    }

    /// A tick without a cumulative counter (the page that wants network
    /// telemetry was left, or the broker missed a tick) must not make the
    /// next reading count from zero: that credited the process's whole
    /// lifetime traffic and CPU time again on every round trip.
    #[test]
    fn a_counter_gap_does_not_recredit_the_lifetime_total() {
        let mut db = AppHistoryDb::in_memory();
        db.observe(
            &snap_with(3, "app.exe", ProcCategory::App, 100.0, 50_000),
            1.0,
        );

        let mut gap = snap_with(3, "app.exe", ProcCategory::App, 101.0, 0);
        gap.processes[0].cpu_time_s = None;
        gap.processes[0].net_recv_total = None;
        gap.processes[0].net_sent_total = None;
        db.observe(&gap, 1.0);

        db.observe(
            &snap_with(3, "app.exe", ProcCategory::App, 102.0, 60_000),
            1.0,
        );
        let entry = &db.entries()["app.exe"];
        assert_eq!(entry.network_bytes, 10_000, "only what the gap moved");
        assert!(entry.cpu_seconds < 1e-6, "{}", entry.cpu_seconds);

        // Once both ends are real again, ordinary deltas resume.
        db.observe(
            &snap_with(3, "app.exe", ProcCategory::App, 103.5, 61_000),
            1.0,
        );
        let entry = &db.entries()["app.exe"];
        assert_eq!(entry.network_bytes, 11_000);
        assert!((entry.cpu_seconds - 1.5).abs() < 1e-6);
    }

    /// A recycled PID whose new counters are HIGHER than the old process'
    /// must not attribute any delta across processes (the old negative-delta
    /// heuristic missed exactly this case).
    #[test]
    fn app_history_pid_reuse_with_higher_new_counters_has_zero_cross_process_delta() {
        let mut db = AppHistoryDb::in_memory();
        db.observe(&snap_with(7, "a.exe", ProcCategory::App, 1.0, 100), 1.0);
        // New unrelated process recycles pid 7 with larger counters.
        db.observe(&snap_with(7, "b.exe", ProcCategory::App, 5.0, 1000), 1.0);
        let a = db.entries().get("a.exe").unwrap();
        let b = db.entries().get("b.exe").unwrap();
        assert_eq!(a.network_bytes, 0, "no cross-process network attribution");
        assert_eq!(b.network_bytes, 0, "first sighting contributes nothing");
        assert_eq!(a.cpu_seconds, 0.0);
        assert_eq!(b.cpu_seconds, 0.0);

        // And continued observation of the new process accumulates normally.
        db.observe(&snap_with(7, "b.exe", ProcCategory::App, 6.5, 2000), 1.0);
        let b = db.entries().get("b.exe").unwrap();
        assert!((b.cpu_seconds - 1.5).abs() < 1e-6);
        assert_eq!(b.network_bytes, 1000);
    }

    /// Same executable name at two different paths must not merge into one
    /// bucket.
    #[test]
    fn app_history_identity_distinguishes_same_filename_different_path() {
        let mk = |pid: u32, path: &str| {
            let mut p = ProcessEntry::new(pid, "app.exe");
            p.category = ProcCategory::App;
            p.exe_path = Some(std::path::PathBuf::from(path));
            p.start_epoch_s = Some(100);
            p.cpu_time_s = Some(0.0);
            Snapshot {
                timestamp_ms: 1000,
                processes: vec![p],
                ..Default::default()
            }
        };
        let mut db = AppHistoryDb::in_memory();
        db.observe(&mk(10, r"C:\A\app.exe"), 1.0);
        db.observe(&mk(11, r"D:\B\app.exe"), 1.0);
        assert_eq!(
            db.entries().len(),
            2,
            "distinct paths are distinct apps even with equal filenames"
        );
    }

    #[test]
    fn save_and_reload_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut db = AppHistoryDb::open(path.clone());
        db.observe(&snap_with(9, "app.exe", ProcCategory::App, 0.0, 0), 1.0);
        db.observe(&snap_with(9, "app.exe", ProcCategory::App, 3.0, 2048), 1.0);
        db.save();

        let db2 = AppHistoryDb::open(path);
        let e = db2.entries().get("app.exe").unwrap();
        assert!((e.cpu_seconds - 3.0).abs() < 1e-6);
        assert_eq!(e.network_bytes, 2048);
        assert!(e.network_available);
        assert!(db2.since_epoch_s() > 0);
    }

    /// The loader's own verdict decides this, not the size: NULs read as UTF-8
    /// but parse to no entries, so the db is removed where it lies and the copy
    /// an earlier failure kept stays byte-identical.
    #[test]
    fn a_nul_filled_db_leaves_an_existing_aside_copy_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let aside = dir.path().join("history.json.bad");
        std::fs::write(&aside, b"the last recoverable copy").unwrap();
        std::fs::write(&path, vec![0u8; 64]).unwrap();

        let db = AppHistoryDb::open(path.clone());

        assert!(db.entries().is_empty());
        assert!(
            !path.exists(),
            "the unusable file must not be left for the next load"
        );
        assert_eq!(
            std::fs::read_to_string(&aside).unwrap(),
            "the last recoverable copy",
            "a db that says nothing must not replace the copy kept aside earlier"
        );
    }

    /// Generations through the real writer channel: a burst of saves where
    /// only the newest must win, and the final file reflects it exactly.
    #[test]
    fn app_history_writer_generations_cannot_reorder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut db = AppHistoryDb::open(path.clone());

        db.observe(&snap_with(5, "gen.exe", ProcCategory::App, 0.0, 0), 1.0);
        db.save_async(); // gen 1: cpu 0
        db.observe(&snap_with(5, "gen.exe", ProcCategory::App, 2.0, 0), 1.0);
        db.save_async(); // gen 2: cpu 2 — must overwrite gen 1
        db.save(); // blocking flush of everything queued

        // Extra churn right after the flush must not resurrect old data.
        db.observe(&snap_with(5, "gen.exe", ProcCategory::App, 4.0, 512), 1.0);
        db.save_async();
        db.save();

        let reloaded = AppHistoryDb::open(path);
        let e = reloaded.entries().get("gen.exe").unwrap();
        assert!((e.cpu_seconds - 4.0).abs() < 1e-6);
        assert_eq!(e.network_bytes, 512);
    }

    /// The 30 s autosave rewrites the whole file although only a handful of
    /// entries move and the name/icon maps usually did not change at all: an
    /// identical snapshot must cost neither a temp file nor an fsync.
    #[test]
    fn an_unchanged_snapshot_is_not_written_twice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut file = DbFile {
            since_epoch_s: 100,
            entries: BTreeMap::from([(
                "app.exe".into(),
                AppUsage {
                    cpu_seconds: 10.0,
                    network_bytes: 100,
                    network_available: true,
                },
            )]),
            ..Default::default()
        };
        let mut last = None;

        assert!(
            write_if_changed(&path, &file, &mut last),
            "the first save reaches the disk"
        );
        assert!(
            !write_if_changed(&path, &file, &mut last),
            "an identical snapshot is not written again"
        );

        file.entries.get_mut("app.exe").unwrap().cpu_seconds = 11.0;
        assert!(
            write_if_changed(&path, &file, &mut last),
            "a moved counter is written"
        );
        assert_eq!(
            read_db_text(&path).unwrap(),
            serde_json::to_string(&file).unwrap(),
            "the destination carries the last snapshot that was written"
        );
    }

    /// A failed write must not leave the memo claiming the snapshot is on disk:
    /// the retry after the obstacle is gone is the only thing that persists it.
    #[test]
    fn a_failed_write_does_not_claim_the_snapshot_reached_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        // A regular file where the parent directory has to be, so every save
        // fails while it exists.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let path = blocker.join("history.json");
        let file = DbFile {
            since_epoch_s: 100,
            entries: BTreeMap::from([("app.exe".into(), AppUsage::default())]),
            ..Default::default()
        };
        let mut last = None;

        assert!(
            !write_if_changed(&path, &file, &mut last),
            "a save that cannot create its directory reports nothing written"
        );
        assert!(
            last.is_none(),
            "a failed save must not seed the memo the next save is compared against"
        );

        std::fs::remove_file(&blocker).unwrap();
        assert!(
            write_if_changed(&path, &file, &mut last),
            "the retry writes the snapshot the failure left behind"
        );
        assert_eq!(
            read_db_text(&path).unwrap(),
            serde_json::to_string(&file).unwrap()
        );
    }

    #[test]
    fn app_history_preserves_and_roundtrips_icon_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut db = AppHistoryDb::open(path.clone());

        // A key is a lowercased path, so this observed icon path only repeats
        // it in another ASCII case — exactly what the serializer leaves out.
        // `is_absolute` is the platform's rule, so the fixture path has to be
        // one the host agrees is absolute.
        let exe: &str = if cfg!(windows) {
            r"C:\Tools\app.exe"
        } else {
            "/opt/Tools/app.exe"
        };
        let key = exe.to_ascii_lowercase();
        let mut p = ProcessEntry::new(10, "app.exe");
        p.category = ProcCategory::App;
        p.exe_path = Some(std::path::PathBuf::from(exe));
        p.cpu_time_s = Some(1.0);
        let snap = Snapshot {
            timestamp_ms: 1000,
            processes: vec![p],
            ..Default::default()
        };
        db.observe(&snap, 1.0);
        // In a session the exact path is kept: only what is written shrinks.
        assert_eq!(db.icon_path(&key), Some(exe));
        db.save();

        // Roundtrip reload: the case variant was not stored, so the key stands
        // in for it, and the shell resolves that case-insensitively.
        let db2 = AppHistoryDb::open(path.clone());
        assert_eq!(db2.icon_path(&key), Some(key.as_str()));
        assert_eq!(db2.icon_path_map().get(&key), Some(&key));

        // Also verify legacy DB without `icon_paths` field seeds from absolute path key.
        // `is_absolute` is the platform's rule, so the fixture key has to be
        // one the host agrees is absolute: a `c:\...` key is a relative name on
        // Unix, and seeding an icon from it there would be wrong.
        let legacy_key: &str = if cfg!(windows) {
            r"c:\program files\test.exe"
        } else {
            "/opt/program files/test.exe"
        };
        let legacy_json = serde_json::json!({
            "since_epoch_s": 12345,
            "entries": {
                legacy_key: {
                    "cpu_seconds": 5.0,
                    "network_bytes": 100,
                    "network_available": true
                }
            },
            "names": {
                legacy_key: "Test Application"
            }
        });
        std::fs::write(&path, legacy_json.to_string()).unwrap();
        let db3 = AppHistoryDb::open(path);
        assert_eq!(db3.icon_path(legacy_key), Some(legacy_key));
    }

    /// Only what is written shrinks: a stored value that repeats its key in
    /// another ASCII case is left out of the file, the load path seeds it back
    /// from the key, and a value that says something the key does not say is
    /// kept untouched.
    #[test]
    fn an_icon_path_that_only_repeats_its_key_is_not_stored_but_comes_back() {
        // `is_absolute` is the platform's rule, so the fixture key has to be
        // one the host agrees is absolute: a `c:\...` key is a relative name
        // on Unix, and the loader would not seed an icon from it there.
        let (key, stored): (&str, &str) = if cfg!(windows) {
            (r"c:\apps\demo.exe", r"C:\Apps\Demo.EXE")
        } else {
            ("/opt/apps/demo.exe", "/OPT/apps/Demo.EXE")
        };
        // A bare-name key with a real icon source behind it: the value is not a
        // case variant of its key, so the serializer must keep it. Without this
        // half, a serializer that dropped every icon path would pass.
        let (named_key, named_icon): (&str, &str) = if cfg!(windows) {
            ("notepad", r"C:\Windows\notepad.exe")
        } else {
            ("notepad", "/usr/bin/notepad")
        };
        let file = DbFile {
            since_epoch_s: 100,
            entries: BTreeMap::from([
                (key.to_string(), AppUsage::default()),
                (named_key.to_string(), AppUsage::default()),
            ]),
            icon_paths: BTreeMap::from([
                (key.to_string(), stored.to_string()),
                (named_key.to_string(), named_icon.to_string()),
            ]),
            ..Default::default()
        };

        let text = serde_json::to_string(&file).unwrap();
        let written: serde_json::Value = serde_json::from_str(&text).unwrap();
        let expected = serde_json::to_value(BTreeMap::from([(named_key, named_icon)])).unwrap();
        assert_eq!(
            written["icon_paths"], expected,
            "only the path that repeats its key in another case is left out"
        );
        assert!(
            written["entries"].get(key).is_some(),
            "the entry itself stays"
        );

        let mut db = AppHistoryDb::in_memory();
        db.apply_loaded_file(&text, std::path::Path::new("history.json"));
        assert_eq!(
            db.icon_path(key),
            Some(key),
            "the dropped path comes back from the key, which resolves to the \
             same executable"
        );
        assert_eq!(
            db.icon_path(named_key),
            Some(named_icon),
            "a value the key cannot stand in for survives the round trip"
        );
    }

    /// A blank executable path is no icon source: stored as-is it made the page
    /// ask the shell for an empty name, which answered with the current
    /// directory's folder icon.
    #[test]
    fn blank_icon_paths_are_never_stored_or_kept() {
        let mut db = AppHistoryDb::in_memory();
        let mut p = ProcessEntry::new(10, "cmd.exe");
        p.category = ProcCategory::App;
        p.exe_path = Some(std::path::PathBuf::new());
        let snap = Snapshot {
            timestamp_ms: 1000,
            processes: vec![p],
            ..Default::default()
        };
        db.observe(&snap, 1.0);
        assert_eq!(db.icon_path("cmd.exe"), None);

        // A known image afterwards still fills the entry in — under its
        // path identity, which is why such an app can hold two rows.
        let mut p = ProcessEntry::new(10, "cmd.exe");
        p.category = ProcCategory::App;
        p.exe_path = Some(r"C:\Windows\System32\cmd.exe".into());
        let snap = Snapshot {
            timestamp_ms: 2000,
            processes: vec![p],
            ..Default::default()
        };
        db.observe(&snap, 1.0);
        assert_eq!(
            db.icon_path(r"c:\windows\system32\cmd.exe"),
            Some(r"C:\Windows\System32\cmd.exe")
        );
        assert_eq!(db.icon_path("cmd.exe"), None);

        // Files written by an older build can carry a blank path; loading one
        // drops it instead of feeding it to the shell.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let legacy_json = serde_json::json!({
            "since_epoch_s": 12345,
            "entries": {
                "cmd.exe": {
                    "cpu_seconds": 0.0,
                    "network_bytes": 0,
                    "network_available": false
                }
            },
            "names": { "cmd.exe": "cmd.exe" },
            "icon_paths": { "cmd.exe": "" }
        });
        std::fs::write(&path, legacy_json.to_string()).unwrap();
        let loaded = AppHistoryDb::open(path);
        assert_eq!(loaded.icon_path("cmd.exe"), None);
    }

    #[test]
    fn fallback_cpu_pct_scales_by_logical_core_count() {
        let mut db = AppHistoryDb::in_memory();
        let mut p = ProcessEntry::new(10, "multicore.exe");
        p.category = ProcCategory::App;
        p.cpu_pct = Some(25.0);
        p.cpu_time_s = None;

        let mut snap = Snapshot {
            timestamp_ms: 1000,
            processes: vec![p],
            ..Default::default()
        };
        snap.cpu.logical_count = 4;

        // First observation registers baseline
        db.observe(&snap, 1.0);
        assert_eq!(db.entries().get("multicore.exe").unwrap().cpu_seconds, 0.0);

        // Second observation accumulates delta for 1 second: 25% * 1s * 4 cores = 1.0 core-second
        db.observe(&snap, 1.0);
        let e = db.entries().get("multicore.exe").unwrap();
        assert!((e.cpu_seconds - 1.0).abs() < 1e-6);
    }
}
