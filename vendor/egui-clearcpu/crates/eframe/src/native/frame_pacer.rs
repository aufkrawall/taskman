//! CLEARCPU (#22): limits a renderer that nothing else paces to the refresh rate of the display.
//!
//! A present of the CPU renderer returns at once on Windows and X11. Without a limit, everything
//! that repaints continuously (a spinner, a fading scroll bar) runs as fast as the CPU allows.

use core::time::Duration;
use std::time::Instant;

use winit::window::Window;

#[cfg(target_os = "windows")]
use super::display_clock::DisplayClock;

/// Decides when the next frame of one window may start.
///
/// Repaints that the app asks for wait for the next slot, and there is one slot per display
/// refresh. A frame that shows new input does not wait, see [`Self::on_input`].
///
/// On Windows, the slots are the refreshes of the monitor, see [`DisplayClock`]. Elsewhere, and if
/// that fails, they follow a timer.
#[derive(Default)]
pub(super) struct FramePacer {
    last_frame: Option<LastFrame>,

    #[cfg(target_os = "windows")]
    clock: DisplayClock,
}

struct LastFrame {
    /// The earliest start of the next frame.
    next_slot: Instant,

    /// The time between two refreshes.
    #[cfg(target_os = "windows")]
    interval: Duration,
}

impl FramePacer {
    /// Call this when a frame starts. `interval_secs` is the time between two refreshes, or `None`
    /// if something else already paces this window.
    ///
    /// Returns how late the frame started, if it belongs to a refresh of the display. Motion looks
    /// even if a frame shows the state at that time.
    pub fn on_frame_start(&mut self, now: Instant, interval_secs: Option<f32>) -> Duration {
        #[cfg(target_os = "windows")]
        let refresh = self.clock.cancel();
        #[cfg(not(target_os = "windows"))]
        let refresh: Option<Instant> = None;

        let last_frame = self.last_frame.take();
        let Some(interval) = interval_secs.and_then(plausible_interval) else {
            return Duration::ZERO;
        };
        // The event loop always wakes up a little late. Counting from the slot instead of from
        // `now` keeps that from adding up to a lower frame rate.
        let start = refresh
            .or_else(|| last_frame.map(|frame| frame.next_slot))
            .filter(|slot| *slot <= now && now.duration_since(*slot) < interval)
            .unwrap_or(now);
        self.last_frame = Some(LastFrame {
            next_slot: start + interval,
            #[cfg(target_os = "windows")]
            interval,
        });
        if refresh.is_some() {
            now.duration_since(start)
        } else {
            Duration::ZERO
        }
    }

    /// Call this for input that has to be shown at once. The next frame does not wait.
    pub fn on_input(&mut self) {
        self.last_frame = None;
    }

    /// When a frame that is wanted `now` has to wait for a timer: until when?
    pub fn wait_until(&self, now: Instant) -> Option<Instant> {
        self.last_frame
            .as_ref()
            .map(|frame| frame.next_slot)
            .filter(|slot| now < *slot)
    }

    /// When a frame that is wanted `now` has to wait: until when?
    ///
    /// On Windows, the window is usually repainted before that, when the display refreshes.
    #[cfg_attr(
        not(target_os = "windows"),
        expect(clippy::needless_pass_by_ref_mut, reason = "Windows uses a thread")
    )]
    pub fn postpone(&mut self, window: &Window, now: Instant) -> Option<Instant> {
        #[cfg(target_os = "windows")]
        if let Some(frame) = &self.last_frame
            // Even a frame that took longer than a refresh is followed by one that starts together
            // with a refresh. That gives an even, lower rate.
            && now < frame.next_slot + frame.interval
            && self.clock.request_repaint(window, frame.interval)
        {
            return Some(now + MISSING_REFRESH);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = window;
        self.wait_until(now)
    }

    /// Call this at the end of a frame, with the time after which the app wants the next one.
    ///
    /// Time steps of an animation can be a little longer than a refresh takes, because the refresh
    /// rate is not known exactly. The next frame must not miss a refresh because of that.
    #[cfg(target_os = "windows")]
    pub fn on_frame_end(&mut self, window: &Window, repaint_delay: Duration) {
        if let Some(frame) = &self.last_frame
            && repaint_delay < frame.interval.mul_f32(1.25)
        {
            self.clock.request_repaint(window, frame.interval);
        }
    }
}

/// A window is painted without a refresh after this time. No display needs that long.
#[cfg(target_os = "windows")]
const MISSING_REFRESH: Duration = Duration::from_millis(100);

