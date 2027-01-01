//! CLEARCPU (#14, #17): how a notch of the mouse wheel is spread over frames.

use core::time::Duration;
use std::sync::Arc;

use egui::{Context, Event, Modifiers, MouseWheelUnit, RawInput, TouchPhase, Vec2, mutex::Mutex};

const REFRESH: f32 = 1.0 / 240.0;

fn wheel(phase: TouchPhase, lines: f32, modifiers: Modifiers) -> Event {
    Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: egui::vec2(0.0, lines),
        phase,
        source: egui::MouseWheelSource::Unknown,
        modifiers,
    }
}

/// Runs a frame and returns how much it scrolls and zooms.
fn frame(ctx: &Context, time: f64, events: Vec<Event>) -> (Vec2, f32) {
    let input = RawInput {
        time: Some(time),
        predicted_dt: REFRESH,
        events,
        ..Default::default()
    };
    let mut result = Default::default();
    ctx.run_ui(input, |ui| {
        result = ui.input(|input| (input.smooth_scroll_delta(), input.zoom_delta()));
    })
    .drop_without_applying_deltas();
    result
}

#[test]
fn a_notch_gets_one_frame_per_refresh_until_it_is_delivered() {
    let ctx = Context::default();
    let mut time = 0.0;
    for _ in 0..3 {
        time += 1.0;
        frame(&ctx, time, vec![]);
    }
    let delays = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&delays);
    ctx.set_request_repaint_callback(move |info| captured.lock().push(info.delay));

    let mut scrolled = frame(
        &ctx,
        time,
        vec![wheel(TouchPhase::Move, 1.0, Modifiers::NONE)],
    )
    .0;
    let mut frames = 1;
    loop {
        let delay = delays.lock().pop();
        let Some(delay) = delay else {
            break;
        };
        assert_eq!(delay, Duration::from_secs_f32(REFRESH));
        time += f64::from(REFRESH);
        scrolled += frame(&ctx, time, vec![]).0;
        frames += 1;
        assert!(frames < 100, "never ends");
    }

    let expected = ctx.options(|options| options.input_options.line_scroll_speed);
    assert!((scrolled.y - expected).abs() < 0.01, "{scrolled:?}");
    assert!(3 < frames, "the notch was not smoothed");
}

#[test]
fn a_gesture_within_one_frame_keeps_its_movement() {
    for modifiers in [Modifiers::NONE, Modifiers::COMMAND] {
        let ctx = Context::default();
        let (scroll, zoom) = frame(
            &ctx,
            1.0,
            vec![
                wheel(TouchPhase::Start, 0.0, modifiers),
                wheel(TouchPhase::Move, 1.0, modifiers),
                wheel(TouchPhase::End, 0.0, modifiers),
            ],
        );
        if modifiers.is_none() {
            assert!(0.0 < scroll.y);
            assert_eq!(zoom, 1.0);
        } else {
            assert_eq!(scroll, Vec2::ZERO);
            assert!(1.0 < zoom);
        }

        // It is over.
        assert_eq!(frame(&ctx, 1.1, vec![]), (Vec2::ZERO, 1.0));
        assert!(!ctx.input(|input| input.is_scrolling()));
    }
}
