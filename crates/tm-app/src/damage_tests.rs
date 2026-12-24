//! Headless damage-tracking consistency gate over the REAL app.
//!
//! The CPU renderer repaints only the 64x64 tiles whose shape hash changed
//! (`egui_software::damage`) and presents only those rects. That is sound only
//! while a damaged repaint produces exactly the pixels a full repaint would:
//! any input that changes pixels but leaves a tile's hash untouched stays
//! stale until some unrelated change dirties the tile again -- the "missing
//! window areas that recover on hover" class of bug.
//!
//! This test drives the real `TaskManApp` frame by frame (wheel scrolling,
//! sort clicks, a hover sweep over the whole window, page switches, selection)
//! and after EVERY frame compares the incrementally painted buffer against a
//! from-scratch full repaint of the same shapes, bit for bit. It mirrors what
//! eframe's software backend does with a frame (`software_integration.rs`):
//! texture deltas applied before painting and freed after, text options and
//! the shape context taken from the live context, and the Windows DIB's
//! buffer age of 1 after the first presented frame.

use super::*;
use eframe::App as _;
use eframe::egui::{self, Modifiers, Pos2, Rect};
use std::time::{Duration, Instant};

use egui_software::{Painter, ShapeContext, Target};

const W: u32 = 1400;
const H: u32 = 900;

/// One app frame plus the two painters that must agree on its pixels.
struct Rig {
    ctx: egui::Context,
    app: TaskManApp,
    frame: eframe::Frame,
    time: f64,
    frame_nr: usize,
    ppp: f32,
    /// The incremental painter, painting into `buf` the way the Windows DIB
    /// path does: a full repaint on the first frame, age 1 after that.
    painter: Painter,
    /// Paints every frame from scratch; its output is the reference.
    reference: Painter,
    buf: Vec<u32>,
    /// Shapes of the previous frame, for locating widgets to click.
    last_shapes: Vec<egui::epaint::ClippedShape>,
    /// Self-validation: frames whose pixels actually changed, and shapes seen.
    changed_frames: usize,
    total_shapes: usize,
    prev_buf: Vec<u32>,
    /// Seconds between two frames.
    dt: f64,
    /// How many tiles the last frame repainted.
    dirty_tiles: usize,
}

impl Rig {
    fn new(tab: Tab) -> Self {
        Self::with_ppp(tab, 1.0)
    }

    fn with_ppp(tab: Tab, ppp: f32) -> Self {
        tm_core::settings::set_default_path_override_for_tests(Some(
            std::env::temp_dir().join(format!("tm-damage-tests-{}", std::process::id())),
        ));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let settings = Settings {
            save_config: false,
            language: tm_core::i18n::LangChoice::En,
            ..Settings::default()
        };
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = TaskManApp::new(&cc, true, settings, Some(tab.key().to_string()));
        app.actions = Arc::new(super::keyboard_tests::FullActions);
        // The deferred startup tasks attach the log file; only sampling is
        // wanted here.
        app.startup_work.clear();
        app.engine_started = true;
        app.engine.start();
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.engine.latest().is_none() {
            assert!(Instant::now() < deadline, "no mock snapshot");
            std::thread::yield_now();
        }
        app.engine.pause();
        app.poll_engine(&ctx);
        Self {
            ctx,
            app,
            frame: eframe::Frame::_new_kittest(),
            time: 0.0,
            frame_nr: 0,
            ppp,
            painter: Painter::new(),
            reference: Painter::new(),
            buf: vec![0u32; (W * H) as usize],
            last_shapes: Vec::new(),
            changed_frames: 0,
            total_shapes: 0,
            prev_buf: vec![0u32; (W * H) as usize],
            dt: 1.0,
            dirty_tiles: 0,
        }
    }

    fn shape_ctx(&self, ppp: f32) -> ShapeContext {
        ShapeContext {
            pixels_per_point: ppp,
            options: self.ctx.tessellation_options(|o| *o),
            font_tex_size: self.ctx.fonts(|f| f.font_image_resolution()),
            prepared_discs: self.ctx.fonts(|f| f.texture_atlas().prepared_discs()),
        }
    }

