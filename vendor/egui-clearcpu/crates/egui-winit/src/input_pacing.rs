//! CLEARCPU (#10, #14): decides which mouse moves and wheel events repaint, and when.
//!
//! Upstream runs a full UI pass (layout, tessellation, painting) for each of them, and a mouse can
//! send a thousand per second. Here a mouse move that changes nothing on screen does not repaint,
//! and everything else repaints at most once per display refresh.

use std::sync::LazyLock;

use egui::{Id, Pos2, Rect, ViewportId, mutex::Mutex};
use web_time::{Duration, Instant};
use winit::{
    event::{MouseScrollDelta, TouchPhase, WindowEvent},
    window::Window,
};

/// What happened to the mouse moves, for an app's own diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerMoveStats {
    pub total_moves: u64,
    /// The position in points did not change.
    pub skipped_dup_pos: u64,
    /// A repaint is already scheduled.
    pub skipped_coalesced: u64,
    /// The same widgets are under the pointer.
    pub skipped_same_target: u64,
    /// The pointer left the rect of [`set_pointer_stable_rect`].
    pub vetoed_by_stable_rect: u64,
    pub repaint_now: u64,
    pub trailing_armed: u64,
    /// Repainted at once, because of a drag for example.
    pub pointer_active_now: u64,
}

/// What happened to the wheel events, for an app's own diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelRepaintStats {
    pub wheel_events: u64,
    /// Left to a repaint that comes later.
    pub coalesced_events: u64,
    pub immediate_repaints: u64,
    pub trailing_repaints: u64,
}

static POINTER_MOVE_STATS: LazyLock<Mutex<PointerMoveStats>> = LazyLock::new(Default::default);
static WHEEL_REPAINT_STATS: LazyLock<Mutex<WheelRepaintStats>> = LazyLock::new(Default::default);

/// Returns the counts since the last call.
pub fn pointer_move_stats_take() -> PointerMoveStats {
    core::mem::take(&mut *POINTER_MOVE_STATS.lock())
}

/// Returns the counts since the last call.
pub fn wheel_repaint_stats_take() -> WheelRepaintStats {
    core::mem::take(&mut *WHEEL_REPAINT_STATS.lock())
}

fn stable_rect_id(viewport_id: ViewportId) -> Id {
    Id::unique(("egui-winit/pointer-stable-rect", viewport_id))
}

/// Declares that the image does not change while the pointer moves within `rect`.
///
/// Without it, only a change of the widgets under the pointer repaints. An app needs this where
/// a part of a widget reacts to the pointer, for example a table row whose tooltip depends on the
/// cell. Pass [`Rect::NOTHING`] for something that follows the pointer.
///
/// Several rects in one frame are intersected. Call [`clear_pointer_stable_rect`] at the start of
/// each frame.
pub fn set_pointer_stable_rect(ctx: &egui::Context, rect: Rect) {
    let id = stable_rect_id(ctx.viewport_id());
    ctx.data_mut(|data| {
        let previous = data.get_temp::<Rect>(id);
        let rect = previous.map_or(rect, |previous| previous.intersect(rect));
        data.insert_temp(id, rect);
    });
}

/// Forgets the rect of [`set_pointer_stable_rect`].
pub fn clear_pointer_stable_rect(ctx: &egui::Context) {
    let id = stable_rect_id(ctx.viewport_id());
    ctx.data_mut(|data| data.remove::<Rect>(id));
}

fn is_outside_stable_rect(ctx: &egui::Context, viewport_id: ViewportId, pos: Pos2) -> bool {
    ctx.data(|data| data.get_temp::<Rect>(stable_rect_id(viewport_id)))
        .is_some_and(|rect| !rect.contains(pos))
}

/// Allows one repaint per interval. A request that comes too early gets a repaint at the end of
/// the interval, so that the last event is always shown.
#[derive(Default)]
struct Throttle {
    last_repaint: Option<Instant>,
    /// The repaint at the end of the interval, if there is one.
    scheduled_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Repaint {
    Now,
    After(Duration),
    /// The scheduled repaint is enough.
    Scheduled,
}

impl Throttle {
    fn is_scheduled(&self, now: Instant) -> bool {
        self.scheduled_at.is_some_and(|at| now < at)
    }

