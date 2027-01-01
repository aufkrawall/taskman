//! CLEARCPU (#21): the OpenGL shader's grayscale text against the CPU renderer.
//!
//! Ignored by default, because it needs an OpenGL driver:
//!
//! ```text
//! CLEARCPU_RUN_GPU_TESTS=1 cargo test -p egui_glow --features winit --test grayscale_text -- --ignored --nocapture
//! ```
//!
//! There is no case for LCD text: it needs dual-source blending, which `egui_glow` does not use.

#![expect(clippy::print_stderr)] // The measured differences are the point of a manual run.
#![expect(unsafe_code, clippy::undocumented_unsafe_blocks)] // Plain OpenGL calls.

use std::sync::Arc;

use egui::{
    Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Theme, Vec2,
    epaint::{FontColorTransferFunction, TextShape, text::TextOptions},
};
use egui_glow::{Painter, ShaderVersion};
use glow::HasContext as _;

/// Text colours on a background, and the correction to apply.
#[derive(Clone, Copy)]
struct Case {
    label: &'static str,
    bg: Color32,
    fg: Color32,
    dim: Color32,
    gamma: f32,
    contrast: f32,
}

const SIZE: Vec2 = Vec2::new(260.0, 96.0);

/// Rows from here on are italic, in points.
const ITALIC_TOP: f32 = 52.0;

fn cases() -> [Case; 6] {
    let case = |label, bg, fg, dim, gamma, contrast| Case {
        label,
        bg,
        fg,
        dim,
        gamma,
        contrast,
    };
    let gray = Color32::from_gray;
    [
        case("dark", gray(0x19), Color32::WHITE, gray(0x9d), 1.8, 1.0),
        case(
            "dark, accent",
            gray(0x2b),
            Color32::from_rgb(0x4c, 0xc2, 0xff),
            gray(0x9d),
            1.8,
            1.0,
        ),
        case(
            "dark, translucent",
            gray(0x21),
            Color32::from_white_alpha(128),
            Color32::from_black_alpha(128),
            1.8,
            1.0,
        ),
        case(
            "dark, plain",
            gray(0x19),
            Color32::WHITE,
            gray(0x9d),
            1.0,
            0.0,
        ),
        case("light", gray(0xf3), gray(0x1a), gray(0x5f), 1.8, 1.0),
        case(
            "light, toast",
            gray(0x21),
            Color32::WHITE,
            gray(0xc8),
            1.8,
            1.0,
        ),
    ]
}

/// What both renderers get to draw.
struct Scene {
    ctx: egui::Context,
    shapes: Vec<egui::epaint::ClippedShape>,
    textures: Vec<(egui::TextureId, egui::epaint::ImageDelta)>,
    options: TextOptions,
    pixels_per_point: f32,
    size: [u32; 2],
}

fn scene(case: Case, pixels_per_point: f32, font: Option<&[u8]>) -> Scene {
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(pixels_per_point);
    ctx.set_theme(Theme::Dark);
    ctx.style_mut_of(Theme::Dark, |style| {
        let options = &mut style.visuals.text_options;
        options.text_gamma = case.gamma;
        options.text_contrast = case.contrast;
        options.text_grayscale_contrast = case.contrast;
        options.color_transfer_function = FontColorTransferFunction::AtBlend;
    });
    if let Some(bytes) = font {
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert(
            "system-ui".to_owned(),
            Arc::new(FontData::from_owned(bytes.to_vec())),
        );
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "system-ui".to_owned());
        ctx.set_fonts(fonts);
    }

    let mut textures = Vec::new();
    let mut shapes = Vec::new();
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, SIZE)),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let painter = ui.painter();
            painter.rect_filled(ui.ctx().content_rect(), 0.0, case.bg);
            for (y, text, color, italics) in [
                (10.0, "Hamburgefonstiv 18.4%", case.fg, false),
                (34.0, "Secondary 2410 MB", case.dim, false),
                (58.0, "Italic fallback 42%", case.fg, true),
            ] {
                let mut job = egui::text::LayoutJob::default();
                let format = egui::TextFormat {
                    font_id: FontId::proportional(13.0),
                    color,
                    italics,
                    ..Default::default()
                };
                job.append(text, 0.0, format);
                let galley = painter.layout_job(job);
                painter.add(TextShape::new(Pos2::new(10.0, y), galley, color));
            }
        });
        #[expect(clippy::iter_over_hash_type)] // Only the order per texture matters.
        for (id, deltas) in output.textures_delta.set.drain() {
            textures.extend(deltas.into_iter().map(|delta| (id, delta)));
        }
        output.textures_delta.clear();
        shapes = output.shapes;
    }

    let options = ctx.fonts(|fonts| *fonts.options());
    let size = SIZE * pixels_per_point;
    Scene {
        ctx,
        shapes,
        textures,
        options,
        pixels_per_point,
        size: [size.x.round() as u32, size.y.round() as u32],
    }
}

