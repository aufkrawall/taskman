//! Users tab: TM-style table (Benutzer/Status/CPU/Arbeitsspeicher/Datenträger/
//! Netzwerk) with aggregate header, expandable per-user app groups and the
//! Trennen/Abmelden / Benutzerkonten verwalten commands.
//!
//! Aggregation runs in ONE pass keyed by session id (implement.md §18.3) —
//! no repeated username string comparisons and no ambiguity between
//! same-named accounts on different domains. A process the platform could not
//! place in a session is keyed by its account instead ([`page_sessions`]), so
//! it still reaches a row.

use eframe::egui;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tm_core::i18n::{self, K};
use tm_core::model::{DiskGroupLoad, GpuGroupLoad, ProcessEntry, UserSession};

use crate::app::TaskManApp;
use crate::icons::Icon;
use crate::search;
use crate::tabs::value_columns::{self, FIXED_COLS, VALUE_COLS};
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, Aggregates, HeatCell, TmColumn};
use tm_platform::actions::UserSessionAction;

/// Stable ids of every column in LOGICAL order, for sort persistence.
pub fn column_ids() -> Vec<&'static str> {
    value_columns::column_ids(["user", "status"])
}

fn columns(value_order: &[usize]) -> Vec<TmColumn> {
    value_columns::columns(
        vec![
            TmColumn::text("user", i18n::tr(K::TabUsers), 340.0),
            TmColumn::text("status", i18n::tr(K::ColStatus), 190.0),
        ],
        value_order,
    )
}

pub(crate) fn first_search_match_session_id(app: &TaskManApp, q: &search::Query) -> Option<u32> {
    let sessions_arc = app.shared.sessions_cache.clone();
    let guard = tm_core::sync::lock(&sessions_arc);
    let (sessions_all, _) = guard.as_ref()?;
    let snap = app.latest_snapshot()?;

    let page = page_sessions(sessions_all, &snap.processes);
    let sessions: Vec<&UserSession> = page.refs();

    let mut aggs: HashMap<u32, Agg> = HashMap::with_capacity(sessions.len());
    for s in &sessions {
        aggs.insert(
            s.id,
            Agg {
                roll: Roll::new(),
                apps: HashMap::new(),
            },
        );
    }
    for p in &snap.processes {
        let sid = process_session_id(&sessions, &page.account_ids, p);
        let Some(sid) = sid else { continue };
        let Some(a) = aggs.get_mut(&sid) else {
            continue;
        };
        accumulate(a, p);
    }

    let mut visible_sessions = sessions
        .iter()
        .enumerate()
        .filter_map(|(index, session)| {
            let display = display_name(session, &snap.system.hostname);
            let agg = &aggs[&session.id];
            (q.is_empty()
                || q.matches_any(
                    std::iter::once(display.as_str()).chain(agg.apps.keys().map(String::as_str)),
                ))
            .then_some(index)
        })
        .collect::<Vec<_>>();
    let sort = app.users_sort;
    visible_sessions.sort_by(|left, right| {
        let a = sessions[*left];
        let b = sessions[*right];
        compare_users(
            a,
            &aggs[&a.id],
            b,
            &aggs[&b.id],
            &snap.system.hostname,
            sort,
        )
    });
    visible_sessions.first().map(|&i| sessions[i].id)
}

/// What a set of processes adds up to, in the shared LOGICAL column order.
#[derive(Clone)]
struct Roll {
    values: [f64; VALUE_COLS],
    /// Per column: did ANY process in this rollup produce a reading?
    known: [bool; VALUE_COLS],
    count: usize,
    /// Disk active time and GPU are the busiest disk / engine across the
    /// members, not their sum.
    disk: DiskGroupLoad,
    gpu: GpuGroupLoad,
}

impl Roll {
    fn new() -> Self {
        Self {
            values: [0.0; VALUE_COLS],
            // Memory and the disk byte rates come straight off every process,
            // so a session with no processes at all honestly totals zero. CPU
            // needs a measured window, and the last three come from traces
            // that may not be running; until one of them delivers, their sum
            // is "not measured", not "nothing happened".
            known: [false, true, true, false, false, false],
            count: 0,
            disk: DiskGroupLoad::default(),
            gpu: GpuGroupLoad::default(),
        }
    }

    /// Fold one process in. Optional telemetry contributes its value AND the
    /// fact that it was measured; a process the trace never saw contributes
    /// neither, so it cannot drag a real rate down to a fake zero.
    fn add(&mut self, p: &tm_core::model::ProcessEntry) {
        if let Some(pct) = p.cpu_pct {
            self.values[value_columns::CPU] += f64::from(pct);
            self.known[value_columns::CPU] = true;
        }
        self.values[1] += p.mem_bytes as f64;
        self.values[2] += p.disk_read_bps + p.disk_write_bps;
        if p.net_recv_bps.is_some() || p.net_sent_bps.is_some() {
            self.values[value_columns::NET] +=
                p.net_recv_bps.unwrap_or(0.0) + p.net_sent_bps.unwrap_or(0.0);
            self.known[value_columns::NET] = true;
        }
        self.disk.add(p);
        if let Some(pct) = self.disk.active_pct() {
            self.values[value_columns::DISK_ACT] = f64::from(pct);
            self.known[value_columns::DISK_ACT] = true;
        }
        self.gpu.add(p);
        if let Some(pct) = self.gpu.util_pct() {
            self.values[value_columns::GPU] = f64::from(pct);
            self.known[value_columns::GPU] = true;
        }
        self.count += 1;
    }

    /// Sort key for one column: `None` where nothing measured it, which orders
    /// below every measured value instead of tying with a real zero.
    fn key(&self, li: usize) -> Option<f64> {
        self.known[li].then_some(self.values[li])
    }

    /// The row's cells, in LOGICAL order.
    fn texts(&self) -> [std::borrow::Cow<'static, str>; VALUE_COLS] {
        std::array::from_fn(|li| value_columns::value_text(li, self.values[li], self.known[li]))
    }
}

struct Agg {
    roll: Roll,
    apps: HashMap<String, AppAgg>,
}

/// One app name's rollup inside a session.
struct AppAgg {
    roll: Roll,
    exe: Option<String>,
}

enum URow {
    User(usize),
    App {
        session: u32,
        name: String,
        exe: Option<String>,
        /// Boxed: the rollup carries its per-disk/per-engine accumulators.
        roll: Box<Roll>,
    },
}

/// The icon keys these rows ask the cache for, in row order.
///
/// A user row has no image of its own, and a row without an executable paints the
/// platform's default application icon, so it contributes no key. Split out from
/// the paint loop so the page-to-cache wiring can be tested without a GUI: the
/// callback that warms a rebuild is otherwise only reachable by painting.
fn prefetch_keys(rows: &[URow]) -> Vec<String> {
    crate::app::icon_prefetch_keys(rows.iter().map(|row| match row {
        URow::App { exe, .. } => exe.as_deref(),
        URow::User(_) => None,
    }))
}

/// Fold one process into its session's rollup and into that session's entry
/// for the app it belongs to.
fn accumulate(a: &mut Agg, p: &tm_core::model::ProcessEntry) {
    a.roll.add(p);
    let e = a.apps.entry(p.shown_name().to_string()).or_insert(AppAgg {
        roll: Roll::new(),
        exe: None,
    });
    e.roll.add(p);
    if e.exe.is_none() {
        e.exe = p
            .exe_path
            .as_ref()
            .map(|x| x.to_string_lossy().into_owned());
    }
}

