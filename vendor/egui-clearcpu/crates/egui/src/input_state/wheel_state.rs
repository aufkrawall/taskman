use emath::{Rect, Vec2, vec2};

use crate::{InputOptions, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase};

/// If there has been no scroll event for this many seconds, the scroll action is over.
///
/// Tested on a mac touchpad 2025, where the largest observed gap between scroll events
/// was 68 ms. But we add some margin to be safe.
const SCROLL_ACTION_TIMEOUT: f64 = 0.150;

/// Like [`SCROLL_ACTION_TIMEOUT`], but for fingers resting on a trackpad mid-gesture,
/// which produce no events at all. Where we know the source is a finger (macOS),
/// the [`TouchPhase::End`] is reliable, so this is just a safety net.
const RESTING_FINGER_TIMEOUT: f64 = 1.0;

/// The current state of scrolling.
///
/// There are two important types of scroll input deviced:
/// * Discreen scroll wheels on a mouse
/// * Smooth scroll input from a trackpad
///
/// Scroll wheels will usually fire one single scroll event,
/// so it is important that egui smooths it out over time.
///
/// On the contrary, trackpads usually provide smooth scroll input,
/// and with kinetic scrolling (which on Mac is implemented by the OS)
/// scroll events can arrive _after_ the user lets go of the trackpad.
///
/// In either case, we consider use to be scrolling until there is no more
/// scroll events expected.
///
/// This means there are a few different states we can be in:
/// * Not scrolling
/// * "Smooth scrolling" (low-pass filter of discreet scroll events)
/// * Trackpad-scrolling (we receive begin/end phases for these)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Not scrolling,
    Static,

    /// We're smoothing out previous scroll events
    Smoothing,

    /// We're in-between [`TouchPhase::Start`] and [`TouchPhase::End`] of a trackpad scroll.
    ///
    /// The [`TouchPhase::End`] is not guaranteed to arrive (e.g. winit on Wayland sends
    /// [`TouchPhase::Start`] for some mouse wheels, but never [`TouchPhase::End`]),
    /// so this also ends if there are no scroll events for a while.
    InTouch,
}

/// Keeps track of wheel (scroll) input.
#[derive(Clone, Debug)]
pub struct WheelState {
    /// Are we currently in a scroll action?
    ///
    /// This may be true even if no scroll events came in this frame,
    /// but we are in a kinetic scroll or in a smoothed scroll.
    pub status: Status,

    /// What drove the latest scroll event: a wheel, fingers on a trackpad, OS momentum…
    pub source: MouseWheelSource,

    /// The modifiers at the start of the scroll.
    pub modifiers: Modifiers,

    /// Time of the last scroll event.
    pub last_wheel_event: f64,

    /// Used for smoothing the scroll delta.
    pub unprocessed_wheel_delta: Vec2,

    /// CLEARCPU (#17): how fast [`Self::unprocessed_wheel_delta`] is delivered at the moment.
    glide: Glide,

    /// How many points the user scrolled, smoothed over a few frames.
    ///
    /// The delta dictates how the _content_ should move.
    ///
    /// A positive X-value indicates the content is being moved right,
    /// as when swiping right on a touch-screen or track-pad with natural scrolling.
    ///
    /// A positive Y-value indicates the content is being moved down,
    /// as when swiping down on a touch-screen or track-pad with natural scrolling.
    ///
    /// [`crate::ScrollArea`] will both read and write to this field, so that
    /// at the end of the frame this will be zero if a scroll-area consumed the delta.
    pub smooth_wheel_delta: Vec2,
}

impl Default for WheelState {
    fn default() -> Self {
        Self {
            status: Status::Static,
            source: MouseWheelSource::Unknown,
            modifiers: Default::default(),
            last_wheel_event: f64::NEG_INFINITY,
            unprocessed_wheel_delta: Vec2::ZERO,
            glide: Glide::default(),
            smooth_wheel_delta: Vec2::ZERO,
        }
    }
}

/// So few points are delivered at once.
const SMOOTHING_REST: f32 = 0.2;

/// CLEARCPU (#17): moves the content as if it had some mass.
///
/// Upstream delivers a fixed share of what is left with every frame. So each notch of the wheel
/// starts with a jump, and the content moves by fits and starts even while the wheel turns evenly:
/// at 25 notches per second and 240 Hz, between 1 and 16 pixels per frame. Here, a notch changes
/// neither the speed nor the acceleration abruptly, and that becomes 5 to 7 pixels.
///
/// This is the solution of `(d/dt + RATE)³ rest = 0`, where `rest` is what is still to be
/// delivered. It does not depend on the length of the frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Glide {
    /// `(d/dt + RATE) rest`
    first: Vec2,

    /// `(d/dt + RATE)² rest`
    second: Vec2,
}

