//! Manual frame-cost measurement over the REAL app, without a window.
//!
//! Ignored by default because it measures instead of asserting. Run it optimized:
//!
//! ```text
//! cargo test -p tm-app --release frame_cost -- --ignored --nocapture --test-threads=1
//! ```
//!
//! It drives `TaskManApp` with a busy machine's worth of processes and prints, per page
//! and gesture, the median and the 95th percentile of the UI pass and of the CPU
//! renderer's paint, the allocations of the pass, and the share of tiles repainted.
//! `settle` lines count the frames a gesture keeps repainting afterwards, which is what
//! an animation costs. `TASKMAN_FRAME_COST=<substring>` limits the run to some pages.

use super::*;
use eframe::App as _;
use eframe::egui::{self, Modifiers, Pos2, Rect};
use std::time::{Duration, Instant};
use tm_core::model::{ProcCategory, ProcessEntry, Snapshot, WindowEntry};

use egui_software::{Painter, ShapeContext, Target};

const PPP: f32 = 1.5;
const HZ: f64 = 144.0;

/// A machine with a few hundred processes: browsers with many children, services,
/// and a handful of windowed apps. Deterministic, so two builds measure the same work.
fn busy_snapshot(tick: u32) -> Snapshot {
    let mut snapshot = tm_core::mock::snapshot(tick);
    snapshot.processes.clear();
    let mut push = |pid: u32, ppid: u32, name: &str, display: &str, category: ProcCategory| {
        let mut p = ProcessEntry::new(pid, name);
        // Not every value moves every second, exactly like on a real machine.
        let busy = pid.is_multiple_of(7);
        let wobble = if busy { tick } else { 0 };
        let mix = pid.wrapping_mul(2_654_435_761).wrapping_add(wobble * 7919);
        p.display = display.to_owned();
        p.ppid = Some(ppid);
        p.category = category;
        p.company = Some("Example Corporation".into());
        p.description = Some(display.to_owned());
        p.user = Some(
            if category == ProcCategory::App {
                "alice"
            } else {
                "SYSTEM"
            }
            .into(),
        );
        p.session_id = Some(u32::from(category != ProcCategory::System));
        p.cpu_pct = Some(if busy { (mix % 90) as f32 / 10.0 } else { 0.0 });
        p.mem_bytes = 4_000_000 + u64::from(mix % 400_000_000);
        p.private_working_set_bytes = Some(p.mem_bytes);
        p.working_set_bytes = Some(p.mem_bytes + 30_000_000);
        p.commit_bytes = Some(p.mem_bytes + 50_000_000);
        p.disk_read_bps = f64::from(mix % 3) * 40_000.0;
        p.disk_active_pct = Some((mix % 5) as f32 / 10.0);
        p.net_recv_bps = Some(f64::from(mix % 11) * 900.0);
        p.net_sent_bps = Some(f64::from(mix % 5) * 300.0);
        p.gpu_util_pct = Some((mix % 4) as f32);
        p.handles = Some(100 + mix % 4000);
        p.threads = Some(4 + mix % 90);
        p.start_epoch_s = Some(1_700_000_000 + i64::from(pid));
        p.cpu_time_s = Some(f64::from(pid) * 0.7 + f64::from(wobble));
        p.exe_path = Some(format!("C:\\Program Files\\{display}\\{name}").into());
        p.command_line = Some(format!(
            "\"C:\\Program Files\\{display}\\{name}\" --type=worker --id={pid} --field-trial"
        ));
        p.elevated = Some(category == ProcCategory::System);
        if category == ProcCategory::App && ppid == 900 {
            p.has_window = true;
            p.app_root = true;
            p.windows = vec![WindowEntry {
                handle: u64::from(pid),
                title: format!("{display} - Document {pid}"),
            }];
        }
        snapshot.processes.push(p);
    };
    push(4, 0, "System", "System", ProcCategory::System);
    push(
        900,
        4,
        "explorer.exe",
        "Windows Explorer",
        ProcCategory::App,
    );
    for app in 0..12 {
        let root = 1_000 + app * 100;
        let name = format!("app{app}.exe");
        let display = format!("Application {app}");
        push(root, 900, &name, &display, ProcCategory::App);
        for child in 1..12 {
            push(root + child, root, &name, &display, ProcCategory::App);
        }
    }
    for n in 0..60 {
        let name = format!("helper{n}.exe");
        let display = format!("Background Helper {n}");
        push(
            4_000 + n * 3,
            900,
            &name,
            &display,
            ProcCategory::Background,
        );
    }
    for n in 0..110 {
        let mut display = format!("Service Host: Component {n}");
        if n % 3 == 0 {
            display.push_str(" (Local System, Network Restricted)");
        }
        push(
            6_000 + n * 2,
            4,
            "svchost.exe",
            &display,
            ProcCategory::System,
        );
    }
    snapshot
}

struct BusyCollector(u32);