/// The scene from the CPU renderer, as RGB rows from the top.
fn draw_with_cpu(scene: &Scene) -> Vec<[u8; 3]> {
    let mut painter = egui_software::Painter::new();
    painter.set_text_options(&scene.options);
    for (id, delta) in &scene.textures {
        painter.set_texture(*id, delta);
    }
    let [width, height] = scene.size;
    let mut pixels = vec![0_u32; (width * height) as usize];
    let mut target =
        egui_software::Target::new(&mut pixels, width, height).expect("a target of a valid size");
    let shape_context = egui_software::ShapeContext {
        pixels_per_point: scene.pixels_per_point,
        options: scene.ctx.tessellation_options(|options| *options),
        font_tex_size: scene.ctx.fonts(|fonts| fonts.font_image_resolution()),
        prepared_discs: Vec::new(),
    };
    painter.paint_shapes(&mut target, &shape_context, scene.shapes.clone());
    pixels
        .into_iter()
        .map(|pixel| [(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8])
        .collect()
}

/// The scene from the OpenGL renderer, drawn into a texture and read back.
fn draw_with_gl(gl: &Arc<glow::Context>, painter: &mut Painter, scene: &Scene) -> Vec<[u8; 3]> {
    let [width, height] = scene.size;
    painter.set_text_options(&scene.options);
    for (id, delta) in &scene.textures {
        painter.set_texture(*id, delta);
    }
    let primitives = scene
        .ctx
        .tessellate(scene.shapes.clone(), scene.pixels_per_point);

    let mut rgba = vec![0_u8; (width * height * 4) as usize];
    unsafe {
        let framebuffer = gl.create_framebuffer().expect("a framebuffer");
        let color = gl.create_renderbuffer().expect("a renderbuffer");
        gl.bind_renderbuffer(glow::RENDERBUFFER, Some(color));
        gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width as i32, height as i32);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_renderbuffer(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::RENDERBUFFER,
            Some(color),
        );
        assert_eq!(
            gl.check_framebuffer_status(glow::FRAMEBUFFER),
            glow::FRAMEBUFFER_COMPLETE,
            "the framebuffer is incomplete"
        );

        painter.clear(scene.size, [0.0; 4]);
        painter.paint_primitives(scene.size, scene.pixels_per_point, &primitives);

        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        gl.read_pixels(
            0,
            0,
            width as i32,
            height as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut rgba)),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR, "OpenGL reports an error");
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(framebuffer);
        gl.delete_renderbuffer(color);
    }
    // OpenGL's first row is the lowest one.
    rgba.chunks_exact(width as usize * 4)
        .rev()
        .flat_map(|row| row.chunks_exact(4).map(|p| [p[0], p[1], p[2]]))
        .collect()
}

/// The largest and the mean channel difference, over all channels that are not background.
fn difference(cpu: &[[u8; 3]], gl: &[[u8; 3]], bg: Color32) -> (u8, f64) {
    let (mut max, mut sum, mut count) = (0, 0.0, 0);
    for (cpu, gl) in cpu.iter().zip(gl) {
        for channel in 0..3 {
            let difference = cpu[channel].abs_diff(gl[channel]);
            if cpu[channel] != bg[channel] || gl[channel] != bg[channel] {
                max = max.max(difference);
                sum += f64::from(difference);
                count += 1;
            }
        }
    }
    assert!(count > 500, "only {count} channels have text");
    (max, sum / f64::from(count))
}

/// The operating system's UI font, whose thin strokes are nearly all partial coverage.
fn system_ui_font() -> Option<Vec<u8>> {
    [
        r"C:\Windows\Fonts\SegUIVar.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
    ]
    .iter()
    .find_map(|path| std::fs::read(path).ok())
}