/// An interval that is not a plausible duration paces nothing rather than stalling the window.
fn plausible_interval(secs: f32) -> Option<Duration> {
    Duration::try_from_secs_f32(secs)
        .ok()
        .filter(|interval| !interval.is_zero() && *interval <= Duration::from_secs(1))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use egui::mutex::Mutex;

    use super::*;

    const REFRESH_RATE: f32 = 60.0;
    const INTERVAL: f32 = 1.0 / REFRESH_RATE;

    /// Runs `ui` for one second on a simulated clock, the way the event loop does: a frame starts
    /// once it was requested and the pacer lets it. Returns the number of frames.
    fn frames_per_second(paced: bool, mut ui: impl FnMut(&mut egui::Ui)) -> usize {
        /// A frame costs this much, and the event loop wakes up late by as much.
        const FRAME_COST: Duration = Duration::from_micros(200);

        let ctx = egui::Context::default();
        let requested_delay = Arc::new(Mutex::new(Some(Duration::ZERO)));
        ctx.set_request_repaint_callback({
            let requested_delay = Arc::clone(&requested_delay);
            move |info| {
                let mut requested = requested_delay.lock();
                *requested = Some(requested.map_or(info.delay, |delay| delay.min(info.delay)));
            }
        });

        let mut pacer = FramePacer::default();
        let start = Instant::now();
        let mut now = start;
        let mut frames = 0;
        loop {
            // Not `while let`: that would hold the lock while the frame runs.
            let requested = requested_delay.lock().take();
            let Some(delay) = requested else {
                break; // nothing left to animate
            };
            now += delay;
            now = pacer.wait_until(now).unwrap_or(now) + FRAME_COST;
            let time = now - start;
            if Duration::from_secs(1) <= time {
                break;
            }
            pacer.on_frame_start(now, paced.then_some(INTERVAL));
            frames += 1;
            ctx.run_ui(
                egui::RawInput {
                    time: Some(time.as_secs_f64()),
                    predicted_dt: INTERVAL,
                    ..Default::default()
                },
                &mut ui,
            )
            .drop_without_applying_deltas();
        }
        frames
    }

    fn spinner(ui: &mut egui::Ui) {
        ui.spinner();
    }

    #[test]
    fn a_spinner_draws_one_frame_per_refresh() {
        let frames = frames_per_second(true, spinner);
        assert!((59..=61).contains(&frames), "{frames} frames at 60 Hz");

        // The simulation does not limit anything by itself.
        let unpaced = frames_per_second(false, spinner);
        assert!(1000 < unpaced, "{unpaced} frames without a pacer");
    }

    #[test]
    fn an_animation_draws_one_frame_per_refresh_and_then_stops() {
        // Half a second, so that it ends within the simulated one.
        let mut visible = true;
        let fade = |ui: &mut egui::Ui| {
            ui.animate_bool_with_time(egui::Id::unique("fade"), visible, 0.5);
            visible = false; // the first frame shows it, the second one starts to fade it out
        };
        let frames = frames_per_second(true, fade);
        assert!((20..=40).contains(&frames), "{frames} frames at 60 Hz");
    }

    #[test]
    fn a_frame_with_new_input_does_not_wait() {
        let mut pacer = FramePacer::default();
        let t0 = Instant::now();
        let soon = t0 + Duration::from_millis(1);
        pacer.on_frame_start(t0, Some(INTERVAL));
        assert!(pacer.wait_until(soon).is_some());

        pacer.on_input();
        assert_eq!(pacer.wait_until(soon), None);

        // The frame for the input is a frame like any other: an animation waits for its end.
        pacer.on_frame_start(soon, Some(INTERVAL));
        assert_eq!(
            pacer.wait_until(soon),
            Some(soon + Duration::from_secs_f32(INTERVAL))
        );
    }

    #[test]
    fn the_first_frame_after_a_pause_does_not_wait() {
        let mut pacer = FramePacer::default();
        let t0 = Instant::now();
        assert_eq!(pacer.wait_until(t0), None);

        pacer.on_frame_start(t0, Some(INTERVAL));
        let later = t0 + Duration::from_millis(500);
        assert_eq!(pacer.wait_until(later), None);

        // A new series of slots starts with this frame.
        pacer.on_frame_start(later, Some(INTERVAL));
        assert_eq!(
            pacer.wait_until(later),
            Some(later + Duration::from_secs_f32(INTERVAL))
        );
    }

    #[test]
    fn implausible_intervals_pace_nothing() {
        let t0 = Instant::now();
        for interval in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f32::NAN),
            Some(f32::INFINITY),
            Some(5.0),
        ] {
            let mut pacer = FramePacer::default();
            pacer.on_frame_start(t0, interval);
            assert_eq!(pacer.wait_until(t0), None, "{interval:?}");
        }
    }
}