/// Username is a safe fallback when exactly one listed session carries the
/// account: account names identify a user on both hosts. With two
/// remote/local sessions for the same user, guessing the first would
/// attribute CPU and I/O to the wrong session.
fn unique_session_for_user(sessions: &[&UserSession], user: Option<&str>) -> Option<u32> {
    let user = user?;
    let mut matching = sessions
        .iter()
        .filter(|session| session.user.eq_ignore_ascii_case(user));
    let session = matching.next()?;
    matching.next().is_none().then_some(session.id)
}

/// Whether a listed session gets a row of its own.
///
/// Id 0 is not a session, and logind's scope placeholders arrive with the
/// session name in the user column instead of an account; neither can carry a
/// user's numbers.
fn is_row_session(session: &UserSession) -> bool {
    session.id != 0
        && !session.user.is_empty()
        && !session.user.to_lowercase().starts_with("session")
}

/// The page's display rows and which of them stand for a real session.
struct PageRows {
    /// Rows in display order: the listed login sessions, then one row per
    /// account whose processes carry no session of their own.
    sessions: Vec<UserSession>,
    /// Row id per account row, keyed by account name.
    ///
    /// These ids only key expansion state and the scroll anchor: no session
    /// exists at that number, which is why every session command checks the id
    /// against the listed sessions first ([`listed_session`]).
    account_ids: HashMap<String, u32>,
}

impl PageRows {
    /// The rows as references, for the helpers that resolve processes.
    fn refs(&self) -> Vec<&UserSession> {
        self.sessions.iter().collect()
    }

    /// Whether a row stands for an account instead of a login session.
    ///
    /// Such a row exists so that session-less processes still reach a total;
    /// there is nothing behind it to disconnect or sign out.
    fn is_account_row(&self, id: u32) -> bool {
        self.account_ids.values().any(|&row| row == id)
    }
}

/// The page's rows, plus the row id of every account that needed one of its
/// own.
///
/// Linux records `session_id` only where logind proves a session, so processes
/// started by SSH, cron or a daemon carry none, and the page used to drop them
/// on the floor: the per-session totals summed to less than the machine total
/// with nothing on screen saying why. Every process still belongs to an
/// account, so those rows are added under the account name. An account with
/// exactly one session keeps its processes there ([`unique_session_for_user`]),
/// so one user is never split across a session row and an account row.
fn page_sessions(sessions_all: &[UserSession], processes: &[ProcessEntry]) -> PageRows {
    let mut sessions: Vec<UserSession> = sessions_all.to_vec();
    sessions.retain(is_row_session);
    let listed: Vec<&UserSession> = sessions.iter().collect();
    let mut accounts: BTreeSet<&str> = BTreeSet::new();
    for process in processes {
        if process.session_id.is_some() {
            continue;
        }
        let Some(user) = process.user.as_deref().filter(|user| !user.is_empty()) else {
            continue;
        };
        if unique_session_for_user(&listed, Some(user)).is_none() {
            accounts.insert(user);
        }
    }
    // These row ids start above every listed session number: expansion state
    // and the scroll anchor key on them, nothing displays them, and no session
    // exists at that number — so every session command validates the id
    // against the listed sessions before it acts ([`listed_session`]).
    let mut next_id = sessions_all
        .iter()
        .map(|session| session.id)
        .max()
        .map_or(1, |id| id.saturating_add(1));
    let mut account_ids = HashMap::with_capacity(accounts.len());
    for user in accounts {
        let id = next_id;
        next_id = next_id.saturating_add(1);
        account_ids.insert(user.to_string(), id);
        sessions.push(UserSession {
            id,
            user: user.to_string(),
            ..Default::default()
        });
    }
    PageRows {
        sessions,
        account_ids,
    }
}

/// Which row a process' numbers belong to.
///
/// The platform's own session id wins where one exists. Otherwise the account
/// decides: its single session when there is exactly one, and the account's
/// own row (see [`page_sessions`]) when the account has no session at all. A
/// process nobody can place returns `None` rather than being guessed into some
/// session.
fn process_session_id(
    sessions: &[&UserSession],
    account_ids: &HashMap<String, u32>,
    process: &ProcessEntry,
) -> Option<u32> {
    if let Some(id) = process.session_id {
        return Some(id);
    }
    let user = process.user.as_deref().filter(|user| !user.is_empty())?;
    unique_session_for_user(sessions, Some(user)).or_else(|| account_ids.get(user).copied())
}

/// Whether `id` names a row that is a listed login session.
fn session_row(sessions: &[UserSession], id: u32) -> bool {
    sessions
        .iter()
        .any(|session| is_row_session(session) && session.id == id)
}

/// Whether the platform currently lists `id` as a login session.
///
/// Every session command ends in `loginctl terminate-session` or a Windows
/// session API, and the ids on this page are not all session numbers: the
/// account rows carry expansion keys, and a selection outlives the session it
/// came from. An unavailable list refuses as well — guessing a number would act
/// on a session the user never picked.
fn listed_session(cache: &Mutex<Option<(Vec<UserSession>, Instant)>>, id: u32) -> bool {
    let guard = tm_core::sync::lock(cache);
    guard
        .as_ref()
        .is_some_and(|(sessions, _)| session_row(sessions, id))
}

/// Why the header's Disconnect and Sign-out buttons can or cannot act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionCommandState {
    /// A listed login session is selected: both commands may act on it.
    Ready,
    /// Nothing is selected, so there is nothing to act on.
    NoSelection,
    /// The selection is not a session the platform lists.
    NotASession,
    /// This platform cannot control sessions at all.
    Unsupported,
}

/// What the header's Disconnect and Sign-out buttons may do.
///
/// The selection is set by a click on any row, so it can name an account row or
/// a session that has ended since: only a listed login session reaches
/// [`SessionCommandState::Ready`].
fn session_state(
    cache: &Mutex<Option<(Vec<UserSession>, Instant)>>,
    selected: Option<u32>,
    can_disconnect: bool,
) -> SessionCommandState {
    let Some(id) = selected else {
        return SessionCommandState::NoSelection;
    };
    if !listed_session(cache, id) {
        return SessionCommandState::NotASession;
    }
    if !can_disconnect {
        return SessionCommandState::Unsupported;
    }
    SessionCommandState::Ready
}

/// Whether a row may dispatch Disconnect or Sign out.
///
/// The platform capability alone is not enough: an account row stands for
/// processes whose account has no login session, so there is nothing to act on.
fn session_actions_enabled(can_disconnect: bool, account_row: bool) -> bool {
    can_disconnect && !account_row
}

struct UsersCacheKey {
    snap_ts: u64,
    sessions_fetched: Instant,
    search: String,
    sort: tablekit::SortState,
    order: Vec<usize>,
    view_gen: u64,
    lang: i18n::Lang,
}

/// Cached per-snapshot Users aggregation and flattened display rows so
/// idle/hover/scroll frames skip re-aggregating all processes every repaint.
#[derive(Default)]
pub struct Cache {
    key: Option<UsersCacheKey>,
    page: Option<PageRows>,
    aggs: HashMap<u32, Agg>,
    rows: Vec<URow>,
    heat_max: HeatMax,
    aggs_hdr: Vec<String>,
}

/// Per-column maximum, for the heat band. Unmeasured cells are left out: they
/// must neither colour the band nor set the scale the measured ones are drawn
/// against.
#[derive(Default)]
struct HeatMax {
    max: [f64; VALUE_COLS],
}

impl HeatMax {
    fn intensity(&self, roll: &Roll) -> [f32; VALUE_COLS] {
        std::array::from_fn(|li| {
            if roll.known[li] {
                tablekit::norm(roll.values[li], self.max[li])
            } else {
                0.0
            }
        })
    }