fn compare_all(gl: &Arc<glow::Context>) {
    let version = unsafe { gl.get_parameter_string(glow::VERSION) };
    let device = unsafe { gl.get_parameter_string(glow::RENDERER) };
    eprintln!("OpenGL {version} on {device}");

    let system = system_ui_font();
    let mut failures = Vec::new();
    // `None` is what eframe uses. GLSL 1.20 takes the shader's other interface.
    for shader in [None, Some(ShaderVersion::Gl120)] {
        for dithering in [true, false] {
            let probe = Painter::new(Arc::clone(gl), "", shader, dithering);
            let Ok(mut probe) = probe else {
                assert!(shader.is_some(), "the default shader does not compile");
                eprintln!("NOT CHECKED: this context does not support {shader:?}");
                continue;
            };
            probe.destroy();

            for (font_label, font) in [("bundled", None), ("system", system.as_deref())] {
                if font.is_none() && font_label == "system" {
                    eprintln!("NOT CHECKED: no system font found");
                    continue;
                }
                for pixels_per_point in [1.0, 1.25, 1.5, 2.0] {
                    for case in cases() {
                        let scene = scene(case, pixels_per_point, font);
                        let mut painter = Painter::new(Arc::clone(gl), "", shader, dithering)
                            .expect("it compiled before");
                        let drawn = draw_with_gl(gl, &mut painter, &scene);
                        painter.destroy();
                        let cpu = draw_with_cpu(&scene);

                        let split =
                            (ITALIC_TOP * pixels_per_point) as usize * scene.size[0] as usize;
                        let upright = difference(&cpu[..split], &drawn[..split], case.bg);
                        let italic = difference(&cpu[split..], &drawn[split..], case.bg);
                        let what = format!(
                            "shader {shader:?}, dithering {dithering}, {font_label} font, \
                             {pixels_per_point}x, {}: upright max {} mean {:.3}, italic max {} mean {:.3}",
                            case.label, upright.0, upright.1, italic.0, italic.1
                        );
                        eprintln!("{what}");
                        // The same limits as for wgpu on `Unorm` in egui_kittest's `subpixel_text`.
                        if upright.0 > 4 || upright.1 > 0.6 || italic.0 > 4 || italic.1 > 0.8 {
                            failures.push(what);
                        }
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "OpenGL differs from the CPU renderer:\n{}",
        failures.join("\n")
    );
}

/// Runs the comparison once the event loop can create the hidden window that OpenGL needs.
struct App {
    done: bool,
}

impl winit::application::ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        use glutin::{
            context::NotCurrentGlContext as _,
            display::{GetGlDisplay as _, GlDisplay as _},
        };
        use glutin_winit::GlWindow as _;
        use winit::raw_window_handle::HasWindowHandle as _;

        let window = winit::window::WindowAttributes::default().with_visible(false);
        let (window, config) = glutin_winit::DisplayBuilder::new()
            .with_preference(glutin_winit::ApiPreference::FallbackEgl)
            .with_window_attributes(Some(window))
            .build(
                event_loop,
                glutin::config::ConfigTemplateBuilder::new(),
                |mut configs| configs.next().expect("an OpenGL configuration"),
            )
            .expect("an OpenGL display");
        let window = window.expect("a window");
        let handle = window.window_handle().expect("a window handle").as_raw();
        let display = config.display();
        let surface = window
            .build_surface_attributes(Default::default())
            .expect("surface attributes");
        let context = glutin::context::ContextAttributesBuilder::new().build(Some(handle));
        let (gl, _surface, _context) = unsafe {
            let surface = display
                .create_window_surface(&config, &surface)
                .expect("an OpenGL surface");
            let context = display
                .create_context(&config, &context)
                .expect("an OpenGL context")
                .make_current(&surface)
                .expect("a current OpenGL context");
            let gl =
                glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name));
            (Arc::new(gl), surface, context)
        };
        compare_all(&gl);
        self.done = true;
        event_loop.exit();
    }

    fn window_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _window: winit::window::WindowId,
        _event: winit::event::WindowEvent,
    ) {
    }
}

#[test]
#[ignore = "manual GPU test; set CLEARCPU_RUN_GPU_TESTS=1"]
fn gl_and_cpu_draw_the_same_grayscale_text() {
    assert!(
        std::env::var("CLEARCPU_RUN_GPU_TESTS").is_ok_and(|value| value == "1"),
        "this test is manual: set CLEARCPU_RUN_GPU_TESTS=1 to run it"
    );

    let mut builder = winit::event_loop::EventLoop::builder();
    // Tests do not run on the main thread.
    #[cfg(windows)]
    winit::platform::windows::EventLoopBuilderExtWindows::with_any_thread(&mut builder, true);
    #[cfg(all(target_os = "linux", feature = "x11"))]
    winit::platform::x11::EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
    let event_loop = builder.build().expect("an event loop");
    let mut app = App { done: false };
    event_loop.run_app(&mut app).expect("the event loop to run");
    assert!(app.done, "nothing was compared");
}