impl Glide {
    /// Per second. Half of a notch is delivered after 33 ms, and 99 % after 105 ms.
    const RATE: f32 = 80.0;

    /// Something was added to what is left.
    fn add(&mut self, delta: Vec2) {
        self.first += Self::RATE * delta;
        self.second += Self::RATE * Self::RATE * delta;
    }

    /// Returns what is left of `rest` after `dt` seconds.
    fn advance(&mut self, rest: Vec2, dt: f32) -> Vec2 {
        let decay = (-Self::RATE * dt).exp();
        let left = decay * (rest + dt * (self.first + 0.5 * dt * self.second));
        self.first = decay * (self.first + dt * self.second);
        self.second = decay * self.second;
        let is_over = left.abs().max_elem() <= SMOOTHING_REST
            && self.first.abs().max_elem() <= SMOOTHING_REST * Self::RATE;
        if is_over { Vec2::ZERO } else { left }
    }
}

impl WheelState {
    #[expect(clippy::too_many_arguments)]
    pub fn on_wheel_event(
        &mut self,
        viewport_rect: Rect,
        options: &InputOptions,
        time: f64,
        unit: MouseWheelUnit,
        delta: Vec2,
        phase: TouchPhase,
        source: MouseWheelSource,
        latest_modifiers: Modifiers,
    ) {
        if self.is_scroll_action_over(time) {
            // `after_events` only sees the timeout if a pass runs after it,
            // which is not the case if the app has been idle since the last scroll event.
            // Without this, an `InTouch` that never got its `TouchPhase::End`
            // would latch the modifiers of that old scroll action onto this new one.
            self.end_scroll_action();
        }

        self.last_wheel_event = time;
        self.source = source;
        match phase {
            crate::TouchPhase::Start => {
                self.status = Status::InTouch;
                self.modifiers = latest_modifiers;
            }
            crate::TouchPhase::Move => {
                match self.status {
                    Status::Static | Status::Smoothing => {
                        self.modifiers = latest_modifiers;
                        self.status = Status::Smoothing;
                    }
                    Status::InTouch => {
                        // If the user lets go of a modifier - ignore it.
                        // More kinematic scrolling may arrive.
                        // But if the users presses down new modifiers - heed it!
                        self.modifiers |= latest_modifiers;
                    }
                }

                let mut delta = match unit {
                    MouseWheelUnit::Point => delta,
                    MouseWheelUnit::Line => options.line_scroll_speed * delta,
                    MouseWheelUnit::Page => viewport_rect.height() * delta,
                };

                let is_horizontal = self
                    .modifiers
                    .matches_any(options.horizontal_scroll_modifier);
                let is_vertical = self.modifiers.matches_any(options.vertical_scroll_modifier);

                if is_horizontal && !is_vertical {
                    // Treat all scrolling as horizontal scrolling.
                    // Note: on Mac we already get horizontal scroll events when shift is down.
                    delta = vec2(delta.x + delta.y, 0.0);
                }
                if !is_horizontal && is_vertical {
                    // Treat all scrolling as vertical scrolling.
                    delta = vec2(0.0, delta.x + delta.y);
                }

                // Mouse wheels often go very large steps.
                // A single notch on a logitech mouse wheel connected to a Macbook returns 14.0 raw scroll delta.
                // So we smooth it out over several frames for a nicer user experience when scrolling in egui.
                // BUT: if the user is using a nice smooth mac trackpad, we don't add smoothing,
                // because it adds latency.
                let is_smooth = self.status == Status::InTouch
                    || match unit {
                        MouseWheelUnit::Point => delta.length() < 8.0, // a bit arbitrary here
                        MouseWheelUnit::Line | MouseWheelUnit::Page => false,
                    };

                if is_smooth {
                    self.smooth_wheel_delta += delta;
                } else {
                    self.unprocessed_wheel_delta += delta;
                    self.glide.add(delta);
                }
            }
            crate::TouchPhase::End => {
                self.status = Status::Static;
                // CLEARCPU (#14): one frame can get the last movement together with the end.
                self.smooth_wheel_delta += self.unprocessed_wheel_delta;
                self.unprocessed_wheel_delta = Default::default();
                self.glide = Default::default();
                if self.smooth_wheel_delta == Vec2::ZERO {
                    self.modifiers = Default::default();
                } // else they decide whether that movement zooms.
            }
            crate::TouchPhase::Cancel => {
                self.status = Status::Static;
                self.modifiers = Default::default();
                self.unprocessed_wheel_delta = Default::default();
                self.glide = Default::default();
                self.smooth_wheel_delta = Default::default();
            }
        }
    }