    fn over<'a>(rolls: impl Iterator<Item = &'a Roll>) -> Self {
        let mut m = Self {
            max: [0.0; VALUE_COLS],
        };
        for roll in rolls {
            for li in 0..VALUE_COLS {
                if roll.known[li] {
                    m.max[li] = m.max[li].max(roll.values[li]);
                }
            }
        }
        m
    }
}

/// Paint one row's numeric block in the user's display order, and explain any
/// cell that reads "—" while the cursor is on it.
fn heat_row(
    ui: &egui::Ui,
    pal: &theme::Palette,
    table: &tablekit::TmTable,
    rect: egui::Rect,
    order: &[usize],
    roll: &Roll,
    heat_max: &HeatMax,
) -> Option<&'static str> {
    let raw_texts = roll.texts();
    let raw_heat = heat_max.intensity(roll);
    let cells: [HeatCell<'_>; VALUE_COLS] = std::array::from_fn(|slot| {
        let li = order[slot];
        HeatCell::new(raw_heat[li], raw_texts[li].as_ref())
    });
    table.heat_cells(ui, pal, rect, FIXED_COLS, &cells);

    let pointer = ui.ctx().pointer_latest_pos()?;
    order.iter().enumerate().find_map(|(slot, &li)| {
        (!roll.known[li] && table.col_rect(FIXED_COLS + slot, rect).contains(pointer))
            .then(|| value_columns::unavailable_tip(li))
            .flatten()
    })
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let ctx = ui.ctx().clone();
    if !app.actions.capabilities().users_sessions {
        ui.centered_and_justified(|ui| ui.weak(i18n::tr(K::ModuleThreadsUnavailable)));
        return;
    }

    {
        let stale = {
            let guard = tm_core::sync::lock(&app.shared.sessions_cache);
            match guard.as_ref() {
                Some((_, t)) => t.elapsed() > Duration::from_secs(5),
                None => true,
            }
        };
        if stale && app.shared.sessions_fetch.begin() {
            let cache = app.shared.sessions_cache.clone();
            let error_slot = app.shared.sessions_error.clone();
            let done = app.shared.sessions_fetch.flag();
            let actions = app.actions.clone();
            let wake = {
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            };
            let job = move || {
                let sessions = actions.list_user_sessions();
                *tm_core::sync::lock(&error_slot) = sessions
                    .as_ref()
                    .err()
                    .map(|error| i18n::trf(K::SessionsUnavailable, &[&error.to_string()]));
                *tm_core::sync::lock(&cache) = Some((sessions.unwrap_or_default(), Instant::now()));
                done.store(false, std::sync::atomic::Ordering::Relaxed);
                wake();
            };
            match &app.shared.executor {
                Some(executor) => {
                    if !executor.run_quiet(|| {}, job) {
                        app.shared.sessions_fetch.end();
                        app.shared.toast_alert(i18n::tr(K::ActionQueueFull));
                    }
                }
                None => {
                    drop(job);
                    app.shared.sessions_fetch.end();
                    app.shared.toast_alert(i18n::tr(K::ActionFailed));
                }
            }
        }
    }

    let caps = app.actions.capabilities();
    crate::app_ui::tab_header(
        app,
        ui,
        &pal,
        |app, ui| {
            // A row can be selected without being a session: an account row
            // stands for processes with no login session, and a selection
            // outlives the session it came from. Both commands therefore ask
            // the platform's own list instead of the selection alone.
            let selected = app.selected_user;
            let can_disconnect = caps.user_disconnect;
            let state = session_state(&app.shared.sessions_cache, selected, can_disconnect);
            let enabled = matches!(state, SessionCommandState::Ready);
            // A dimmed command explains itself: neither cause is visible
            // anywhere else in the header.
            let why = match state {
                SessionCommandState::Ready | SessionCommandState::NoSelection => None,
                SessionCommandState::NotASession => Some(i18n::tr(K::SessionActionNeedsSession)),
                SessionCommandState::Unsupported => Some(i18n::tr(K::UserControlUnavailable)),
            };
            if crate::app_ui::header_cmd_button_why(
                ui,
                &pal,
                Icon::SlashCircle,
                i18n::tr(K::DisconnectUser),
                enabled,
                why,
            ) && let Some(id) = selected
            {
                session_action(
                    app,
                    &ctx,
                    id,
                    tm_platform::actions::UserSessionAction::Disconnect,
                );
            }
            if crate::app_ui::header_cmd_button_why(
                ui,
                &pal,
                Icon::Person,
                i18n::tr(K::SignOut),
                enabled,
                why,
            ) && let Some(id) = selected
            {
                session_action(
                    app,
                    &ctx,
                    id,
                    tm_platform::actions::UserSessionAction::Logoff,
                );
            }
            if caps.manage_user_accounts
                && crate::app_ui::header_cmd_button(
                    ui,
                    &pal,
                    Icon::Users,
                    i18n::tr(K::ManageUserAccounts),
                    true,
                )
            {
                let actions = app.actions.clone();
                app.run_shell_action(ui.ctx(), move || actions.manage_user_accounts());
            }
        },
        |app, ui| {
            if menu::item(ui, i18n::tr(K::RefreshNow)).clicked() {
                app.refresh_all();
                ui.close();
            }
            crate::app_ui::row_spacing_menu(app, ui, "users");
        },
    );

    if let Some(error) = tm_core::sync::lock(&app.shared.sessions_error).clone() {
        ui.centered_and_justified(|ui| ui.colored_label(pal.heat_high, error));
        return;
    }

    let sessions_arc = app.shared.sessions_cache.clone();
    let guard = tm_core::sync::lock(&sessions_arc);
    let Some((sessions_all, sessions_fetched)) = guard.as_ref() else {
        ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
        return;
    };
    let sessions_fetched = *sessions_fetched;
    let Some(snap) = app.latest_snapshot() else {
        return;
    };

    let order = app.users_value_order.clone();
    let sort = app.users_sort;
    let generation = app.processes_state.view_generation();
    let lang = i18n::lang();
    let mut cache = std::mem::take(&mut app.users_cache);
    let cache_hit = cache.key.as_ref().is_some_and(|k| {
        k.snap_ts == snap.timestamp_ms
            && k.sessions_fetched == sessions_fetched
            && k.search == app.search
            && k.sort == sort
            && k.order == order
            && k.view_gen == generation
            && k.lang == lang
    });
    let q = search::Query::new(&app.search);
    if !cache_hit {
        // Copied out so the cache lock is released before any row UI runs: the
        // row menu's "Sign out" goes through `session_action`, which locks this
        // same cache, and a std Mutex is not re-entrant — holding the guard for
        // the whole page froze the UI thread on that click. The rows are groups,
        // not just the listed sessions: an account whose processes carry no
        // session still gets one (`page_sessions`).
        let page = page_sessions(sessions_all, &snap.processes);
        drop(guard);
        let sessions: Vec<&UserSession> = page.refs();

        let mut aggs: HashMap<u32, Agg> = HashMap::with_capacity(sessions.len());
        for s in &sessions {
            aggs.insert(
                s.id,
                Agg {
                    roll: Roll::new(),
                    apps: HashMap::new(),
                },
            );
        }
        for p in &snap.processes {
            let sid = process_session_id(&sessions, &page.account_ids, p);
            let Some(sid) = sid else { continue };
            let Some(a) = aggs.get_mut(&sid) else {
                continue;
            };
            accumulate(a, p);
        }

        let mut rows: Vec<URow> = Vec::new();
        let mut visible_sessions = sessions
            .iter()
            .enumerate()
            .filter_map(|(index, session)| {
                let display = display_name(session, &snap.system.hostname);
                let agg = &aggs[&session.id];
                (q.is_empty()
                    || q.matches_any(
                        std::iter::once(display.as_str())
                            .chain(agg.apps.keys().map(String::as_str)),
                    ))
                .then_some(index)
            })
            .collect::<Vec<_>>();
        visible_sessions.sort_by(|left, right| {
            let a = sessions[*left];
            let b = sessions[*right];
            compare_users(
                a,
                &aggs[&a.id],
                b,
                &aggs[&b.id],
                &snap.system.hostname,
                sort,
            )
        });
        for i in visible_sessions {
            let s = sessions[i];
            let a = &aggs[&s.id];
            rows.push(URow::User(i));
            if app.processes_state.expanded_users.contains(&s.id) {
                let mut apps: Vec<(&String, &AppAgg)> = a.apps.iter().collect();
                apps.sort_by(|left, right| {
                    compare_user_apps(left.0, &left.1.roll, right.0, &right.1.roll, sort)
                });
                for (name, entry) in apps {
                    rows.push(URow::App {
                        session: s.id,
                        name: name.clone(),
                        exe: entry.exe.clone(),
                        roll: Box::new(entry.roll.clone()),
                    });
                }
            }
        }

        let heat_max = HeatMax::over(rows.iter().map(|r| match r {
            URow::User(i) => &aggs[&sessions[*i].id].roll,
            URow::App { roll, .. } => &**roll,
        }));
        let logical_hdr = Aggregates::from_snapshot(&snap).strings();
        let aggs_hdr = value_columns::in_display_order(&order, &logical_hdr);

        cache.page = Some(page);
        cache.aggs = aggs;
        cache.rows = rows;
        cache.heat_max = heat_max;
        cache.aggs_hdr = aggs_hdr;
        cache.key = Some(UsersCacheKey {
            snap_ts: snap.timestamp_ms,
            sessions_fetched,
            search: app.search.clone(),
            sort,
            order: order.clone(),
            view_gen: generation,
            lang,
        });
    } else {
        drop(guard);
    }

    let page = cache.page.as_ref().expect("users cache populated");
    let sessions: Vec<&UserSession> = page.refs();
    let aggs = &cache.aggs;
    let rows = &cache.rows;
    let heat_max = &cache.heat_max;
    let aggs_hdr = &cache.aggs_hdr;

    // Warm the icons of the app rows this rebuild just produced. The page
    // re-derives its rows from the live snapshot every frame, so `IconPrefetch`
    // — not the frame — decides when the cache is asked again: a new sample, a
    // new search, or an expansion (a session's app rows only exist while it is
    // expanded, so clicking one creates icon-bearing rows without a sample).
    if app
        .icons_prefetch
        .users_due(snap.timestamp_ms, generation, &app.search)
    {
        let keys = prefetch_keys(rows);
        app.prefetch_icons(keys);
    }

    // While a dialog is up it owns the keyboard: the page's nav, row keys and
    // menu key all stand down (`TaskManApp::modal_open`).
    let dialog_open = app.modal_open();
    // Arrow/Home/End/Page selection movement over the USER rows. Expanded
    // per-user app rows are presentation children without a selection or a
    // menu of their own, so they are skipped exactly like the synthetic
    // accounting rows on the Processes page. The session id is the row-owner
    // key: the one-shot scroll request parks under that identity.
    let row_h = app.row_height("users");
    if search::nav_gate(ui.ctx(), dialog_open) {
        let page_rows = tablekit::page_rows(ui.ctx(), "users", row_h).unwrap_or_else(|| {
            (ui.ctx().content_rect().height() / row_h).floor().max(1.0) as usize
        });
        let user_positions: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, URow::User(_)))
            .map(|(i, _)| i)
            .collect();
        if search::content_has_focus(ui.ctx())
            && app.selected_user.is_none()
            && !user_positions.is_empty()
            && let URow::User(i) = rows[user_positions[0]]
        {
            app.selected_user = Some(sessions[i].id);
            tablekit::request_row_scroll(ui.ctx(), "users", tablekit::stable_key(sessions[i].id));
        }
        if let Some(typed) = search::list_type_ahead(ui.ctx(), "users", dialog_open) {
            let selected = app.selected_user;
            let candidates = user_positions
                .iter()
                .filter_map(|&pos| match rows[pos] {
                    URow::User(i) => Some((sessions[i].id, sessions[i].user.as_str())),
                    URow::App { .. } => None,
                })
                .collect::<Vec<_>>();
            if let Some(id) = search::type_ahead_match(candidates, selected, &typed) {
                tablekit::request_row_scroll(ui.ctx(), "users", tablekit::stable_key(id));
                app.selected_user = Some(id);
            }
        }
        let current = app.selected_user.and_then(|id| {
            user_positions
                .iter()
                .position(|&row_index| match rows[row_index] {
                    URow::User(i) => sessions[i].id == id,
                    URow::App { .. } => false,
                })
        });
        if let Some(nav) = search::list_nav(ui.ctx(), dialog_open)
            .filter(|_| !tablekit::header_has_focus(ui.ctx(), "users"))
            && let Some(next) = search::moved_index(user_positions.len(), current, nav, page_rows)
            && let Some(&row_index) = user_positions.get(next)
            && let URow::User(i) = rows[row_index]
        {
            app.selected_user = Some(sessions[i].id);
            tablekit::request_row_scroll(ui.ctx(), "users", tablekit::stable_key(sessions[i].id));
        }
        // Left/Right are the chevron's keys, as on the Processes tree.
        if let Some(id) = app.selected_user
            && !tablekit::header_has_focus(ui.ctx(), "users")
        {
            apply_expand_keys(ui.ctx(), &mut app.processes_state, id);
        }
    }
    let focus_row = tablekit::take_row_scroll(ui.ctx(), "users").and_then(|key| {
        rows.iter().position(|row| match row {
            URow::User(i) => tablekit::stable_key(sessions[*i].id) == key,
            URow::App { .. } => false,
        })
    });

    let mut table = app
        .make_table("users", columns(&order))
        .with_row_height(row_h)
        // Only the numeric block is draggable: `heat_cells` paints the blue
        // band as one contiguous span, and the first cell owns the chevron.
        .reorderable(FIXED_COLS..FIXED_COLS + VALUE_COLS)
        .with_heat_from(FIXED_COLS);
    prepare_auto_fit_widths(
        ui, &mut table, rows, &sessions, aggs, &snap, aggs_hdr, &order,
    );
    let avail = tablekit::table_avail(ui);
    let clicked = tablekit::scrolled_rows(
        "users",
        ui,
        &pal,
        &mut table,
        avail,
        Some((
            value_columns::display_col(&order, app.users_sort.column),
            app.users_sort.ascending,
        )),
        Some(aggs_hdr),
        rows.len(),
        (!q.is_empty()).then_some(i18n::tr(K::NoMatches)),
        focus_row,
        None,
        |ui, table, _avail, _content_w, range| {
            for ri in range {
                match rows.get(ri) {
                    Some(URow::User(i)) => {
                        let s = sessions[*i];
                        let a = &aggs[&s.id];
                        let display = display_name(s, &snap.system.hostname);
                        user_row_ui(
                            app,
                            ui,
                            &pal,
                            table,
                            heat_max,
                            s,
                            a,
                            &display,
                            &order,
                            caps.user_disconnect,
                            page.is_account_row(s.id),
                            ri,
                        );
                    }
                    Some(URow::App {
                        session,
                        name,
                        exe,
                        roll,
                    }) => {
                        app_row_ui(
                            app,
                            ui,
                            &pal,
                            table,
                            *session,
                            name,
                            exe.as_deref(),
                            roll,
                            &order,
                            heat_max,
                            ri,
                        );
                    }
                    None => {}
                }
            }
        },
    );
    if let Some(column) = clicked {
        // The sort is held (and persisted) in LOGICAL terms: the display index
        // it was clicked at means nothing once the columns are dragged around.
        let logical = value_columns::logical_col(&order, column);
        app.users_sort.clicked(logical, logical >= FIXED_COLS);
        app.persist_sort("users", column_ids()[logical], app.users_sort.ascending);
    }
    if let Some((from, to)) = table.take_reorder()
        && value_columns::move_column(&mut app.users_value_order, from, to)
    {
        // Widths are stored per column id, so they follow their column; only
        // the order itself has to be written out.
        let ids = value_columns::saved_ids(&app.users_value_order);
        app.persist_column_order("users", ids, &value_columns::default_ids());
    }
    app.persist_table(&table);
    app.users_cache = cache;
}