impl tm_core::engine::SystemCollector for BusyCollector {
    fn sample(&mut self, _now: Instant) -> tm_core::error::Result<Snapshot> {
        self.0 += 1;
        Ok(busy_snapshot(self.0))
    }
    fn backend_name(&self) -> &'static str {
        "busy-mock"
    }
}

/// What one frame cost.
#[derive(Clone, Copy, Default)]
struct Cost {
    pass: Duration,
    paint: Duration,
    allocations: u64,
    dirty: f32,
    repaint_after: Duration,
}

struct Bench {
    ctx: egui::Context,
    app: TaskManApp,
    frame: eframe::Frame,
    time: f64,
    size: egui::Vec2,
    painter: Painter,
    buf: Vec<u32>,
    shapes: Vec<egui::epaint::ClippedShape>,
}

impl Bench {
    fn new(tab: Tab) -> Self {
        tm_core::settings::set_default_path_override_for_tests(Some(
            std::env::temp_dir().join(format!("tm-frame-cost-{}", std::process::id())),
        ));
        let ctx = egui::Context::default();
        let settings = Settings {
            save_config: false,
            language: tm_core::i18n::LangChoice::En,
            theme: tm_core::settings::ThemeMode::Dark,
            ..Settings::default()
        };
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = TaskManApp::new(&cc, true, settings, Some(tab.key().to_string()));
        app.actions = Arc::new(super::keyboard_tests::FullActions);
        app.startup_work.clear();
        app.engine_started = true;
        app.engine = tm_core::engine::spawn(Box::new(BusyCollector(0)), Duration::from_secs(3600))
            .expect("engine")
            .0;
        app.engine.sample_now().expect("first sample");
        app.poll_engine(&ctx);
        let mut bench = Self {
            ctx,
            app,
            frame: eframe::Frame::_new_kittest(),
            time: 0.0,
            size: egui::vec2(1494.0, 1120.0),
            painter: Painter::new(),
            buf: Vec::new(),
            shapes: Vec::new(),
        };
        // A minute of history, so that the graphs draw what they draw in real use.
        for _ in 0..60 {
            bench.tick();
        }
        for _ in 0..30 {
            bench.step(Vec::new());
            std::thread::sleep(Duration::from_millis(2));
        }
        bench
    }

    fn tick(&mut self) {
        // The history drops a sample whose timestamp did not move.
        std::thread::sleep(Duration::from_millis(2));
        self.app.engine.sample_now().expect("sample");
        self.app.poll_engine(&self.ctx);
    }

    fn step(&mut self, events: Vec<egui::Event>) -> Cost {
        self.time += 1.0 / HZ;
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(PPP),
                ..Default::default()
            },
        );
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            viewports,
            time: Some(self.time),
            predicted_dt: (1.0 / HZ) as f32,
            focused: true,
            events,
            ..Default::default()
        };
        let allocations = crate::alloc_count::current_thread();
        let started = Instant::now();
        let mut output = {
            let (app, frame, ctx) = (&mut self.app, &mut self.frame, &self.ctx);
            ctx.run_ui(raw, |ui| app.ui(ui, frame))
        };
        let pass = started.elapsed();
        let allocations = crate::alloc_count::current_thread() - allocations;

        let w = (self.size.x * PPP).round() as u32;
        let h = (self.size.y * PPP).round() as u32;
        let resized = self.buf.len() != (w * h) as usize;
        if resized {
            self.buf = vec![0; (w * h) as usize];
        }
        let shape_ctx = ShapeContext {
            pixels_per_point: output.pixels_per_point,
            options: self.ctx.tessellation_options(|o| *o),
            font_tex_size: self.ctx.fonts(|f| f.font_image_resolution()),
            prepared_discs: self.ctx.fonts(|f| f.texture_atlas().prepared_discs()),
        };
        let text_options = self.ctx.fonts(|f| *f.options());
        self.shapes = output.shapes.clone();
        let started = Instant::now();
        for (id, deltas) in &output.textures_delta.set {
            for delta in deltas {
                self.painter.set_texture(*id, delta);
            }
        }
        self.painter.set_text_options(&text_options);
        let damage = {
            let mut target = Target::new(&mut self.buf, w, h).expect("target");
            self.painter.paint_shapes_damaged_aged(
                &mut target,
                &shape_ctx,
                std::mem::take(&mut output.shapes),
                egui::Color32::from_rgb(12, 12, 12),
                resized,
                1,
            )
        };
        let paint = started.elapsed();
        for id in &output.textures_delta.free {
            self.painter.free_texture(*id);
        }
        output.textures_delta.clear();
        let repaint_after = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        Cost {
            pass,
            paint,
            allocations,
            dirty: damage.dirty_tiles as f32 / damage.total_tiles.max(1) as f32,
            repaint_after,
        }
    }

    /// Frames until nothing asks for another one within half a second, like the event
    /// loop would run them, and what they cost together.
    fn settle(&mut self) -> (usize, Duration, f64) {
        let start = self.time;
        let mut spent = Duration::ZERO;
        for frame in 0..400 {
            let cost = self.step(Vec::new());
            spent += cost.pass + cost.paint;
            if cost.repaint_after > Duration::from_millis(400) {
                return (frame + 1, spent, self.time - start);
            }
            self.time += cost.repaint_after.as_secs_f64();
        }
        (400, spent, self.time - start)
    }

    fn find_text(&self, label: &str) -> Option<Pos2> {
        self.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(t) if t.galley.job.text == label => {
                Some(t.pos + egui::vec2(4.0, 4.0))
            }
            _ => None,
        })
    }

    fn click(&mut self, pos: Pos2, button: egui::PointerButton) -> Cost {
        let mut last = Cost::default();
        self.step(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            last = self.step(vec![egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::default(),
            }]);
        }
        last
    }
}