    pub fn after_events(&mut self, time: f64, dt: f32) {
        if self.unprocessed_wheel_delta != Vec2::ZERO {
            // CLEARCPU (#17): see `Glide`. A late frame must not look like a second, delayed scroll.
            // So whatever is left when the scroll action is over comes at once.
            let left = if self.is_scroll_action_over(time) {
                Vec2::ZERO
            } else {
                self.glide.advance(self.unprocessed_wheel_delta, dt)
            };
            self.smooth_wheel_delta += self.unprocessed_wheel_delta - left;
            self.unprocessed_wheel_delta = left;
            if left == Vec2::ZERO {
                self.glide = Default::default();
            }
        }

        if self.smooth_wheel_delta == Vec2::ZERO && self.is_scroll_action_over(time) {
            self.end_scroll_action();
        }
    }

    /// Has it been so long since the last scroll event that the scroll action must be over?
    ///
    /// On certain platforms, like web, we don't get the start & stop scrolling events,
    /// and on others (e.g. some mouse wheels on Wayland) we get a start but no stop event,
    /// so we rely on a timer.
    fn is_scroll_action_over(&self, time: f64) -> bool {
        let timeout = if self.status == Status::InTouch && self.source == MouseWheelSource::Trackpad
        {
            RESTING_FINGER_TIMEOUT
        } else {
            SCROLL_ACTION_TIMEOUT
        };
        self.status != Status::Static && timeout < time - self.last_wheel_event
    }

    fn end_scroll_action(&mut self) {
        self.status = Status::Static;
        self.modifiers = Default::default();
    }

    /// True if there is an active scroll action that might scroll more when using [`Self::smooth_wheel_delta`].
    pub fn is_scrolling(&self) -> bool {
        self.status != Status::Static
    }

    pub fn ui(&self, ui: &mut crate::Ui) {
        let Self {
            status,
            source,
            modifiers,
            last_wheel_event,
            unprocessed_wheel_delta,
            glide: _,
            smooth_wheel_delta,
        } = self;

        let time = ui.input(|i| i.time);

        crate::Grid::new("ScrollState")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label("status");
                ui.monospace(format!("{status:?}"));
                ui.end_row();

                ui.label("source");
                ui.monospace(format!("{source:?}"));
                ui.end_row();

                ui.label("modifiers");
                ui.monospace(format!("{modifiers:?}"));
                ui.end_row();

                ui.label("last_wheel_event");
                ui.monospace(format!("{:.1}s ago", time - *last_wheel_event));
                ui.end_row();

                ui.label("unprocessed_wheel_delta");
                ui.monospace(unprocessed_wheel_delta.to_string());
                ui.end_row();

                ui.label("smooth_wheel_delta");
                ui.monospace(smooth_wheel_delta.to_string());
                ui.end_row();
            });
    }
}

#[cfg(test)]
mod tests {
    use emath::{Vec2, vec2};

    use crate::{
        Context, Event, Modifiers, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase,
    };

    fn wheel(phase: TouchPhase, modifiers: Modifiers) -> Event {
        wheel_from(phase, MouseWheelSource::Unknown, modifiers)
    }