fn compare_users(
    a: &UserSession,
    aa: &Agg,
    b: &UserSession,
    ba: &Agg,
    hostname: &str,
    sort: tablekit::SortState,
) -> Ordering {
    let a_name = display_name(a, hostname);
    let b_name = display_name(b, hostname);
    let primary = match sort.column {
        0 => tablekit::cmp_ignore_case(&a_name, &b_name),
        1 => session_state_rank(a.state).cmp(&session_state_rank(b.state)),
        li => compare_values(&aa.roll, &ba.roll, li),
    };
    tablekit::directed(primary, sort.ascending)
        .then_with(|| tablekit::cmp_ignore_case(&a_name, &b_name))
}

/// Order two rollups by one LOGICAL value column. An unmeasured cell sorts
/// below every measured one instead of tying with a real zero.
fn compare_values(a: &Roll, b: &Roll, logical: usize) -> Ordering {
    let li = logical - FIXED_COLS;
    a.key(li).partial_cmp(&b.key(li)).unwrap_or(Ordering::Equal)
}

fn compare_user_apps(
    a_name: &str,
    a_roll: &Roll,
    b_name: &str,
    b_roll: &Roll,
    sort: tablekit::SortState,
) -> Ordering {
    let names = || tablekit::cmp_ignore_case(a_name, b_name);
    let primary = match sort.column {
        li if li >= FIXED_COLS => compare_values(a_roll, b_roll, li),
        _ => names(),
    };
    tablekit::directed(primary, sort.ascending).then_with(names)
}