    fn note_repaint(&mut self, now: Instant) {
        self.last_repaint = Some(now);
        self.scheduled_at = None;
    }

    fn request(&mut self, now: Instant, interval: Duration) -> Repaint {
        if self.is_scheduled(now) {
            return Repaint::Scheduled;
        }
        if let Some(next) = self
            .last_repaint
            .and_then(|last| last.checked_add(interval))
            && now < next
        {
            self.scheduled_at = Some(next);
            return Repaint::After(next - now);
        }
        self.note_repaint(now);
        Repaint::Now
    }
}

/// The widgets under the pointer, as far as egui highlights them.
#[derive(Debug, Default, PartialEq, Eq)]
struct HoverTargets {
    contains_pointer: Vec<Id>,
    click: Option<Id>,
    drag: Option<Id>,
}

impl HoverTargets {
    fn update(&mut self, ctx: &egui::Context, viewport_id: ViewportId, pos: Pos2) {
        let hits = ctx.hit_test_last_pass_for(viewport_id, pos);
        self.contains_pointer.clear();
        self.contains_pointer
            .extend(hits.contains_pointer.iter().map(|widget| widget.id));
        self.click = hits.click.map(|widget| widget.id);
        self.drag = hits.drag.map(|widget| widget.id);
    }
}

#[derive(Default)]
struct HoverCache {
    /// The pass and the position that `shown` belongs to.
    key: Option<(u64, Pos2)>,
    shown: HoverTargets,
    /// Only kept for its allocation.
    new: HoverTargets,
}

impl HoverCache {
    /// Would the pointer at `pos` highlight other widgets than the last pass did?
    fn would_change(&mut self, ctx: &egui::Context, viewport_id: ViewportId, pos: Pos2) -> bool {
        let Some(shown_pos) = ctx.input_for(viewport_id, |i| i.pointer.latest_pos()) else {
            return true;
        };
        let key = (ctx.cumulative_pass_nr_for(viewport_id), shown_pos);
        if self.key != Some(key) {
            self.shown.update(ctx, viewport_id, shown_pos);
            self.key = Some(key);
        }
        self.new.update(ctx, viewport_id, pos);
        self.new != self.shown
    }
}

/// The time between two refreshes of the display. Asking for it is slow on Windows.
#[derive(Default)]
struct RefreshInterval {
    cached: Option<(Duration, Instant)>,
}

impl RefreshInterval {
    const MAX_AGE: Duration = Duration::from_secs(2);

    fn get(&mut self, now: Instant, query: impl FnOnce() -> Duration) -> Duration {
        if let Some((interval, since)) = self.cached
            && now.saturating_duration_since(since) < Self::MAX_AGE
        {
            return interval;
        }
        let interval = query();
        self.cached = Some((interval, now));
        interval
    }
}

fn query_refresh_interval(window: &Window) -> Duration {
    refresh_interval(
        window
            .current_monitor()
            .and_then(|monitor| monitor.refresh_rate_millihertz()),
    )
}

/// Ignores rates below 20 Hz. Windows reports 1 Hz for "the default of the hardware", for example
/// in a remote session. egui also subtracts one frame from every repaint delay, so with frames of
/// a second it would repaint without end.
fn refresh_interval(millihertz: Option<u32>) -> Duration {
    let millihertz = millihertz
        .filter(|millihertz| 20_000 <= *millihertz)
        .unwrap_or(60_000);
    Duration::from_secs_f64(1000.0 / f64::from(millihertz)).max(Duration::from_millis(2))
}

/// The moved pointer, see [`InputPacing::on_pointer_move`].
pub(crate) struct PointerMove {
    pub old_pos: Option<Pos2>,
    pub new_pos: Pos2,
    /// A drag for example. It always repaints at once.
    pub is_active: bool,
}

/// The pacing of one window.
#[derive(Default)]
pub(crate) struct InputPacing {
    pointer: Throttle,
    wheel: Throttle,
    hover: HoverCache,
    refresh: RefreshInterval,
}

impl InputPacing {
    /// Call this for each event.
    pub fn on_window_event(&mut self, event: &WindowEvent) {
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Focused(true)
        ) {
            self.refresh.cached = None;
        }
    }