    /// Run one app frame and paint it twice: incrementally into the persistent
    /// buffer and from scratch into a fresh one. The two must be bit-identical
    /// after every frame.
    fn step(&mut self, events: Vec<egui::Event>) {
        self.time += self.dt;
        self.frame_nr += 1;
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(self.ppp),
                ..Default::default()
            },
        );
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(W as f32, H as f32),
            )),
            viewports,
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        };
        let mut output = {
            let app = &mut self.app;
            let frame = &mut self.frame;
            let ctx = &self.ctx;
            ctx.run_ui(raw, |ui| app.ui(ui, frame))
        };

        let ppp = output.pixels_per_point;
        let tw = (W as f32 * ppp).round() as u32;
        let th = (H as f32 * ppp).round() as u32;
        let shape_ctx = self.shape_ctx(ppp);
        let text_options = self.ctx.fonts(|f| *f.options());
        let clear = {
            let visuals = self.ctx.style_of(self.ctx.theme());
            let c = self.app.clear_color(&visuals.visuals);
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            egui::Color32::from_rgb(byte(c[0]), byte(c[1]), byte(c[2]))
        };

        let mut force_full = self.frame_nr == 1;
        if self.buf.len() != (tw * th) as usize {
            self.buf = vec![0u32; (tw * th) as usize];
            force_full = true;
        }

        for (id, deltas) in &output.textures_delta.set {
            for delta in deltas {
                self.painter.set_texture(*id, delta);
                self.reference.set_texture(*id, delta);
            }
        }
        self.painter.set_text_options(&text_options);
        self.reference.set_text_options(&text_options);

        let shapes = std::mem::take(&mut output.shapes);
        {
            let mut target = Target::new(&mut self.buf, tw, th).expect("target");
            let damage = self.painter.paint_shapes_damaged_aged(
                &mut target,
                &shape_ctx,
                shapes.clone(),
                clear,
                force_full,
                1,
            );
            self.dirty_tiles = damage.dirty_tiles;
        }
        let mut reference_buf = vec![0u32; (tw * th) as usize];
        {
            let mut target = Target::new(&mut reference_buf, tw, th).expect("target");
            Painter::clear(&mut target, clear);
            self.reference
                .paint_shapes(&mut target, &shape_ctx, shapes.clone());
        }
        for id in &output.textures_delta.free {
            self.painter.free_texture(*id);
            self.reference.free_texture(*id);
        }
        // Mark the deltas handled, like eframe does after applying them;
        // the fork's TexturesDelta panics on drop otherwise.
        output.textures_delta.clear();
        self.last_shapes = shapes;
        self.total_shapes += self.last_shapes.len();

        if self.buf != reference_buf {
            dump_mismatch(self.frame_nr, tw, th, &self.buf, &reference_buf);
            panic!(
                "frame {}: the damaged repaint diverged from a full repaint of the same shapes",
                self.frame_nr
            );
        }
        if self.frame_nr > 1 && self.buf != self.prev_buf {
            self.changed_frames += 1;
        }
        self.prev_buf.clone_from(&self.buf);
    }

    /// The position of a text shape reading exactly `label` in the previous
    /// frame, so a click can land on the widget that drew it.
    fn find_text(&self, label: &str) -> Option<Pos2> {
        self.last_shapes.iter().find_map(|clipped| {
            if let egui::Shape::Text(t) = &clipped.shape
                && t.galley.job.text == label
            {
                Some(t.pos + egui::vec2(4.0, 4.0))
            } else {
                None
            }
        })
    }
}

fn wheel(dy: f32) -> egui::Event {
    egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, dy),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::default(),
    }
}

fn click(rig: &mut Rig, pos: Pos2) {
    rig.step(vec![egui::Event::PointerMoved(pos)]);
    rig.step(vec![egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::default(),
    }]);
    rig.step(vec![egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::default(),
    }]);
}

fn write_png(path: &std::path::Path, w: u32, h: u32, buf: &[u32]) {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).expect("create snapshot directory");
    }
    let mut rgba = Vec::with_capacity(buf.len() * 4);
    for &px in buf {
        rgba.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, px as u8, 0xff]);
    }
    let file = std::fs::File::create(path).expect("create snapshot png");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .expect("png header")
        .write_image_data(&rgba)
        .expect("png data");
    eprintln!("wrote {}", path.display());
}

/// Dump both frames and the divergence statistics when the two painters
/// disagree, so the failing frame can be inspected offline.
fn dump_mismatch(frame_nr: usize, w: u32, h: u32, damaged: &[u32], reference: &[u32]) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/damage-repro");
    write_png(
        &dir.join(format!("frame-{frame_nr}-damaged.png")),
        w,
        h,
        damaged,
    );
    write_png(
        &dir.join(format!("frame-{frame_nr}-reference.png")),
        w,
        h,
        reference,
    );
    let mut count = 0usize;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if damaged[i] != reference[i] {
                count += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    eprintln!(
        "frame {frame_nr}: {count} of {} pixels differ, bbox x={min_x}..={max_x} y={min_y}..={max_y}",
        (w * h) as usize
    );
    let mut shown = 0;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if damaged[i] != reference[i] && shown < 12 {
                eprintln!(
                    "  ({x},{y}): damaged={:08x} reference={:08x}",
                    damaged[i], reference[i]
                );
                shown += 1;
            }
        }
    }
}