    fn wheel_from(phase: TouchPhase, source: MouseWheelSource, modifiers: Modifiers) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0.0, -5.0),
            phase,
            source,
            modifiers,
        }
    }

    /// Runs one frame, and returns `(smooth_scroll_delta, zoom_delta, is_scrolling)`.
    fn run_frame(ctx: &Context, time: f64, events: Vec<Event>) -> (Vec2, f32, bool) {
        let input = RawInput {
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut result = None;
        let output = ctx.run_ui(input, |ui| {
            // Only the first pass sees the events:
            if result.is_none() {
                result =
                    Some(ui.input(|i| (i.smooth_scroll_delta(), i.zoom_delta(), i.is_scrolling())));
            }
        });
        output.drop_without_applying_deltas();
        result.unwrap_or_default()
    }

    /// winit on Wayland sends `TouchPhase::Start` for some mouse wheels, but never `TouchPhase::End`.
    ///
    /// See <https://github.com/emilk/egui/issues/8325>.
    #[test]
    fn modifiers_should_not_stick_when_touch_phase_end_never_arrives() {
        let ctx = Context::default();

        let (scroll, zoom, _) = run_frame(
            &ctx,
            0.0,
            vec![
                wheel(TouchPhase::Start, Modifiers::COMMAND),
                wheel(TouchPhase::Move, Modifiers::COMMAND),
            ],
        );
        assert_eq!(scroll, Vec2::ZERO, "ctrl+scroll should not scroll");
        assert!(zoom != 1.0, "ctrl+scroll should zoom");

        // Let go of ctrl, and scroll again a while later.
        // No frame runs in-between, like in a reactive app that has been idle:
        let (scroll, zoom, _) =
            run_frame(&ctx, 1.0, vec![wheel(TouchPhase::Move, Modifiers::NONE)]);
        assert_eq!(zoom, 1.0, "scrolling without ctrl should not zoom");
        assert_eq!(
            scroll,
            vec2(0.0, -5.0),
            "scrolling without ctrl should scroll"
        );
    }

    #[test]
    fn scroll_action_should_end_when_touch_phase_end_never_arrives() {
        let ctx = Context::default();

        let (_, _, is_scrolling) = run_frame(
            &ctx,
            0.0,
            vec![
                wheel(TouchPhase::Start, Modifiers::NONE),
                wheel(TouchPhase::Move, Modifiers::NONE),
            ],
        );
        assert!(is_scrolling, "we just scrolled");

        // `is_scrolling` hides tooltips, so it must not stay `true` forever:
        let (_, _, is_scrolling) = run_frame(&ctx, 1.0, vec![]);
        assert!(
            !is_scrolling,
            "no scroll events for a second: the scroll action is over"
        );
    }

    /// Letting go of a modifier during a (momentum) scroll should not change what the scroll does.
    ///
    /// See <https://github.com/emilk/egui/pull/7678>.
    #[test]
    fn modifiers_should_stick_until_touch_phase_end() {
        let ctx = Context::default();

        let (scroll, _, _) = run_frame(
            &ctx,
            0.0,
            vec![
                wheel(TouchPhase::Start, Modifiers::SHIFT),
                wheel(TouchPhase::Move, Modifiers::SHIFT),
            ],
        );
        assert_eq!(
            scroll,
            vec2(-5.0, 0.0),
            "shift+scroll should scroll horizontally"
        );

        // Let go of shift while the scroll events keep coming:
        let (scroll, _, is_scrolling) =
            run_frame(&ctx, 0.05, vec![wheel(TouchPhase::Move, Modifiers::NONE)]);
        assert_eq!(scroll, vec2(-5.0, 0.0), "should still scroll horizontally");
        assert!(is_scrolling, "the scroll action is still going");

        let (_, _, is_scrolling) =
            run_frame(&ctx, 0.1, vec![wheel(TouchPhase::End, Modifiers::NONE)]);
        assert!(!is_scrolling, "the scroll action ended");

        let (scroll, _, _) = run_frame(
            &ctx,
            0.2,
            vec![
                wheel(TouchPhase::Start, Modifiers::NONE),
                wheel(TouchPhase::Move, Modifiers::NONE),
            ],
        );
        assert_eq!(
            scroll,
            vec2(0.0, -5.0),
            "a new scroll action without shift is vertical"
        );
    }

    /// Fingers resting on a trackpad produce no events, but the scroll action is still going.
    #[test]
    fn resting_fingers_keep_the_scroll_action_alive() {
        let ctx = Context::default();
        let finger = MouseWheelSource::Trackpad;

        run_frame(
            &ctx,
            0.0,
            vec![
                wheel_from(TouchPhase::Start, finger, Modifiers::NONE),
                wheel_from(TouchPhase::Move, finger, Modifiers::NONE),
            ],
        );

        let (_, _, is_scrolling) = run_frame(&ctx, 0.5, vec![]);
        assert!(is_scrolling, "fingers are resting on the trackpad");

        let (_, _, is_scrolling) = run_frame(&ctx, 1.5, vec![]);
        assert!(
            !is_scrolling,
            "but we give up eventually, in case the end got lost"
        );

        // Without a known finger source, the short timeout applies:
        run_frame(&ctx, 2.0, vec![wheel(TouchPhase::Start, Modifiers::NONE)]);
        let (_, _, is_scrolling) = run_frame(&ctx, 2.5, vec![]);
        assert!(!is_scrolling);
    }
}

/// CLEARCPU (#17)
#[cfg(test)]
mod smoothing_tests {
    use super::*;