    /// Call this when a frame takes `events`. Returns how long the frame will be shown.
    pub fn on_frame(&mut self, window: &Window, events: &[egui::Event]) -> Duration {
        let now = Instant::now();
        self.note_frame(now, events);
        self.refresh.get(now, || query_refresh_interval(window))
    }

    fn note_frame(&mut self, now: Instant, events: &[egui::Event]) {
        if events
            .iter()
            .any(|event| matches!(event, egui::Event::MouseWheel { .. }))
        {
            self.wheel.note_repaint(now);
        }
        if events
            .iter()
            .any(|event| matches!(event, egui::Event::PointerMoved(_)))
        {
            self.pointer.note_repaint(now);
        }
    }

    /// Returns whether to repaint now. If a later repaint is needed, this requests it.
    pub fn on_pointer_move(
        &mut self,
        ctx: &egui::Context,
        viewport_id: ViewportId,
        window: &Window,
        pointer: &PointerMove,
    ) -> bool {
        self.pace_pointer_move(
            ctx,
            viewport_id,
            pointer,
            Instant::now(),
            || query_refresh_interval(window),
            &mut POINTER_MOVE_STATS.lock(),
        )
    }

    fn pace_pointer_move(
        &mut self,
        ctx: &egui::Context,
        viewport_id: ViewportId,
        pointer: &PointerMove,
        now: Instant,
        query_interval: impl FnOnce() -> Duration,
        stats: &mut PointerMoveStats,
    ) -> bool {
        stats.total_moves += 1;
        if pointer.is_active {
            stats.pointer_active_now += 1;
            stats.repaint_now += 1;
            self.pointer.note_repaint(now);
            return true;
        }
        if pointer.old_pos == Some(pointer.new_pos) {
            stats.skipped_dup_pos += 1;
            return false;
        }
        // The throttle would find this too, but the checks below are slower.
        if self.pointer.is_scheduled(now) {
            stats.skipped_coalesced += 1;
            return false;
        }
        if is_outside_stable_rect(ctx, viewport_id, pointer.new_pos) {
            stats.vetoed_by_stable_rect += 1;
        } else if !self.hover.would_change(ctx, viewport_id, pointer.new_pos) {
            stats.skipped_same_target += 1;
            return false;
        }

        let interval = self.refresh.get(now, query_interval);
        match self.pointer.request(now, interval) {
            Repaint::Now => {
                stats.repaint_now += 1;
                true
            }
            Repaint::After(delay) => {
                stats.trailing_armed += 1;
                ctx.request_repaint_after_for(delay, viewport_id);
                false
            }
            Repaint::Scheduled => {
                stats.skipped_coalesced += 1;
                false
            }
        }
    }

    /// Returns whether to repaint now. If a later repaint is needed, this requests it.
    pub fn on_wheel(
        &mut self,
        ctx: &egui::Context,
        viewport_id: ViewportId,
        window: &Window,
        delta: MouseScrollDelta,
        phase: TouchPhase,
    ) -> bool {
        let moves = match delta {
            MouseScrollDelta::LineDelta(x, y) => x != 0.0 || y != 0.0,
            MouseScrollDelta::PixelDelta(delta) => delta.x != 0.0 || delta.y != 0.0,
        };
        // The start and the end of a gesture matter without a movement too.
        let needs_repaint = moves || phase != TouchPhase::Moved;
        self.pace_wheel(
            ctx,
            viewport_id,
            needs_repaint,
            Instant::now(),
            || query_refresh_interval(window),
            &mut WHEEL_REPAINT_STATS.lock(),
        )
    }

    fn pace_wheel(
        &mut self,
        ctx: &egui::Context,
        viewport_id: ViewportId,
        needs_repaint: bool,
        now: Instant,
        query_interval: impl FnOnce() -> Duration,
        stats: &mut WheelRepaintStats,
    ) -> bool {
        stats.wheel_events += 1;
        if !needs_repaint {
            return false;
        }
        let interval = self.refresh.get(now, query_interval);
        match self.wheel.request(now, interval) {
            Repaint::Now => {
                stats.immediate_repaints += 1;
                true
            }
            Repaint::After(delay) => {
                stats.coalesced_events += 1;
                stats.trailing_repaints += 1;
                ctx.request_repaint_after_for(delay, viewport_id);
                false
            }
            Repaint::Scheduled => {
                stats.coalesced_events += 1;
                false
            }
        }
    }
}