/// The input script: wheel scrolling, a hover sweep over the whole window
/// (title strip and sidebar included -- hover damage is what recovered the
/// missing areas in the field report), row and column-header clicks, page
/// switches.
fn drive(rig: &mut Rig) {
    for _ in 0..3 {
        rig.step(Vec::new());
    }

    // Wheel scrolling over the table, down and back up.
    rig.step(vec![egui::Event::PointerMoved(Pos2::new(700.0, 500.0))]);
    for _ in 0..6 {
        rig.step(vec![wheel(-240.0)]);
    }
    for _ in 0..6 {
        rig.step(vec![wheel(240.0)]);
    }

    // A hover sweep over the whole window, title strip and sidebar included.
    let mut y = 8.0;
    while y < H as f32 {
        let mut x = 8.0;
        while x < W as f32 {
            rig.step(vec![egui::Event::PointerMoved(Pos2::new(x, y))]);
            x += 346.0;
        }
        y += 223.0;
    }

    // A row click (selection change), then column-header clicks (sort changes).
    click(rig, Pos2::new(600.0, 400.0));
    for label in ["Name", "CPU", "Memory"] {
        if let Some(pos) = rig.find_text(label) {
            click(rig, pos);
        }
    }

    // Page switches and back, then more scrolling on the returned page.
    for tab in [Tab::Performance, Tab::Drivers, Tab::Processes] {
        rig.app.tab = tab;
        for _ in 0..3 {
            rig.step(Vec::new());
        }
    }
    rig.step(vec![egui::Event::PointerMoved(Pos2::new(700.0, 500.0))]);
    for _ in 0..6 {
        rig.step(vec![wheel(-240.0)]);
    }
}

/// The run must have done real work: a vacuous pass (an empty page, input
/// that never reached the table) would prove nothing.
fn assert_exercised(rig: &Rig) {
    assert!(
        rig.total_shapes > 2_000,
        "only {} shapes over {} frames; the page never rendered",
        rig.total_shapes,
        rig.frame_nr
    );
    assert!(
        rig.changed_frames >= 10,
        "only {} of {} frames changed pixels; the input never reached the UI",
        rig.changed_frames,
        rig.frame_nr
    );
}

#[test]
fn damaged_repaint_matches_a_full_repaint_through_scroll_sort_hover_and_pages() {
    let mut rig = Rig::new(Tab::Processes);
    drive(&mut rig);
    assert_exercised(&rig);
}

/// The field report came from a 150 % display (ppp 1.5, sub-pixel text), where
/// point-to-pixel rounding lands on half pixels — exactly where bounds computed
/// for the damage hash could diverge from the clip the paint loop uses. It
/// does not: this passes too, which is what cleared the painter and pointed
/// the investigation at the present path (see `llm-wiki/log/recent.md`).
#[test]
fn damaged_repaint_matches_a_full_repaint_at_150_percent_scaling() {
    let mut rig = Rig::with_ppp(Tab::Processes, 1.5);
    drive(&mut rig);
    assert_exercised(&rig);
}

/// Dialogs and menus are there at once: no fade that repaints the window at the display
/// rate, and no page behind a dialog that is repainted along with it.
#[test]
fn an_open_dialog_or_menu_leaves_a_static_frame_alone() {
    let mut rig = Rig::new(Tab::Processes);
    for _ in 0..3 {
        rig.step(Vec::new());
    }
    rig.dt = 1.0 / 144.0;
    // A frame or two may lay the new area out unseen, to learn its size.
    let settle = |rig: &mut Rig, what: &str| {
        for _ in 0..2 {
            rig.step(Vec::new());
        }
        let shown = rig.buf.clone();
        for frame in 0..20 {
            rig.step(Vec::new());
            assert!(rig.buf == shown, "{what} moved in frame {frame}");
        }
        rig.dirty_tiles
    };

    let pos = rig.find_text("mockapp.exe").expect("a process row");
    rig.step(vec![egui::Event::PointerMoved(pos)]);
    let before = rig.buf.clone();
    for pressed in [true, false] {
        rig.step(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::default(),
        }]);
    }
    let repainted = settle(&mut rig, "context menu");
    assert!(repainted < 10, "{repainted} tiles for an open menu");
    assert!(before != rig.buf, "no context menu opened");
    assert!(rig.find_text("Go to details").is_some());
    rig.step(vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::default(),
    }]);

    rig.app.show_settings = true;
    rig.step(Vec::new());
    let repainted = settle(&mut rig, "settings");
    assert_eq!(repainted, 0, "tiles behind the dialog");
}