    /// Feeds a movement of `points` and returns what each frame scrolls.
    fn scroll(points: f32, dt: f32) -> Vec<f32> {
        let mut state = WheelState::default();
        let options = InputOptions {
            line_scroll_speed: 40.0,
            ..Default::default()
        };
        let viewport = Rect::from_min_size(crate::Pos2::ZERO, vec2(800.0, 600.0));
        state.on_wheel_event(
            viewport,
            &options,
            0.0,
            MouseWheelUnit::Line,
            vec2(0.0, points / options.line_scroll_speed),
            crate::TouchPhase::Move,
            MouseWheelSource::Unknown,
            Modifiers::NONE,
        );

        let mut steps = Vec::new();
        while state.unprocessed_wheel_delta != Vec2::ZERO {
            let time = steps.len() as f64 * f64::from(dt);
            state.smooth_wheel_delta = Vec2::ZERO;
            state.after_events(time, dt);
            steps.push(state.smooth_wheel_delta.y);
            assert!(steps.len() < 1000, "never ends");
        }
        steps
    }

    #[test]
    fn a_notch_starts_gently_and_ends_in_time() {
        for hz in [30.0, 60.0, 144.0, 240.0, 1000.0] {
            for points in [40.0, 400.0, -40.0] {
                let steps = scroll(points, 1.0 / hz);

                let total: f32 = steps.iter().sum();
                assert!((total - points).abs() < 0.01, "{hz} Hz: {steps:?}");

                let seconds = steps.len() as f32 / hz;
                assert!(
                    seconds < SCROLL_ACTION_TIMEOUT as f32 + 1.5 / hz,
                    "{hz} Hz took {seconds} s: {steps:?}"
                );
                assert!(3 <= steps.len(), "{hz} Hz jumped: {steps:?}");

                // Always in the direction of the wheel, first faster and then slower.
                assert!(steps.iter().all(|step| 0.0 <= step * points.signum()));
                let fastest = steps.iter().map(|step| step.abs()).fold(0.0, f32::max);
                let peak = steps.iter().position(|step| step.abs() == fastest);
                let peak = peak.expect("one of them");
                assert!(steps[..=peak].is_sorted_by_key(|step| step.abs()));
                let end = steps.len() - 1; // What is left at the end comes at once.
                assert!(steps[peak..end].is_sorted_by(|a, b| b.abs() <= a.abs()));
            }
        }
    }

    /// The same notches have to look the same on every display.
    #[test]
    fn the_motion_does_not_depend_on_the_refresh_rate() {
        let position = |hz: usize, milliseconds: usize| {
            let frames = hz * milliseconds / 1000;
            let steps = scroll(400.0, 1.0 / hz as f32);
            steps.iter().take(frames).sum::<f32>()
        };
        for milliseconds in [20, 40, 80] {
            let reference = position(1000, milliseconds);
            for hz in [50, 100, 250, 500] {
                let position = position(hz, milliseconds);
                assert!(
                    (position - reference).abs() < 0.1,
                    "{hz} Hz, {milliseconds} ms: {position} instead of {reference}"
                );
            }
        }
    }

    #[test]
    fn an_evenly_turned_wheel_scrolls_evenly() {
        const HZ: usize = 240;
        const FRAMES_PER_NOTCH: usize = 10; // 24 notches per second

        let mut state = WheelState::default();
        let mut steps = Vec::new();
        for frame in 0..HZ {
            let time = frame as f64 / HZ as f64;
            if frame % FRAMES_PER_NOTCH == 0 {
                state.on_wheel_event(
                    Rect::EVERYTHING,
                    &InputOptions::default(),
                    time,
                    MouseWheelUnit::Line,
                    vec2(0.0, 1.0),
                    crate::TouchPhase::Move,
                    MouseWheelSource::Unknown,
                    Modifiers::NONE,
                );
            }
            state.smooth_wheel_delta = Vec2::ZERO;
            state.after_events(time, 1.0 / HZ as f32);
            steps.push(state.smooth_wheel_delta.y);
        }

        let steady = &steps[HZ / 4..];
        let slowest = steady.iter().copied().fold(f32::INFINITY, f32::min);
        let fastest = steady.iter().copied().fold(0.0, f32::max);
        assert!(fastest < 1.6 * slowest, "{slowest}..{fastest}: {steady:?}");
    }

    #[test]
    fn late_frames_do_not_prolong_a_notch() {
        assert!(scroll(40.0, 0.05).len() <= 4);
        assert!(scroll(40.0, 0.1).len() <= 3);
    }
}