/// Adds a mouse move, or replaces the last event if that is one too.
///
/// Moves that do not repaint would pile up otherwise.
pub(crate) fn push_pointer_moved(
    events: &mut Vec<egui::Event>,
    pos: Pos2,
    any_pointer_button_down: bool,
) {
    if !any_pointer_button_down && let Some(egui::Event::PointerMoved(last)) = events.last_mut() {
        *last = pos;
    } else {
        events.push(egui::Event::PointerMoved(pos));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    const INTERVAL: Duration = Duration::from_millis(16);

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn throttle_repaints_once_per_interval_and_never_drops_the_last_event() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        assert_eq!(throttle.request(t0, INTERVAL), Repaint::Now);
        assert_eq!(
            throttle.request(t0 + ms(4), INTERVAL),
            Repaint::After(ms(12))
        );
        assert_eq!(throttle.request(t0 + ms(8), INTERVAL), Repaint::Scheduled);

        // The scheduled repaint ran.
        throttle.note_repaint(t0 + ms(16));
        assert_eq!(
            throttle.request(t0 + ms(17), INTERVAL),
            Repaint::After(ms(15))
        );

        // This one never came. The next event must not wait for it.
        assert_eq!(throttle.request(t0 + ms(40), INTERVAL), Repaint::Now);
        assert_eq!(throttle.request(t0 + ms(100), INTERVAL), Repaint::Now);
    }

    /// Runs a pass with the pointer at `pointer` and a clickable widget at `widget`.
    fn pass_with_widget(ctx: &egui::Context, pointer: Pos2, widget: Rect) {
        let input = egui::RawInput {
            events: vec![egui::Event::PointerMoved(pointer)],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            ui.interact(widget, Id::unique("widget"), egui::Sense::click());
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn hover_changes_with_the_widgets_under_the_pointer() {
        let ctx = egui::Context::default();
        let mut cache = HoverCache::default();
        let widget = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 20.0));
        let inside = pos2(10.0, 10.0);
        let blank = pos2(500.0, 500.0);

        // Nothing was shown yet.
        assert!(cache.would_change(&ctx, ViewportId::ROOT, inside));

        pass_with_widget(&ctx, inside, widget);
        assert!(!cache.would_change(&ctx, ViewportId::ROOT, pos2(90.0, 10.0)));
        assert!(cache.would_change(&ctx, ViewportId::ROOT, blank));

        pass_with_widget(&ctx, blank, widget);
        assert!(!cache.would_change(&ctx, ViewportId::ROOT, pos2(600.0, 600.0)));
        assert!(cache.would_change(&ctx, ViewportId::ROOT, inside));
        // egui already highlights a widget if the pointer is close to it.
        assert!(cache.would_change(&ctx, ViewportId::ROOT, pos2(102.0, 10.0)));
    }

    #[test]
    fn hover_and_stable_rect_are_scoped_per_viewport() {
        let ctx = egui::Context::default();
        let child_vp = ViewportId::from_hash_of("secondary_viewport");
        let root_widget = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 20.0));
        let child_widget = Rect::from_min_size(pos2(200.0, 200.0), vec2(100.0, 20.0));

        // Run a root pass with a widget at (0..100, 0..20) and a root stable rect.
        let root_input = egui::RawInput {
            viewport_id: ViewportId::ROOT,
            events: vec![egui::Event::PointerMoved(pos2(10.0, 10.0))],
            ..Default::default()
        };
        ctx.run_ui(root_input, |ui| {
            ui.interact(root_widget, Id::unique("root_w"), egui::Sense::click());
            set_pointer_stable_rect(ui.ctx(), root_widget);
        })
        .drop_without_applying_deltas();

        // Run a child viewport pass with a widget at (200..300, 200..220) and its own stable rect.
        let mut child_input = egui::RawInput {
            viewport_id: child_vp,
            events: vec![egui::Event::PointerMoved(pos2(210.0, 210.0))],
            ..Default::default()
        };
        child_input.viewports.insert(child_vp, Default::default());
        ctx.run_ui(child_input, |ui| {
            ui.interact(child_widget, Id::unique("child_w"), egui::Sense::click());
            set_pointer_stable_rect(ui.ctx(), child_widget);
        })
        .drop_without_applying_deltas();

        let mut child_cache = HoverCache::default();
        assert!(
            !child_cache.would_change(&ctx, child_vp, pos2(280.0, 210.0)),
            "moving inside child widget must stay on same target"
        );
        assert!(
            child_cache.would_change(&ctx, child_vp, pos2(10.0, 10.0)),
            "leaving child widget must report hover change even though root has a widget there"
        );
        assert!(!is_outside_stable_rect(&ctx, child_vp, pos2(250.0, 210.0)));
        assert!(is_outside_stable_rect(&ctx, child_vp, pos2(10.0, 10.0)));
        assert!(!is_outside_stable_rect(
            &ctx,
            ViewportId::ROOT,
            pos2(10.0, 10.0)
        ));
    }

    #[test]
    fn stable_rects_are_intersected_until_cleared() {
        let ctx = egui::Context::default();
        let in_cell = pos2(15.0, 15.0);
        let in_row = pos2(45.0, 15.0);
        assert!(!is_outside_stable_rect(&ctx, ViewportId::ROOT, in_cell));

        let row = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 24.0));
        let cell = Rect::from_min_size(Pos2::ZERO, vec2(30.0, 24.0));
        set_pointer_stable_rect(&ctx, row);
        assert!(!is_outside_stable_rect(&ctx, ViewportId::ROOT, in_row));
        set_pointer_stable_rect(&ctx, cell);
        assert!(!is_outside_stable_rect(&ctx, ViewportId::ROOT, in_cell));
        assert!(is_outside_stable_rect(&ctx, ViewportId::ROOT, in_row));
        set_pointer_stable_rect(&ctx, Rect::NOTHING);
        assert!(is_outside_stable_rect(&ctx, ViewportId::ROOT, in_cell));

        clear_pointer_stable_rect(&ctx);
        assert!(!is_outside_stable_rect(&ctx, ViewportId::ROOT, in_cell));
    }

    #[test]
    fn pointer_throttle_paces_after_trailing_frame_runs() {
        let ctx = egui::Context::default();
        let widget = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 20.0));
        pass_with_widget(&ctx, pos2(10.0, 10.0), widget);
        set_pointer_stable_rect(&ctx, Rect::NOTHING);

        let mut pacing = InputPacing::default();
        let mut stats = PointerMoveStats::default();
        let t0 = Instant::now();
        let move_event = |old_x, new_x| PointerMove {
            old_pos: Some(pos2(old_x, 10.0)),
            new_pos: pos2(new_x, 10.0),
            is_active: false,
        };

        assert!(pacing.pace_pointer_move(
            &ctx,
            ViewportId::ROOT,
            &move_event(10.0, 20.0),
            t0,
            || INTERVAL,
            &mut stats
        ));
        assert!(!pacing.pace_pointer_move(
            &ctx,
            ViewportId::ROOT,
            &move_event(20.0, 30.0),
            t0 + ms(4),
            || INTERVAL,
            &mut stats
        ));

        // Trailing repaint runs at t0 + 16ms and consumes the queued PointerMoved.
        pacing.note_frame(t0 + ms(16), &[egui::Event::PointerMoved(pos2(30.0, 10.0))]);

        // A move 1ms after the trailing repaint must be paced, not painted immediately.
        assert!(!pacing.pace_pointer_move(
            &ctx,
            ViewportId::ROOT,
            &move_event(30.0, 40.0),
            t0 + ms(17),
            || INTERVAL,
            &mut stats
        ));
        assert_eq!(stats.trailing_armed, 2);
    }

    #[test]
    fn pointer_moves_repaint_only_when_something_changes() {
        let ctx = egui::Context::default();
        let widget = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 20.0));
        let start = pos2(10.0, 10.0);
        pass_with_widget(&ctx, start, widget);
        set_pointer_stable_rect(&ctx, widget);

        let mut pacing = InputPacing::default();
        let mut stats = PointerMoveStats::default();
        let t0 = Instant::now();
        let mut pos = start;
        let mut move_to = |time, new_pos, is_active| {
            let pointer = PointerMove {
                old_pos: Some(pos),
                new_pos,
                is_active,
            };
            pos = new_pos;
            pacing.pace_pointer_move(
                &ctx,
                ViewportId::ROOT,
                &pointer,
                t0 + ms(time),
                || INTERVAL,
                &mut stats,
            )
        };

        assert!(!move_to(0, start, false), "same position");
        assert!(!move_to(1, pos2(20.0, 10.0), false), "same widget");
        assert!(move_to(2, pos2(500.0, 500.0), false), "left the rect");
        assert!(!move_to(5, pos2(505.0, 500.0), false), "too early");
        assert!(!move_to(8, pos2(510.0, 500.0), false), "still too early");
        assert!(move_to(9, pos2(512.0, 500.0), true), "a drag never waits");

        assert_eq!(
            stats,
            PointerMoveStats {
                total_moves: 6,
                skipped_dup_pos: 1,
                skipped_coalesced: 1,
                skipped_same_target: 1,
                vetoed_by_stable_rect: 2,
                repaint_now: 2,
                trailing_armed: 1,
                pointer_active_now: 1,
            }
        );
    }

    #[test]
    fn a_fast_wheel_repaints_once_per_refresh() {
        let ctx = egui::Context::default();
        let delays = std::sync::Arc::new(Mutex::new(Vec::new()));
        let captured = std::sync::Arc::clone(&delays);
        ctx.set_request_repaint_callback(move |info| captured.lock().push(info.delay));

        let mut pacing = InputPacing::default();
        let mut stats = WheelRepaintStats::default();
        let t0 = Instant::now();
        let mut wheel = |time, needs_repaint| {
            pacing.pace_wheel(
                &ctx,
                ViewportId::ROOT,
                needs_repaint,
                t0 + ms(time),
                || INTERVAL,
                &mut stats,
            )
        };
        assert!(!wheel(0, false));
        assert!(wheel(1, true));
        assert!(!wheel(5, true));
        assert!(!wheel(9, true));

        assert_eq!(delays.lock().as_slice(), [ms(12)]);
        assert_eq!(
            stats,
            WheelRepaintStats {
                wheel_events: 4,
                coalesced_events: 2,
                immediate_repaints: 1,
                trailing_repaints: 1,
            }
        );
    }

    #[test]
    fn refresh_interval_is_cached_until_it_can_have_changed() {
        let mut pacing = InputPacing::default();
        let t0 = Instant::now();
        assert_eq!(pacing.refresh.get(t0, || ms(8)), ms(8));
        assert_eq!(pacing.refresh.get(t0 + ms(1999), || ms(4)), ms(8));
        assert_eq!(pacing.refresh.get(t0 + ms(2000), || ms(4)), ms(4));

        pacing.on_window_event(&WindowEvent::Focused(false));
        assert_eq!(pacing.refresh.get(t0 + ms(2001), || ms(8)), ms(4));
        pacing.on_window_event(&WindowEvent::Focused(true));
        assert_eq!(pacing.refresh.get(t0 + ms(2001), || ms(8)), ms(8));
    }

    #[test]
    fn implausible_refresh_rates_count_as_60_hz() {
        let hz_60 = Duration::from_secs_f64(1.0 / 60.0);
        for implausible in [None, Some(0), Some(1_000), Some(19_999)] {
            assert_eq!(refresh_interval(implausible), hz_60);
        }
        assert_eq!(refresh_interval(Some(20_000)), ms(50));
        assert_eq!(refresh_interval(Some(1_000_000)), ms(2));
    }

    #[test]
    fn queued_pointer_moves_are_merged_but_not_across_a_click() {
        let mut events = Vec::new();
        push_pointer_moved(&mut events, pos2(1.0, 1.0), false);
        push_pointer_moved(&mut events, pos2(2.0, 2.0), false);
        assert_eq!(events, [egui::Event::PointerMoved(pos2(2.0, 2.0))]);

        events.push(egui::Event::PointerButton {
            pos: pos2(2.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        push_pointer_moved(&mut events, pos2(3.0, 3.0), true);
        push_pointer_moved(&mut events, pos2(4.0, 4.0), true);
        assert_eq!(events.len(), 4);
    }
}