fn percentile(values: &mut [f64], p: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * p).round() as usize]
}

fn report(page: &str, what: &str, costs: &[Cost]) {
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let mut pass: Vec<f64> = costs.iter().map(|c| ms(c.pass)).collect();
    let mut paint: Vec<f64> = costs.iter().map(|c| ms(c.paint)).collect();
    let mut allocs: Vec<f64> = costs.iter().map(|c| c.allocations as f64).collect();
    let dirty = costs.iter().map(|c| c.dirty).sum::<f32>() / costs.len() as f32;
    println!(
        "{page:<12} {what:<10} pass {:>6.2} /{:>6.2} ms   paint {:>6.2} /{:>6.2} ms   allocs {:>7.0}   dirty {:>5.1} %",
        percentile(&mut pass, 0.5),
        percentile(&mut pass, 0.95),
        percentile(&mut paint, 0.5),
        percentile(&mut paint, 0.95),
        percentile(&mut allocs, 0.5),
        dirty * 100.0,
    );
}

fn measure(page: &str, what: &str, n: usize, mut frame: impl FnMut(usize) -> Cost) {
    let costs: Vec<Cost> = (0..n).map(&mut frame).collect();
    report(page, what, &costs);
}

#[test]
#[ignore = "measures; run it optimized and by hand"]
fn frame_cost_per_page_and_gesture() {
    let only = std::env::var("TASKMAN_FRAME_COST").unwrap_or_default();
    for tab in Tab::ALL {
        let page = tab.key();
        if !page.contains(&only) {
            continue;
        }
        let mut b = Bench::new(tab);
        let center = Pos2::new(800.0, 600.0);
        b.step(vec![egui::Event::PointerMoved(center)]);
        b.settle();
        measure(page, "idle", 60, |_| b.step(Vec::new()));
        measure(page, "hover", 120, |i| {
            let y = 200.0 + (i as f32 * 13.0) % 800.0;
            b.step(vec![egui::Event::PointerMoved(Pos2::new(800.0, y))])
        });
        measure(page, "scroll", 120, |i| {
            let dy = if i < 60 { -40.0 } else { 40.0 };
            b.step(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, dy),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: Modifiers::default(),
            }])
        });
        b.settle();
        measure(page, "tick", 40, |_| {
            // The poll runs inside the pass in the app; count it as such.
            std::thread::sleep(Duration::from_millis(2));
            b.app.engine.sample_now().expect("sample");
            let started = Instant::now();
            let ctx = b.ctx.clone();
            b.app.poll_engine(&ctx);
            let poll = started.elapsed();
            let mut cost = b.step(Vec::new());
            cost.pass += poll;
            cost
        });
        let size = b.size;
        measure(page, "resize", 60, |i| {
            let d = (i % 30) as f32 * 7.0;
            b.size = size - egui::vec2(d, d);
            b.step(Vec::new())
        });
        b.size = size;
        b.settle();
        let other = if tab == Tab::Performance {
            Tab::Services
        } else {
            Tab::Performance
        };
        measure(page, "switch", 20, |_| {
            b.app.tab = other;
            b.settle();
            b.app.tab = tab;
            b.step(Vec::new())
        });
        let (frames, spent, secs) = b.settle();
        println!("{page:<12} switch settles in {frames} frames, {secs:.3} s, {spent:?}");
        if matches!(tab, Tab::Processes | Tab::Details) {
            b.click(center, egui::PointerButton::Secondary);
            let (frames, spent, secs) = b.settle();
            println!("{page:<12} context menu settles in {frames} frames, {secs:.3} s, {spent:?}");
            measure(page, "menu open", 30, |_| b.step(Vec::new()));
            b.click(Pos2::new(1200.0, 1000.0), egui::PointerButton::Primary);
            b.settle();
            if let Some(pos) = b.find_text("CPU") {
                b.click(pos, egui::PointerButton::Primary);
                let (frames, spent, secs) = b.settle();
                println!(
                    "{page:<12} sort click settles in {frames} frames, {secs:.3} s, {spent:?}"
                );
            }
            b.app.show_settings = true;
            let first = b.step(Vec::new());
            let (frames, spent, secs) = b.settle();
            println!(
                "{page:<12} settings: first pass {:?}, settles in {frames} frames, {secs:.3} s, {spent:?}",
                first.pass
            );
            measure(page, "settings", 30, |_| b.step(Vec::new()));
        }
    }
}