fn session_state_rank(state: tm_core::model::UserSessionState) -> u8 {
    use tm_core::model::UserSessionState as State;
    match state {
        State::Active => 0,
        State::Connected => 1,
        State::ConnectQuery => 2,
        State::Shadowing => 3,
        State::Disconnected => 4,
        State::Idle => 5,
        State::Listen => 6,
        State::Reset => 7,
        State::Down => 8,
        State::Init => 9,
        State::Unknown => 10,
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_auto_fit_widths(
    ui: &egui::Ui,
    table: &mut tablekit::TmTable,
    rows: &[URow],
    sessions: &[&UserSession],
    aggs: &HashMap<u32, Agg>,
    snap: &tm_core::model::Snapshot,
    agg_hdr: &[String],
    order: &[usize],
) {
    if !tablekit::auto_fit_wanted(ui) {
        return;
    }
    let mut fit: Vec<f32> = table
        .cols
        .iter()
        .map(|c| tablekit::text_width(ui, c.label, tablekit::FONT_HDR_LABEL) + 28.0)
        .collect();
    for row in rows {
        let (name, status, roll, name_extra) = match row {
            URow::User(i) => {
                let s = sessions[*i];
                let a = &aggs[&s.id];
                (
                    format!(
                        "{} ({})",
                        display_name(s, &snap.system.hostname),
                        a.roll.count
                    ),
                    session_status_label(s),
                    &a.roll,
                    66.0,
                )
            }
            URow::App { name, roll, .. } => (
                if roll.count > 1 {
                    format!("{name} ({})", roll.count)
                } else {
                    name.clone()
                },
                "",
                &**roll,
                88.0,
            ),
        };
        fit[0] = fit[0].max(tablekit::text_width(ui, &name, tablekit::FONT_ROW) + name_extra);
        fit[1] = fit[1].max(tablekit::text_width(ui, status, tablekit::FONT_ROW) + 22.0);
        let texts = value_columns::in_display_order(order, &roll.texts());
        for (slot, text) in texts.iter().enumerate() {
            fit[FIXED_COLS + slot] = fit[FIXED_COLS + slot]
                .max(tablekit::text_width(ui, text, tablekit::FONT_ROW) + 22.0);
        }
    }
    // Zip against the table's OWN numeric columns: this list is shared with
    // the Processes page, which has more of them.
    for (col, agg) in table
        .numeric_indices()
        .zip(agg_hdr.iter())
        .collect::<Vec<_>>()
    {
        fit[col] = fit[col].max(tablekit::text_width(ui, agg, tablekit::FONT_AGG) + 36.0);
    }
    table.apply_auto_fit(fit);
}

fn session_status_label(s: &UserSession) -> &'static str {
    match s.state {
        tm_core::model::UserSessionState::Active => "",
        tm_core::model::UserSessionState::Disconnected => i18n::tr(K::StDisconnected),
        tm_core::model::UserSessionState::Idle => i18n::tr(K::StIdle),
        tm_core::model::UserSessionState::Connected => i18n::tr(K::StConnected),
        _ => "",
    }
}

#[allow(clippy::too_many_arguments)]
fn user_row_ui(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    table: &tablekit::TmTable,
    heat_max: &HeatMax,
    s: &UserSession,
    a: &Agg,
    display: &str,
    order: &[usize],
    can_disconnect: bool,
    account_row: bool,
    index: usize,
) {
    let selected = app.selected_user == Some(s.id);
    let (rect, resp) = table.row(ui, pal, selected, ("user", s.id));
    if resp.hovered() {
        table.set_hovered_cell_stable_rect(ui.ctx(), rect);
    }
    table.describe_row(ui, &resp, display, index);

    let expanded = app.processes_state.expanded_users.contains(&s.id);
    let seed = egui::Id::unique(("user-chev", s.id));
    let toggled = table.chevron(ui, rect, expanded, true, pal, seed);
    if toggled {
        if !app.processes_state.expanded_users.remove(&s.id) {
            app.processes_state.expanded_users.insert(s.id);
        }
        // Expanding or collapsing changes the flattened row list (and on
        // expand adds app rows with new icon keys) without a new sample: bump
        // the display-model generation so both the view cache and icon
        // prefetch gate update immediately.
        app.processes_state.invalidate();
    }
    let icon_rect = egui::Rect::from_center_size(
        egui::Pos2::new(rect.left() + 38.0, rect.center().y),
        egui::Vec2::splat(table.icon_side()),
    );
    crate::icons::draw_at(ui, icon_rect, Icon::Person, pal.accent);
    let name_rect = table.col_rect(0, rect);
    ui.painter_at(name_rect).text(
        egui::Pos2::new(name_rect.left() + 56.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        format!("{} ({})", display, a.roll.count),
        egui::FontId::proportional(tablekit::FONT_ROW),
        pal.text,
    );

    table.text_cell(ui, rect, 1, session_status_label(s), pal, false);

    let unknown_tip = heat_row(ui, pal, table, rect, order, &a.roll, heat_max);

    if resp.clicked() {
        app.selected_user = Some(s.id);
    }
    // on_hover_text consumes the response (builder style), so it has to come
    // before the context menu is attached to it.
    let resp = match unknown_tip {
        Some(tip) => resp.on_hover_text(tip),
        None => resp,
    };
    // The menu is always attached: without the capability its actions show
    // disabled with an explanation instead of right-clicking into silence.
    // Enter while the Users table has focus opens it like the Menu key —
    // Disconnect/Sign-out are the only actions a session row offers, and an
    // account row shows them disabled: it has no session to act on, so its id
    // must never reach one. Both stand down while a dialog is up: a menu
    // opened over a dialog would strand there once the dialog contract
    // consumes Escape.
    let ctx = ui.ctx().clone();
    let selected_row = app.selected_user == Some(s.id);
    let enter_open = search::row_action_gate(&ctx, app.modal_open())
        && ctx.input(|i| i.key_pressed(egui::Key::Enter))
        && selected_row;
    let keyboard_open = (enter_open
        || (!ctx.any_popup_open() && menu::keyboard_menu_requested(&ctx)))
        && crate::search::content_has_focus(&ctx)
        && !app.modal_open()
        && selected_row;
    let can_act = session_actions_enabled(can_disconnect, account_row);
    let unavailable = if account_row {
        i18n::tr(K::SessionActionNeedsSession)
    } else {
        i18n::tr(K::UserControlUnavailable)
    };
    menu::context_menu_kb(&resp, keyboard_open, |ui| {
        ui.set_min_width(150.0);
        if menu::item_enabled(ui, i18n::tr(K::DisconnectUser), can_act)
            .on_disabled_hover_text(unavailable)
            .clicked()
        {
            session_action(
                app,
                &ctx,
                s.id,
                tm_platform::actions::UserSessionAction::Disconnect,
            );
            ui.close();
        }
        if menu::item_enabled(ui, i18n::tr(K::SignOut), can_act)
            .on_disabled_hover_text(unavailable)
            .clicked()
        {
            session_action(
                app,
                &ctx,
                s.id,
                tm_platform::actions::UserSessionAction::Logoff,
            );
            ui.close();
        }
    });
}

/// Right expands session `id`, Left collapses it.
fn apply_expand_keys(ctx: &egui::Context, state: &mut crate::tabs::processes::State, id: u32) {
    let (left, right) = ctx.input(|input| {
        (
            input.key_pressed(egui::Key::ArrowLeft) && !input.modifiers.any(),
            input.key_pressed(egui::Key::ArrowRight) && !input.modifiers.any(),
        )
    });
    let changed =
        (right && state.expanded_users.insert(id)) || (left && state.expanded_users.remove(&id));
    if changed {
        state.invalidate();
        ctx.request_repaint();
    }
}

#[allow(clippy::too_many_arguments)]
fn app_row_ui(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    table: &tablekit::TmTable,
    session_id: u32,
    name: &str,
    exe: Option<&str>,
    roll: &Roll,
    order: &[usize],
    heat_max: &HeatMax,
    index: usize,
) {
    // Same app name can appear under two users, so the key pairs the row
    // with its session.
    let (rect, resp) = table.row(ui, pal, false, ("app", session_id, name));
    table.describe_row(ui, &resp, name, index);
    let tex = app
        .shared
        .icons
        .icon_or_default(ui.ctx(), &app.actions, exe);
    table.icon_cell(ui, rect.translate(egui::vec2(22.0, 0.0)), tex.as_ref());
    let nr = table.col_rect(0, rect);
    let label = if roll.count > 1 {
        format!("{name} ({})", roll.count)
    } else {
        name.to_string()
    };
    ui.painter_at(nr).text(
        egui::Pos2::new(nr.left() + 56.0 + 22.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(tablekit::FONT_ROW),
        pal.text,
    );
    if let Some(tip) = heat_row(ui, pal, table, rect, order, roll, heat_max) {
        resp.on_hover_text(tip);
    }
}

fn display_name(s: &UserSession, hostname: &str) -> String {
    match &s.domain {
        Some(d)
            if !d.is_empty()
                && !d.eq_ignore_ascii_case(hostname)
                && !s.user.ends_with(&format!("@{d}")) =>
        {
            format!("{d}\\{}", s.user)
        }
        _ => s.user.clone(),
    }
}

fn session_action(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    id: u32,
    action: tm_platform::actions::UserSessionAction,
) {
    // These ids become `loginctl terminate-session` / Windows session commands,
    // so nothing that the platform does not list as a login session may get
    // past this point: an account row carries an expansion key, and a session
    // can end between the frame that painted the row and the click that lands
    // on it. Nothing is dispatched and no confirmation is parked for those.
    if !listed_session(&app.shared.sessions_cache, id) {
        return;
    }
    // High blast radius: signing out a session destroys its unsaved work.
    // Native Task Manager also confirms this step — never a one-click wipe
    // (security audit, GUI high-blast-radius safety). Disconnect is
    // non-destructive and stays immediate.
    if action == UserSessionAction::Logoff {
        let hostname = app
            .latest_snapshot()
            .map(|s| s.system.hostname.clone())
            .unwrap_or_default();
        let name = tm_core::sync::lock(&app.shared.sessions_cache)
            .as_ref()
            .and_then(|(list, _)| {
                list.iter()
                    .find(|s| s.id == id)
                    .map(|s| display_name(s, &hostname))
            })
            .unwrap_or_else(|| format!("(session {id})"));
        app.pending_session_logoff = Some((id, name));
        return;
    }
    dispatch_session_action(app, ctx, id, action);
}

fn dispatch_session_action(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    id: u32,
    action: tm_platform::actions::UserSessionAction,
) {
    // Second gate, because the sign-out dialog dispatches without going through
    // `session_action`: the confirmation can be older than the session list it
    // was opened from.
    if !listed_session(&app.shared.sessions_cache, id) {
        return;
    }
    let actions = app.actions.clone();
    app.run_action(
        ctx,
        move || match action {
            tm_platform::actions::UserSessionAction::Disconnect => {
                i18n::tr(K::SessionDisconnected).to_string()
            }
            tm_platform::actions::UserSessionAction::Logoff => {
                i18n::tr(K::UserSignedOut).to_string()
            }
        },
        move || actions.control_user_session(id, action),
    );
}

/// Confirmation dialog for the pending sign-out (`session_action` parks
/// Logoff here instead of dispatching it right away).
pub fn session_logoff_dialog(app: &mut TaskManApp, ctx: &egui::Context, _pal: &theme::Palette) {
    use egui::{Align2, Window};
    let Some((id, name)) = app.pending_session_logoff.clone() else {
        return;
    };
    let focus_id = egui::Id::unique("logoff-dialog-focus-primary");
    let restore_id = egui::Id::unique("logoff-dialog-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        // Remember what held keyboard focus before the dialog took it, so
        // closing can hand it back.
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }

    let mut open = true;
    // Sign-out is destructive: the SAFE action owns the default, so Enter
    // cancels until focus deliberately moves to Yes.
    let keys = crate::app_ui::consume_dialog_keys(ctx, true);
    let mut focused: bool = ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false);
    focused = crate::app_ui::update_end_task_dialog_focus(
        focused,
        keys.tab,
        keys.shift_tab,
        keys.left,
        keys.right,
    );
    let decision = crate::app_ui::dialog_key_decision(keys, focused, true);
    let pal = crate::theme::palette_ctx(ctx);
    let mut clicked = crate::app_ui::DialogButtonClick::None;
    Window::new(i18n::tr(K::SignOut))
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(crate::app_ui::CONFIRM_DIALOG_SIZE)
        .anchor(Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(i18n::trf(K::SignOutConfirm, &[&name]));
            ui.add_space(8.0);
            clicked = crate::app_ui::dialog_button_row(
                ui,
                ctx,
                &pal,
                i18n::tr(K::Cancel),
                Some((i18n::tr(K::Yes), true)),
                &mut focused,
            );
        });
    ctx.data_mut(|d| d.insert_temp(focus_id, focused));
    let cancel = !open
        || matches!(decision, Some(crate::app_ui::DialogDecision::Safe))
        || matches!(clicked, crate::app_ui::DialogButtonClick::Safe);
    let confirm = matches!(decision, Some(crate::app_ui::DialogDecision::Primary))
        || matches!(clicked, crate::app_ui::DialogButtonClick::Primary);
    if cancel || confirm {
        // Whichever way it resolved, hand keyboard focus back to what held
        // it before the dialog took it.
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
        app.pending_session_logoff = None;
    }
    if confirm {
        dispatch_session_action(app, ctx, id, UserSessionAction::Logoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::model::ProcessEntry;
    use value_columns::{CPU, DISK_ACT, GPU, NET};

    fn empty_agg() -> Agg {
        Agg {
            roll: Roll::new(),
            apps: HashMap::new(),
        }
    }

    /// The page warms exactly the keys its app rows paint, in row order, and one
    /// per distinct executable — the wiring a page-level test can reach without
    /// a GUI (the paint loop itself is not testable headlessly).
    #[test]
    fn an_expanded_session_prefetches_its_app_rows_in_order() {
        let row = |session: u32, name: &str, exe: Option<&str>| URow::App {
            session,
            name: name.to_string(),
            exe: exe.map(str::to_string),
            roll: Box::new(Roll::new()),
        };
        let rows = vec![
            URow::User(0),
            row(1, "editor", Some("/usr/bin/editor")),
            row(1, "editor helper", Some("/usr/bin/editor")),
            row(1, "kernel thread", None),
            row(2, "terminal", Some("/usr/bin/terminal")),
        ];
        assert_eq!(
            prefetch_keys(&rows),
            [
                "/usr/bin/editor".to_string(),
                "/usr/bin/terminal".to_string()
            ],
            "a user row and a row without an image contribute no key, and a \
             shared executable is one key"
        );
        assert!(prefetch_keys(&[]).is_empty());
    }

    fn with_net(name: &str, recv: Option<f64>, sent: Option<f64>) -> ProcessEntry {
        let mut p = ProcessEntry::new(1, name);
        p.net_recv_bps = recv;
        p.net_sent_bps = sent;
        p
    }

    /// The session row sums what the per-process traces measured, instead of
    /// the flat "—" it printed before there was a rollup at all.
    #[test]
    fn a_session_sums_the_optional_telemetry_of_its_processes() {
        let mut a = empty_agg();
        let mut first = with_net("a.exe", Some(1024.0), Some(512.0));
        first.disk_active_pct = Some(4.0);
        first.gpu_util_pct = Some(10.0);
        accumulate(&mut a, &first);
        accumulate(&mut a, &with_net("b.exe", Some(2048.0), None));

        assert_eq!(a.roll.count, 2);
        assert!(a.roll.known[NET] && a.roll.known[DISK_ACT] && a.roll.known[GPU]);
        assert_eq!(a.roll.values[NET], 3584.0);
        assert_eq!(a.roll.values[DISK_ACT], 4.0);
        assert_eq!(a.roll.values[GPU], 10.0);
        // Not an exact string: the decimal separator follows the locale.
        let text = a.roll.texts()[NET].clone();
        assert!(text.starts_with('3') && text.ends_with(" KB/s"), "{text}");
    }

    /// A session's GPU is its busiest engine, like the machine total above
    /// it. Summing the processes' own values put a user at 130 % — a game on
    /// 3D plus a video on the decoder — under a header of 80 %.
    #[test]
    fn session_gpu_is_the_busiest_engine_not_the_sum() {
        use tm_core::model::GpuEngineShare;
        let share = |engine, util_pct| GpuEngineShare {
            adapter: 0,
            engine,
            util_pct,
        };
        let mut game = with_net("game.exe", None, None);
        game.gpu_util_pct = Some(80.0);
        game.gpu_engines = vec![share(0, 80.0)];
        let mut video = with_net("video.exe", None, None);
        video.gpu_util_pct = Some(50.0);
        video.gpu_engines = vec![share(1, 50.0)];
        let mut overlay = with_net("overlay.exe", None, None);
        overlay.gpu_util_pct = Some(5.0);
        overlay.gpu_engines = vec![share(0, 5.0)];

        let mut a = empty_agg();
        for p in [&game, &video, &overlay] {
            accumulate(&mut a, p);
        }
        assert_eq!(a.roll.values[GPU], 85.0);
    }

    /// Core invariant: telemetry nobody measured renders as unknown, never as
    /// a zero, and it must not colour the heat band or set its maximum.
    #[test]
    fn unmeasured_columns_stay_unknown() {
        let mut a = empty_agg();
        accumulate(&mut a, &with_net("a.exe", None, None));
        for li in [CPU, NET, DISK_ACT, GPU] {
            assert!(!a.roll.known[li]);
            assert_eq!(a.roll.texts()[li], "—");
        }
        // ...while the columns every process reports stay real numbers.
        assert!(a.roll.known[1] && a.roll.known[2]);

        let mut loud = Roll::new();
        loud.values[NET] = 9_000.0;
        let heat = HeatMax::over([&loud].into_iter());
        assert_eq!(heat.max[NET], 0.0, "an unknown cell must not set the scale");
        assert_eq!(heat.intensity(&loud)[NET], 0.0);
    }

    /// A process that measured zero is a measurement: it prints a value, and
    /// only the absence of any reading falls back to unknown.
    #[test]
    fn a_measured_zero_is_not_unknown() {
        let mut a = empty_agg();
        let mut p = with_net("a.exe", Some(0.0), Some(0.0));
        p.gpu_util_pct = Some(0.0);
        p.cpu_pct = Some(0.0);
        accumulate(&mut a, &p);
        assert!(a.roll.known[CPU] && a.roll.known[NET] && a.roll.known[GPU]);
        assert_ne!(a.roll.texts()[CPU], "—");
        assert_ne!(a.roll.texts()[NET], "—");
        assert_ne!(a.roll.texts()[GPU], "—");
    }

    /// Unknown sorts below every measured value rather than tying with a
    /// session that genuinely sent nothing.
    #[test]
    fn unknown_sorts_below_a_measured_zero() {
        let mut measured = empty_agg();
        accumulate(&mut measured, &with_net("a.exe", Some(0.0), None));
        let mut unknown = empty_agg();
        accumulate(&mut unknown, &with_net("b.exe", None, None));
        assert!(unknown.roll.key(NET) < measured.roll.key(NET));
        assert_eq!(
            compare_values(&unknown.roll, &measured.roll, FIXED_COLS + NET),
            Ordering::Less
        );
    }

    /// The page shows the same six measurements as the Processes page, and
    /// the sort persists by id in LOGICAL order.
    #[test]
    fn the_page_mirrors_the_shared_column_catalogue() {
        let ids = column_ids();
        assert_eq!(ids.len(), FIXED_COLS + VALUE_COLS);
        assert_eq!(&ids[..2], &["user", "status"]);
        assert_eq!(ids[FIXED_COLS + GPU], "gpu");

        // Dragging GPU to the front changes where it is drawn, not what the
        // sort means.
        let mut order = value_columns::default_order();
        assert!(value_columns::move_column(
            &mut order,
            FIXED_COLS + GPU,
            FIXED_COLS
        ));
        let cols = columns(&order);
        assert_eq!(cols[FIXED_COLS].id, "gpu");
        assert_eq!(
            value_columns::logical_col(&order, FIXED_COLS),
            FIXED_COLS + GPU
        );
    }

    #[test]
    fn search_match_and_sort_orders_sessions() {
        let s1 = UserSession {
            id: 1,
            user: "Alice".into(),
            ..Default::default()
        };
        let s2 = UserSession {
            id: 2,
            user: "Bob".into(),
            ..Default::default()
        };
        let agg1 = empty_agg();
        let agg2 = empty_agg();

        // Name ascending: Alice before Bob
        assert_eq!(
            compare_users(
                &s1,
                &agg1,
                &s2,
                &agg2,
                "host",
                tablekit::SortState::new(0, true)
            ),
            Ordering::Less
        );
        // Name descending: Bob before Alice
        assert_eq!(
            compare_users(
                &s1,
                &agg1,
                &s2,
                &agg2,
                "host",
                tablekit::SortState::new(0, false)
            ),
            Ordering::Greater
        );
    }

    #[test]
    fn username_fallback_requires_one_unambiguous_session() {
        let alice = UserSession {
            id: 1,
            user: "alice".into(),
            ..Default::default()
        };
        let alice_remote = UserSession {
            id: 2,
            user: "alice".into(),
            ..Default::default()
        };
        let bob = UserSession {
            id: 3,
            user: "Bob".into(),
            ..Default::default()
        };

        let unique = [&bob];
        assert_eq!(unique_session_for_user(&unique, Some("Bob")), Some(3));
        assert_eq!(unique_session_for_user(&unique, Some("bob")), Some(3));

        let ambiguous = [&alice, &alice_remote, &bob];
        assert_eq!(unique_session_for_user(&ambiguous, Some("alice")), None);
    }

    /// Regression: Linux records a session id only where logind proves one, so
    /// a process started by SSH, cron or a daemon carries none, and the page
    /// dropped it outright. Its CPU never reached a row, so the per-session
    /// totals summed to less than the machine total with nothing on screen
    /// saying why. The account is known either way, so such a process gets a
    /// row under that account.
    #[test]
    fn a_process_without_a_session_rolls_up_under_its_account() {
        let alice = UserSession {
            id: 4,
            user: "alice".into(),
            ..Default::default()
        };
        let root = UserSession {
            id: 7,
            user: "root".into(),
            ..Default::default()
        };
        let listed = [alice, root];

        // root's cron job has no session of its own, but root has exactly one
        // listed session, so it belongs there and must not add a second root
        // row.
        let mut cron = ProcessEntry::new(11, "cron");
        cron.user = Some("root".into());
        cron.cpu_pct = Some(1.5);
        // bob only reaches this machine over SSH: no session anywhere.
        let mut ssh = ProcessEntry::new(12, "sshd");
        ssh.user = Some("bob".into());
        ssh.cpu_pct = Some(2.5);
        let mut bob_daemon = ProcessEntry::new(13, "bob-daemon");
        bob_daemon.user = Some("bob".into());
        // A kernel thread belongs to no account at all.
        let kernel = ProcessEntry::new(14, "kthreadd");
        let processes = [cron, ssh, bob_daemon, kernel];

        let page = page_sessions(&listed, &processes);
        let sessions: Vec<&UserSession> = page.refs();
        let row_of =
            |process: &ProcessEntry| process_session_id(&sessions, &page.account_ids, process);

        assert_eq!(
            row_of(&processes[0]),
            Some(7),
            "root has one session to join"
        );
        assert!(!page.account_ids.contains_key("root"));
        let bob_id = row_of(&processes[1]).expect("a session-less process still gets a row");
        assert_eq!(row_of(&processes[2]), Some(bob_id), "one account, one row");
        assert!(
            row_of(&processes[3]).is_none(),
            "no account, no invented row"
        );

        let bob_row = page
            .sessions
            .iter()
            .find(|row| row.id == bob_id)
            .expect("bob's row");
        assert_eq!(bob_row.user, "bob");
        assert_eq!(bob_row.state, tm_core::model::UserSessionState::Unknown);
        assert!(page.is_account_row(bob_id));
        assert!(
            !page.is_account_row(7),
            "a listed session is not an account row"
        );
        assert!(
            !listed.iter().any(|session| session.id == bob_id),
            "an account row must not borrow a platform session number"
        );

        // ...and the numbers land in that row instead of nowhere.
        let mut aggs: HashMap<u32, Agg> = HashMap::new();
        for session in &sessions {
            aggs.insert(session.id, empty_agg());
        }
        for process in &processes {
            let Some(id) = row_of(process) else { continue };
            accumulate(aggs.get_mut(&id).expect("every row is seeded"), process);
        }
        assert_eq!(aggs[&bob_id].roll.values[CPU], 2.5);
        assert_eq!(aggs[&bob_id].roll.count, 2);
        assert_eq!(aggs[&7].roll.values[CPU], 1.5);
    }

    /// An account row stands for processes whose account has no login session,
    /// so neither Disconnect nor Sign out may be offered on it: the platform
    /// capability alone does not decide, because there is no session behind the
    /// row and its id is an expansion key rather than a session number.
    #[test]
    fn an_account_row_offers_no_session_action() {
        let alice = UserSession {
            id: 4,
            user: "alice".into(),
            ..Default::default()
        };
        let mut daemon = ProcessEntry::new(21, "bob-daemon");
        daemon.user = Some("bob".into());
        let page = page_sessions(&[alice], &[daemon]);
        let bob = page
            .sessions
            .iter()
            .find(|session| session.user == "bob")
            .expect("bob's account row");
        assert!(page.is_account_row(bob.id));

        assert!(
            !session_actions_enabled(true, true),
            "an account row must not offer a session action, capability or not"
        );
        assert!(session_actions_enabled(true, false));
        assert!(!session_actions_enabled(false, false));
    }

    /// The header enables both commands from `selected_user`, which a click on
    /// any row sets. An account row's id — and a session that ended after it was
    /// selected — must leave them disabled, and an unavailable list is not a
    /// licence to guess a session number.
    #[test]
    fn an_unlisted_selection_keeps_the_header_actions_disabled() {
        let alice = UserSession {
            id: 4,
            user: "alice".into(),
            ..Default::default()
        };
        let mut daemon = ProcessEntry::new(22, "bob-daemon");
        daemon.user = Some("bob".into());
        let page = page_sessions(std::slice::from_ref(&alice), &[daemon]);
        let bob_id = page
            .sessions
            .iter()
            .find(|session| session.user == "bob")
            .expect("bob's account row")
            .id;
        let cache = Mutex::new(Some((vec![alice], Instant::now())));

        assert_eq!(
            session_state(&cache, Some(4), true),
            SessionCommandState::Ready,
            "a listed login session may act"
        );
        assert_eq!(
            session_state(&cache, Some(bob_id), true),
            SessionCommandState::NotASession,
            "an account row may not"
        );
        assert_eq!(
            session_state(&cache, Some(99), true),
            SessionCommandState::NotASession,
            "a selection that outlived its session may not"
        );
        let nothing_selected = session_state(&cache, None, true);
        assert_eq!(nothing_selected, SessionCommandState::NoSelection);
        let platform_cannot = session_state(&cache, Some(4), false);
        assert_eq!(platform_cannot, SessionCommandState::Unsupported);
        assert_eq!(
            session_state(&Mutex::new(None), Some(4), true),
            SessionCommandState::NotASession,
            "an unavailable list must not be guessed around"
        );
        assert!(!listed_session(&cache, bob_id));
    }
}
