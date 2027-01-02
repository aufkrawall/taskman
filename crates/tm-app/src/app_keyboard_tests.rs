//! Keyboard-only regression tests over the REAL app: a mock-platform
//! [`TaskManApp`] driven frame by frame with key events, so a page or dialog is
//! judged by what Tab, F6 and the command keys actually reach.

use super::*;
use eframe::App as _;
use eframe::egui::{self, Key, Modifiers};
use std::time::{Duration, Instant};

use tm_platform::actions::*;

/// Every capability on and a few rows per list, so each page and properties
/// sub-page draws its real controls. Shared with `damage_tests.rs`.
pub(crate) struct FullActions;

impl PlatformActions for FullActions {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            services_list: true,
            services_control: true,
            open_services_app: true,
            startup_toggle: true,
            end_process_tree: true,
            users_sessions: true,
            user_disconnect: true,
            manage_user_accounts: true,
            end_process: true,
            suspend_resume: true,
            set_priority: true,
            set_affinity: true,
            efficiency_mode: true,
            run_new_task: true,
            run_elevated: true,
            per_process_network: true,
            process_modules: true,
            process_threads: true,
            process_connections: true,
            process_file_io: true,
            code_samples: true,
            unload_module: true,
            start_with_system: true,
            elevation_status: true,
            relaunch_elevated: true,
            start_elevated: true,
            ..Default::default()
        }
    }

    fn list_services(&self) -> tm_core::error::Result<Vec<tm_core::model::ServiceInfo>> {
        Ok(["Audiosrv", "Spooler"]
            .into_iter()
            .map(|name| tm_core::model::ServiceInfo {
                name: name.into(),
                display_name: name.into(),
                description: name.into(),
                pid: None,
                status: tm_core::model::ServiceStatus::Running,
                group: String::new(),
                startup_type: "Automatic".into(),
                account: "LocalSystem".into(),
            })
            .collect())
    }

    fn list_startup(&self) -> tm_core::error::Result<Vec<tm_core::model::StartupItem>> {
        Ok(["Alpha", "Beta"]
            .into_iter()
            .map(|name| tm_core::model::StartupItem {
                id: name.into(),
                name: name.into(),
                command: format!("C:\\{name}.exe"),
                location: "HKCU".into(),
                publisher: None,
                enabled: true,
                impact: Default::default(),
            })
            .collect())
    }

    /// Two logon entries and one of each signature the page tells apart.
    fn list_autoruns(
        &self,
        _preview: &mut dyn FnMut(Vec<tm_core::model::AutorunEntry>),
    ) -> tm_core::error::Result<Vec<tm_core::model::AutorunEntry>> {
        use tm_core::model::AutorunCategory as Category;
        let entry = |id: &str, category, name: &str, signature: &str, enabled| {
            tm_core::model::AutorunEntry {
                id: id.into(),
                category,
                name: name.into(),
                path: Some(format!("C:\\Apps\\{name}.exe")),
                command: Some(format!("\"C:\\Apps\\{name}.exe\" /background")),
                publisher: Some("Contoso Ltd.".into()),
                signature: signature.into(),
                enabled,
                location: format!("HKLM\\{}", category.as_str()),
                description: Some(format!("{name} helper")),
                switch: match category {
                    Category::Drivers => tm_core::model::AutorunSwitch::Risky,
                    _ => tm_core::model::AutorunSwitch::Free,
                },
            }
        };
        Ok(vec![
            entry("logon:Alpha", Category::Logon, "Alpha", "Signed", true),
            entry("logon:Beta", Category::Logon, "Beta", "Unsigned", false),
            entry("service:Gamma", Category::Services, "Gamma", "Signed", true),
            entry("driver:Delta", Category::Drivers, "Delta", "Unknown", true),
        ])
    }

    fn set_startup_enabled(
        &self,
        _item_id: &str,
        _location: &str,
        _enabled: bool,
    ) -> tm_core::error::Result<()> {
        Ok(())
    }

    fn list_user_sessions(&self) -> tm_core::error::Result<Vec<tm_core::model::UserSession>> {
        Ok(vec![tm_core::model::UserSession {
            id: 1,
            user: "tester".into(),
            domain: None,
            state: Default::default(),
            logon_epoch_s: None,
            mem_bytes: 0,
            process_count: 0,
        }])
    }

    fn supports_kernel_drivers(&self) -> bool {
        true
    }

    fn list_kernel_drivers(&self) -> tm_core::error::Result<KernelDriverList> {
        Ok(KernelDriverList {
            base_addresses_known: true,
            drivers: ["acpi", "usb"]
                .into_iter()
                .map(|name| KernelDriver {
                    name: name.into(),
                    service_name: name.into(),
                    status: tm_core::model::ServiceStatus::Running,
                    startup_type: "Boot".into(),
                    can_stop: true,
                    base_address: 0x1000,
                    path: format!("C:\\{name}.sys"),
                    description: name.into(),
                    publisher: "Microsoft".into(),
                    signature: DriverSignatureStatus::Microsoft,
                    is_core: false,
                })
                .collect(),
        })
    }

    fn list_process_modules(
        &self,
        _pid: u32,
        _expected_start_epoch_s: Option<i64>,
    ) -> tm_core::error::Result<Vec<ProcessModule>> {
        Ok(["app.exe", "helper.dll"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| ProcessModule {
                name: name.into(),
                path: format!("C:\\{name}"),
                base_address: 0x1000 * (index as u64 + 1),
                size_bytes: 0x1000,
            })
            .collect())
    }

    fn get_affinity_mask_checked(
        &self,
        _pid: u32,
        _expected_start_epoch_s: Option<i64>,
    ) -> tm_core::error::Result<u64> {
        Ok(0b11)
    }

    fn system_affinity_mask(&self) -> tm_core::error::Result<u64> {
        Ok(0b11)
    }

    fn list_process_threads(
        &self,
        _pid: u32,
        _expected_start_epoch_s: Option<i64>,
    ) -> tm_core::error::Result<ProcessThreads> {
        Ok(ProcessThreads {
            process_base_priority: 8,
            threads: vec![ProcessThread {
                tid: 4,
                name: None,
                start_address: None,
                priority: 8,
                base_priority: 8,
                nice: None,
                context_switches: None,
                kernel_time_100ns: 0,
                user_time_100ns: 0,
                created_epoch_s: None,
                state: ThreadState::Waiting,
                wait_reason: None,
                wait_channel: None,
                cycles: None,
            }],
        })
    }

    fn list_process_connections(
        &self,
        _pid: u32,
    ) -> tm_core::error::Result<Vec<ProcessConnection>> {
        Ok(vec![ProcessConnection {
            protocol: ConnectionProtocol::Tcp,
            local: "127.0.0.1:80".parse().unwrap(),
            remote: None,
            state: Some(TcpState::Listen),
        }])
    }

    fn list_process_file_io(
        &self,
        _pid: u32,
        _expected_start_epoch_s: Option<i64>,
    ) -> tm_core::error::Result<ProcessFileIoSnapshot> {
        Ok(ProcessFileIoSnapshot {
            files: ["C:\\a.log", "C:\\b.log"]
                .into_iter()
                .map(|path| ProcessFileIo {
                    path: path.into(),
                    read_bytes: Some(1),
                    write_bytes: Some(1),
                    read_ops: Some(1),
                    write_ops: Some(1),
                    file_size: Some(1),
                    offset: None,
                    access_known: true,
                    is_read: true,
                    is_write: false,
                    open_handles: 1,
                    idle_ms: None,
                })
                .collect(),
            accounting: FileIoAccounting::default(),
        })
    }
}

fn nodes(output: &egui::FullOutput) -> impl Iterator<Item = &egui::accesskit::Node> {
    output
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter().map(|(_, node)| node))
}

fn copied(output: &egui::FullOutput) -> Option<&str> {
    output
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        })
}

struct Harness {
    ctx: egui::Context,
    app: TaskManApp,
    frame: eframe::Frame,
    time: f64,
    window: egui::Vec2,
}

impl Harness {
    /// Startup shows its advanced view, as on a first start on Windows.
    fn new(tab: Tab) -> Self {
        Self::with_startup_view(tab, true)
    }

    fn with_startup_view(tab: Tab, advanced: bool) -> Self {
        tm_core::settings::set_default_path_override_for_tests(Some(
            std::env::temp_dir().join(format!("tm-keyboard-tests-{}", std::process::id())),
        ));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let settings = Settings {
            save_config: false,
            language: tm_core::i18n::LangChoice::En,
            startup_advanced_view: advanced,
            ..Settings::default()
        };
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = TaskManApp::new(&cc, true, settings, Some(tab.key().to_string()));
        app.actions = Arc::new(FullActions);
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
        let mut harness = Self {
            ctx,
            app,
            frame: eframe::Frame::_new_kittest(),
            time: 0.0,
            window: egui::vec2(1400.0, 900.0),
        };
        harness.settle();
        harness.wait_for_page();
        harness
    }

    /// Frames until `ready` accepts one: pages and properties lists deliver
    /// from background threads.
    fn wait_for(&mut self, what: &str, ready: impl Fn(&egui::FullOutput) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let output = self.step(Vec::new());
            if ready(&output) {
                break;
            }
            assert!(Instant::now() < deadline, "{what} never appeared");
            std::thread::yield_now();
        }
        self.settle();
    }

    /// Wait for the rows of the table or list named `id`.
    fn wait_for_rows(&mut self, id: &str) {
        self.wait_for(id, |output| {
            nodes(output).any(|node| {
                node.label() == Some(id) && node.row_count().is_some_and(|rows| rows > 0)
            })
        });
    }

    /// The page's own table has its rows (the Performance page has cards).
    fn wait_for_page(&mut self) {
        let tab = self.app.tab;
        if tab != Tab::Performance {
            self.wait_for_rows(tab.key());
        }
    }

    fn step(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.time += 1.0;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.window)),
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let frame = &mut self.frame;
        let mut output = self.ctx.run_ui(raw, |ui| app.ui(ui, frame));
        output.textures_delta.clear();
        output
    }

    fn settle(&mut self) -> egui::FullOutput {
        for _ in 0..3 {
            self.step(Vec::new());
        }
        self.step(Vec::new())
    }

    fn press_with(&mut self, key: Key, modifiers: Modifiers) -> egui::FullOutput {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        self.step(vec![egui::Event::ModifiersChanged(modifiers), event(true)]);
        self.step(vec![
            event(false),
            egui::Event::ModifiersChanged(Modifiers::NONE),
        ]);
        self.settle()
    }

    /// Send one event; the returned frame is the one that handled it.
    fn send(&mut self, event: egui::Event) -> egui::FullOutput {
        let output = self.step(vec![event]);
        self.settle();
        output
    }

    fn press(&mut self, key: Key) -> egui::FullOutput {
        self.press_with(key, Modifiers::NONE)
    }

    fn focused(&self) -> Option<egui::Id> {
        self.ctx.memory(|memory| memory.focused())
    }

    /// Accesskit role and label of the focused widget, for readable failures.
    fn describe(&self, output: &egui::FullOutput) -> String {
        let Some(id) = self.focused() else {
            return "<nothing>".into();
        };
        let node = output
            .platform_output
            .accesskit_update
            .as_ref()
            .and_then(|update| {
                update
                    .nodes
                    .iter()
                    .find(|(node, _)| *node == id.accesskit_id())
            })
            .map(|(_, node)| {
                format!(
                    "{:?} {:?}",
                    node.role(),
                    node.label().or_else(|| node.value()).unwrap_or_default()
                )
            })
            .unwrap_or_else(|| format!("{id:?}"));
        let rect = self.ctx.read_response(id).map(|response| {
            let rect = response.rect;
            format!(
                " @{:.0},{:.0} {:.0}x{:.0}",
                rect.min.x,
                rect.min.y,
                rect.width(),
                rect.height()
            )
        });
        format!("{node}{}", rect.unwrap_or_default())
    }

    /// Whether the frame paints an accent outline on the focused widget.
    fn focus_is_visible(&self, output: &egui::FullOutput) -> bool {
        let Some(rect) = self
            .focused()
            .and_then(|id| self.ctx.read_response(id))
            .map(|response| response.rect)
        else {
            return false;
        };
        // Toasts are black cards on both themes and ring in the light accent.
        let accents = [
            crate::theme::palette_ctx(&self.ctx).accent,
            crate::theme::palette_for(false).accent,
        ];
        fn walk(shape: &egui::Shape, hit: &mut dyn FnMut(&egui::epaint::RectShape)) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, hit)),
                egui::Shape::Rect(rect) => hit(rect),
                _ => {}
            }
        }
        let mut found = false;
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut |shape| {
                let stroked_ring = shape.stroke.width > 0.0
                    && accents.contains(&shape.stroke.color)
                    && shape.rect.intersects(rect)
                    && shape.rect.area() <= rect.area() * 3.0 + 200.0;
                // Win11 Fluent text-field focus bar: a 2 px accent underline
                // along the bottom edge of the field's outer box.
                let fluent_underline = accents.contains(&shape.fill)
                    && shape.rect.height() <= 3.0
                    && shape.rect.width() >= rect.width() * 0.5
                    && shape.rect.intersects(rect.expand(8.0));
                if stroked_ring || fluent_underline {
                    found = true;
                }
            });
        }
        found
    }

    fn first_process(&self) -> ProcessIdentity {
        let snapshot = self.app.latest_snapshot().unwrap();
        let process = &snapshot.processes[0];
        ProcessIdentity {
            pid: process.pid,
            start_epoch_s: process.start_epoch_s,
        }
    }

    fn open_properties(&mut self) {
        let identity = self.first_process();
        crate::tabs::details::open_process_properties(&mut self.app, identity);
        self.settle();
    }

    /// Open the properties dialog on the page named `page`, by keyboard.
    fn open_properties_page(&mut self, page: &str) {
        self.open_properties();
        assert!(self.tab_to(page), "page tab {page}");
        self.press(Key::Enter);
    }

    /// Name of the focused widget ("" when nothing is focused).
    fn label(&mut self) -> String {
        let output = self.step(Vec::new());
        let Some(id) = self.focused() else {
            return String::new();
        };
        output
            .platform_output
            .accesskit_update
            .iter()
            .flat_map(|update| &update.nodes)
            .find(|(node, _)| *node == id.accesskit_id())
            .and_then(|(_, node)| node.label().or_else(|| node.value()))
            .unwrap_or_default()
            .to_string()
    }

    /// Press Tab until the focused widget is named `label`.
    fn tab_to(&mut self, label: &str) -> bool {
        for _ in 0..90 {
            self.press(Key::Tab);
            if self.label() == label {
                return true;
            }
        }
        false
    }

    /// Tab (or Shift+Tab) until focus repeats, checking every stop on the way:
    /// focus is never lost and always shows. Returns the stops' names.
    fn walk(&mut self, context: &str, modifiers: Modifiers) -> Vec<String> {
        let mut seen = Vec::new();
        let mut names = Vec::new();
        for _ in 0..90 {
            let output = self.press_with(Key::Tab, modifiers);
            let Some(id) = self.focused() else {
                panic!("{context}: focus lost after {names:?}");
            };
            if seen.contains(&id) {
                return names;
            }
            seen.push(id);
            let name = self.label();
            // A table with a selection shows it in the selected row.
            let is_table = nodes(&output).any(|node| {
                node.role() == egui::accesskit::Role::Table && node.label() == Some(name.as_str())
            });
            assert!(
                is_table || self.focus_is_visible(&output),
                "{context}: no visible focus on {} after {names:?}",
                self.describe(&output)
            );
            names.push(name);
        }
        panic!("{context}: Tab never came round: {names:?}");
    }
}

#[test]
fn every_page_tabs_through_visible_stops_without_losing_focus() {
    let pages = Tab::ALL
        .map(|tab| (tab, true))
        .into_iter()
        .chain([(Tab::Startup, false)]);
    for (tab, advanced) in pages {
        let mut forward = Harness::with_startup_view(tab, advanced);
        let stops = forward.walk(tab.key(), Modifiers::NONE);
        let mut reverse = Harness::with_startup_view(tab, advanced);
        let back = reverse.walk(&format!("{} reversed", tab.key()), Modifiers::SHIFT);
        assert_eq!(
            stops.len(),
            back.len(),
            "{}: both directions reach the same stops: {stops:?} / {back:?}",
            tab.key()
        );
    }
}

/// The advanced Startup view took no list keys at all. Arrows walk entries and
/// group headings, Left goes to the heading and folds it, Right unfolds it, and
/// Enter opens the entry's menu, whose first command switches a logon entry.
#[test]
fn the_advanced_startup_view_works_from_the_keyboard() {
    /// [`FullActions`] that remembers what was switched or deleted.
    #[derive(Default)]
    struct Switches {
        toggled: std::sync::Mutex<Vec<(String, bool)>>,
        deleted: std::sync::Mutex<Vec<String>>,
    }

    impl PlatformActions for Switches {
        fn capabilities(&self) -> Capabilities {
            FullActions.capabilities()
        }

        fn list_autoruns(
            &self,
            preview: &mut dyn FnMut(Vec<tm_core::model::AutorunEntry>),
        ) -> tm_core::error::Result<Vec<tm_core::model::AutorunEntry>> {
            FullActions.list_autoruns(preview)
        }

        fn set_autorun_enabled(&self, id: &str, enabled: bool) -> tm_core::error::Result<()> {
            self.toggled.lock().unwrap().push((id.into(), enabled));
            Ok(())
        }

        fn delete_autorun(&self, id: &str) -> tm_core::error::Result<()> {
            self.deleted.lock().unwrap().push(id.into());
            Ok(())
        }
    }

    let mut harness = Harness::new(Tab::Startup);
    let switches = Arc::new(Switches::default());
    harness.app.actions = switches.clone();
    let selected = |harness: &Harness| {
        harness
            .app
            .autoruns
            .selected_key()
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(selected(&harness), "logon:Alpha");
    harness.press(Key::ArrowDown);
    assert_eq!(selected(&harness), "logon:Beta");
    harness.press(Key::ArrowDown);
    assert_eq!(selected(&harness), "cat:services");
    harness.press(Key::ArrowDown);
    assert_eq!(selected(&harness), "service:Gamma");

    let gamma = |output: &egui::FullOutput| {
        nodes(output)
            .any(|node| node.role() == egui::accesskit::Role::Row && node.label() == Some("Gamma"))
    };
    harness.press(Key::ArrowLeft);
    assert_eq!(selected(&harness), "cat:services");
    let output = harness.press(Key::ArrowLeft);
    assert!(!gamma(&output), "folded");
    let output = harness.press(Key::ArrowRight);
    assert!(gamma(&output), "unfolded");

    harness.press(Key::Home);
    harness.press(Key::ArrowDown);
    assert_eq!(selected(&harness), "logon:Alpha");
    harness.press(Key::Enter);
    assert_eq!(harness.label(), i18n::tr(i18n::K::DisableCmd));
    harness.press(Key::Enter);
    harness.wait_for("the switched entry", |_| {
        *switches.toggled.lock().unwrap() == [("logon:Alpha".to_string(), false)]
    });

    // Space is the checkbox. A driver asks first, and Cancel has the keyboard.
    harness.press(Key::End);
    assert_eq!(selected(&harness), "driver:Delta");
    harness.press(Key::Space);
    assert!(harness.app.autoruns.pending_disable.is_some());
    harness.press(Key::Enter);
    assert!(harness.app.autoruns.pending_disable.is_none());
    assert_eq!(switches.toggled.lock().unwrap().len(), 1, "cancelled");
    harness.press(Key::Space);
    harness.press(Key::Tab);
    harness.press(Key::Enter);
    harness.wait_for("the confirmed driver", |_| {
        switches.toggled.lock().unwrap().last() == Some(&("driver:Delta".to_string(), false))
    });
    harness.press(Key::Home);
    harness.press(Key::ArrowDown);
    assert_eq!(selected(&harness), "logon:Alpha");
    harness.press(Key::Space);
    harness.wait_for("the checkbox", |_| {
        switches.toggled.lock().unwrap().len() == 3
    });

    // Delete always asks first, with Cancel holding the default focus.
    harness.press(Key::Delete);
    assert!(harness.app.autoruns.pending_delete.is_some());
    harness.press(Key::Enter);
    assert!(harness.app.autoruns.pending_delete.is_none());
    assert!(switches.deleted.lock().unwrap().is_empty(), "cancelled");
    harness.press(Key::Delete);
    harness.press(Key::Tab);
    harness.press(Key::Enter);
    harness.wait_for("the deleted entry", |_| {
        *switches.deleted.lock().unwrap() == ["logon:Alpha".to_string()]
    });
}

/// The category strip is one Tab stop; the arrows choose the category.
#[test]
fn arrows_choose_the_startup_category() {
    let mut harness = Harness::new(Tab::Startup);
    assert!(harness.tab_to(i18n::tr(i18n::K::AutorunsTabEverything)));
    harness.press(Key::ArrowRight);
    assert_eq!(harness.label(), i18n::tr(i18n::K::AutorunsTabLogon));
    let output = harness.settle();
    let rows: Vec<_> = nodes(&output)
        .filter(|node| node.role() == egui::accesskit::Role::Row)
        .filter_map(|node| node.label())
        .collect();
    assert!(rows.contains(&"Alpha"), "{rows:?}");
    assert!(!rows.contains(&"Gamma"), "{rows:?}");
    harness.press(Key::ArrowLeft);
    assert_eq!(harness.label(), i18n::tr(i18n::K::AutorunsTabEverything));
}

/// Regression: the sidebar read the header's first command after the frame had
/// cleared it, so Tab from Settings jumped over every command to the table.
#[test]
fn tab_from_the_sidebar_reaches_the_header_commands() {
    let mut harness = Harness::new(Tab::Processes);
    assert!(harness.tab_to(i18n::tr(i18n::K::Settings)));
    harness.press(Key::Tab);
    assert_eq!(harness.label(), i18n::tr(i18n::K::RunNewTask));
}

/// Regression: the card list sent Tab back to the sidebar, so the width handle
/// and the graphs were reachable only backwards.
#[test]
fn tab_from_the_performance_cards_reaches_the_graphs() {
    let mut harness = Harness::new(Tab::Performance);
    harness.press(Key::Tab);
    assert_eq!(harness.label(), i18n::tr(i18n::K::PerfCardsWidth));
    harness.press(Key::Tab);
    assert_eq!(harness.label(), "CPU");
}

#[test]
fn settings_tabs_through_visible_stops() {
    let mut harness = Harness::new(Tab::Processes);
    harness.app.shared.settings.taskbar_monitor_enabled = true;
    harness.app.shared.settings.taskbar_show_disk = true;
    harness.app.shared.settings.taskbar_color_mode = tm_core::settings::TaskbarColorMode::Custom;
    harness.app.show_settings = true;
    harness.settle();
    let stops = harness.walk("settings", Modifiers::NONE);
    assert!(stops.iter().any(|stop| stop == i18n::tr(i18n::K::Close)));
}

/// The license opens in place, without a mouse.
#[test]
fn settings_show_the_license_from_the_keyboard() {
    let mut harness = Harness::new(Tab::Processes);
    harness.app.show_settings = true;
    harness.settle();
    assert!(harness.tab_to(i18n::tr(i18n::K::AboutShowLicense)));
    harness.press(Key::Space);
    let open = egui::Id::unique("settings-license-open");
    assert_eq!(harness.ctx.data(|data| data.get_temp(open)), Some(true));
    assert!(harness.app.show_settings);
}

/// Regression: Tab from a list page's table asked for the search box behind the
/// dialog, so focus vanished and the footer buttons were skipped.
#[test]
fn every_properties_page_tabs_through_to_the_footer() {
    let pages = [
        (i18n::K::General, None),
        (i18n::K::Statistics, None),
        (i18n::K::Threads, Some("proc_threads")),
        (i18n::K::Modules, Some("modules")),
        (i18n::K::ColNetwork, Some("proc_network")),
        (i18n::K::TabServices, None),
        (i18n::K::TabIo, None),
        (i18n::K::Security, None),
    ];
    for (key, table) in pages {
        let page = i18n::tr(key);
        let mut harness = Harness::new(Tab::Details);
        harness.open_properties_page(page);
        if let Some(table) = table {
            harness.wait_for_rows(table);
        }
        let stops = harness.walk(page, Modifiers::NONE);
        assert!(
            stops.iter().any(|stop| stop == i18n::tr(i18n::K::Close)),
            "{page}: {stops:?}"
        );
    }
}

#[test]
fn a_keyboard_opened_overflow_menu_focuses_its_first_entry() {
    let mut harness = Harness::new(Tab::Processes);
    assert!(harness.tab_to("\u{2026}"));
    harness.press(Key::Enter);
    assert_eq!(harness.label(), i18n::tr(i18n::K::ExpandAll));
    harness.press(Key::ArrowDown);
    assert_eq!(harness.label(), i18n::tr(i18n::K::CollapseAll));
    harness.press(Key::Escape);
    assert_eq!(harness.label(), "\u{2026}");
}

#[test]
fn process_groups_collapse_from_the_overflow_menu() {
    let mut harness = Harness::new(Tab::Processes);
    assert!(harness.tab_to("\u{2026}"));
    harness.press(Key::Enter);
    harness.press(Key::ArrowDown);
    harness.press(Key::ArrowDown);
    assert_eq!(harness.label(), i18n::tr(i18n::K::ExpandedGroups));
    harness.press(Key::ArrowRight);
    assert_eq!(harness.label(), i18n::tr(i18n::K::GroupApps));
    harness.press(Key::ArrowDown);
    harness.press(Key::Enter);
    assert!(harness.app.processes_state.group_collapsed[1]);
}

/// Every list page starts compact and has the switch in its own menu.
#[test]
fn row_spacing_switches_on_every_list_page() {
    fn row_heights(output: &egui::FullOutput) -> Vec<f64> {
        nodes(output)
            .filter(|node| node.role() == egui::accesskit::Role::Row)
            .filter_map(|node| node.bounds())
            .map(|bounds| bounds.height().round())
            .collect()
    }
    for tab in Tab::ALL {
        if tab == Tab::Performance {
            continue;
        }
        let name = tab.key();
        let mut harness = Harness::new(tab);
        let compact = row_heights(&harness.settle());
        assert!(compact.contains(&20.0), "{name}: {compact:?}");
        assert!(!compact.contains(&32.0), "{name}: {compact:?}");

        assert!(harness.tab_to("\u{2026}"), "{name}: no menu");
        harness.press(Key::Enter);
        for _ in 0..20 {
            if harness.label() == i18n::tr(i18n::K::RowSpacing) {
                break;
            }
            harness.press(Key::ArrowDown);
        }
        harness.press(Key::ArrowRight);
        assert_eq!(harness.label(), i18n::tr(i18n::K::RowDensityNormal));
        harness.press(Key::Enter);
        let normal = row_heights(&harness.settle());
        assert!(normal.contains(&32.0), "{name}: {normal:?}");
        assert!(!normal.contains(&20.0), "{name}: {normal:?}");
    }
}

#[test]
fn details_opens_as_a_tree() {
    assert!(Harness::new(Tab::Details).app.details_state.is_tree());
}

/// Regression: the dialog took Escape before the popup on top of it saw it, and
/// Shift+Tab inside the popup was pulled back into the dialog.
#[cfg(target_os = "windows")]
#[test]
fn a_popup_in_a_dialog_keeps_its_own_keys() {
    let mut harness = Harness::new(Tab::Processes);
    harness.app.shared.settings.taskbar_monitor_enabled = true;
    harness.app.shared.settings.taskbar_color_mode = tm_core::settings::TaskbarColorMode::Custom;
    harness.app.show_settings = true;
    harness.settle();
    assert!(harness.tab_to(i18n::tr(i18n::K::TaskbarColorAuto)));
    harness.press(Key::Tab);
    assert_eq!(harness.label(), i18n::tr(i18n::K::TaskbarColorCustom));
    harness.press(Key::Tab);
    let well = harness.focused();
    harness.press(Key::Enter);
    for _ in 0..3 {
        harness.press(Key::Tab);
    }
    let inside = harness.focused();
    harness.press_with(Key::Tab, Modifiers::SHIFT);
    harness.press(Key::Tab);
    assert_eq!(harness.focused(), inside, "Shift+Tab stayed in the picker");
    harness.press(Key::Escape);
    assert!(harness.app.show_settings, "Escape closed only the picker");
    assert_eq!(harness.focused(), well);
}

/// Regression: Escape on a row menu closed the whole properties dialog.
#[test]
fn a_row_menu_in_the_properties_dialog_closes_back_to_its_list() {
    let mut harness = Harness::new(Tab::Details);
    harness.open_properties_page(i18n::tr(i18n::K::Modules));
    harness.wait_for_rows("modules");
    assert!(harness.tab_to("modules"));
    harness.press(Key::ArrowDown);
    let list = harness.focused();
    harness.press_with(Key::F10, Modifiers::SHIFT);
    assert!(harness.ctx.any_popup_open());
    harness.press(Key::Escape);
    assert!(harness.app.proc_props.is_some());
    assert_eq!(harness.focused(), list);
}

/// Regression: the dialog consumed Left/Right before its filter field saw them.
#[test]
fn arrows_move_the_caret_in_a_dialog_text_field() {
    let mut harness = Harness::new(Tab::Details);
    harness.open_properties_page(i18n::tr(i18n::K::Threads));
    for _ in 0..20 {
        if harness.ctx.text_edit_focused() {
            break;
        }
        harness.press(Key::Tab);
    }
    harness.send(egui::Event::Text("ab".into()));
    harness.press(Key::ArrowLeft);
    harness.send(egui::Event::Text("x".into()));
    assert_eq!(harness.label(), "axb");
}

#[test]
fn property_values_are_one_stop_that_copies() {
    let mut harness = Harness::new(Tab::Details);
    harness.open_properties();
    for _ in 0..20 {
        harness.press(Key::Tab);
        if harness.label().contains(": ") {
            break;
        }
    }
    let first = harness.label();
    assert!(first.starts_with(i18n::tr(i18n::K::ColName)), "{first}");
    let output = harness.send(egui::Event::Copy);
    let name = first.split_once(": ").unwrap().1;
    assert_eq!(copied(&output), Some(name));
    let path = i18n::tr(i18n::K::ColPath);
    for _ in 0..4 {
        if harness.label().starts_with(path) {
            break;
        }
        harness.press(Key::ArrowDown);
    }
    let shown = harness.label();
    assert!(shown.starts_with(path), "{shown}");
    harness.press_with(Key::F10, Modifiers::SHIFT);
    assert_eq!(harness.label(), i18n::tr(i18n::K::Copy));
    harness.press(Key::Escape);
    assert!(harness.app.proc_props.is_some());
    assert_eq!(harness.label(), shown);
    // Leaving the values takes one Tab, however many there are.
    harness.press(Key::Tab);
    assert!(!harness.label().contains(": "), "{}", harness.label());
}

#[test]
fn the_file_list_is_one_stop_with_arrows_copy_and_menu() {
    let mut harness = Harness::new(Tab::Details);
    harness.open_properties_page(i18n::tr(i18n::K::TabIo));
    harness.wait_for("the file rows", |output| {
        nodes(output).any(|node| node.value() == Some("b.log") || node.label() == Some("b.log"))
    });
    let files = i18n::tr(i18n::K::PropIoFiles);
    assert!(harness.tab_to(files));
    harness.press(Key::ArrowDown);
    harness.press(Key::ArrowDown);
    let output = harness.send(egui::Event::Copy);
    let row = copied(&output).expect("Ctrl+C copies the selected row");
    assert!(row.starts_with("b.log\tC:\\b.log\t"), "{row}");
    harness.press_with(Key::F10, Modifiers::SHIFT);
    assert_eq!(harness.label(), i18n::tr(i18n::K::Copy));
    harness.press(Key::Escape);
    assert_eq!(harness.label(), files);
}

/// Regression: the dialog consumed Left/Right, so only the first column of its
/// tables could be sorted or resized without a mouse.
#[test]
fn arrows_move_between_the_columns_of_a_table_in_a_dialog() {
    let mut harness = Harness::new(Tab::Details);
    harness.open_properties_page(i18n::tr(i18n::K::Modules));
    harness.wait_for_rows("modules");
    assert!(harness.tab_to(i18n::tr(i18n::K::ColName)));
    harness.press(Key::ArrowRight);
    assert_eq!(harness.label(), i18n::tr(i18n::K::ColBaseAddress));
    harness.press(Key::Enter);
    let sort = &harness.app.shared.settings.table_sort["modules"];
    assert_eq!(sort.column, "base");
    harness.press(Key::ArrowLeft);
    assert_eq!(harness.label(), i18n::tr(i18n::K::ColName));
}

/// The file list of Process Properties used to have fixed columns.
#[test]
fn the_file_list_columns_resize_with_keyboard_and_pointer() {
    const TABLE: &str = "proc_io_files";
    let mut harness = Harness::new(Tab::Details);
    harness.open_properties_page(i18n::tr(i18n::K::TabIo));
    harness.wait_for_rows(i18n::tr(i18n::K::PropIoFiles));
    let width =
        |harness: &Harness, column: &str| harness.app.shared.settings.col_widths[TABLE][column];
    assert!(!harness.app.shared.settings.col_widths.contains_key(TABLE));

    // Keyboard: Ctrl+Right on the first column, and all columns in reach.
    assert!(harness.tab_to(i18n::tr(i18n::K::PropIoColFile)));
    harness.press_with(Key::ArrowRight, Modifiers::CTRL);
    let name = width(&harness, "name");
    harness.press_with(Key::ArrowRight, Modifiers::CTRL);
    assert!(width(&harness, "name") > name);
    for _ in 0..40 {
        harness.press_with(Key::ArrowRight, Modifiers::CTRL | Modifiers::SHIFT);
    }
    for _ in 0..6 {
        harness.press(Key::ArrowRight);
    }
    assert_eq!(harness.label(), i18n::tr(i18n::K::PropIoColLastIo));
    let header = |harness: &Harness, column: &str| {
        let table = egui::Id::unique(("tmtable", TABLE));
        let cell = harness.ctx.read_response(table.with(("hdr", column)));
        cell.expect("the header cell")
    };
    let last = header(&harness, "last_io");
    assert!(
        last.interact_rect.width() > 0.9 * last.rect.width(),
        "the focused column is scrolled into view: {:?} of {:?}",
        last.interact_rect,
        last.rect
    );

    // Pointer: drag the separator after "Total" to the left. The value cells
    // move with the header.
    let total = header(&harness, "total").rect;
    let before = width(&harness, "total");
    let at = |x: f32| egui::pos2(x, total.center().y);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    harness.send(egui::Event::PointerMoved(at(total.right())));
    harness.send(button(at(total.right()), true));
    harness.send(egui::Event::PointerMoved(at(total.right() - 30.0)));
    harness.send(button(at(total.right() - 30.0), false));
    assert!((width(&harness, "total") - (before - 30.0)).abs() < 1.0);
}

#[test]
fn users_expand_and_collapse_with_the_arrows() {
    let mut harness = Harness::new(Tab::Users);
    harness.press(Key::ArrowRight);
    let session = harness.app.selected_user.expect("a session is selected");
    assert!(
        harness
            .app
            .processes_state
            .expanded_users
            .contains(&session)
    );
    harness.press(Key::ArrowLeft);
    assert!(
        !harness
            .app
            .processes_state
            .expanded_users
            .contains(&session)
    );
}

/// The keyboard's counterpart of double-clicking a column separator.
#[test]
fn ctrl_enter_fits_the_focused_column() {
    let mut harness = Harness::new(Tab::Services);
    assert!(harness.tab_to(i18n::tr(i18n::K::ColName)));
    let width = |harness: &Harness| harness.app.shared.settings.col_widths["services"]["name"];
    for _ in 0..3 {
        harness.press_with(Key::ArrowRight, Modifiers::CTRL | Modifiers::SHIFT);
    }
    let widened = width(&harness);
    let ctrl = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    harness.press_with(Key::Enter, ctrl);
    assert!(
        width(&harness) < widened,
        "{} vs {widened}",
        width(&harness)
    );
}

#[test]
fn the_run_dialog_skips_its_disabled_ok() {
    let mut harness = Harness::new(Tab::Processes);
    harness.press_with(Key::N, Modifiers::CTRL);
    for _ in 0..6 {
        harness.press(Key::Tab);
        assert_ne!(harness.label(), i18n::tr(i18n::K::Ok));
    }
}

#[test]
fn toast_buttons_show_focus_and_hand_it_back() {
    let mut harness = Harness::new(Tab::Services);
    harness.app.shared.toast("first");
    harness.app.shared.toast("second");
    harness.settle();
    // F6 has the toasts as its last region, between the content and the search
    // box.
    let content = Some(crate::search::content_focus_id("services"));
    let first = crate::app_ui::toast_stops(&harness.ctx).first().copied();
    assert_eq!(harness.focused(), content);
    harness.press(Key::F6);
    assert_eq!(harness.focused(), first);
    harness.press(Key::F6);
    assert_eq!(harness.focused(), Some(egui::Id::unique("global-search")));
    harness.press_with(Key::F6, Modifiers::SHIFT);
    assert_eq!(harness.focused(), first);
    harness.press_with(Key::F6, Modifiers::SHIFT);
    assert_eq!(harness.focused(), content);
    let clear = i18n::tr(i18n::K::ClearAllToasts);
    let mut shown = false;
    for _ in 0..30 {
        let output = harness.press(Key::Tab);
        if harness.label() == clear {
            shown = harness.focus_is_visible(&output);
            break;
        }
    }
    assert!(shown, "the clear-all button is reachable and outlined");
    harness.press(Key::Enter);
    assert!(tm_core::sync::lock(&harness.app.shared.toasts).is_empty());
    assert_eq!(
        harness.focused(),
        Some(crate::search::content_focus_id("services"))
    );
}

/// Every dialog: Tab goes round without losing the focus, and Escape hands it
/// back to the list it was opened from.
#[test]
fn every_dialog_tabs_through_and_returns_focus() {
    type Open = fn(&mut Harness);
    let dialogs: [(&str, Tab, Open); 9] = [
        ("run", Tab::Processes, |h| h.app.run_dialog_open = true),
        // F1 records where to return to, so help is opened by its key.
        ("help", Tab::Processes, |h| {
            h.press(Key::F1);
        }),
        ("select columns", Tab::Details, |h| {
            h.app.details_state.select_columns_open = true
        }),
        ("end task", Tab::Details, |h| {
            h.app.pending_process_end = Some(PendingProcessEnd {
                targets: vec![(h.first_process(), "x".into())],
                tree: false,
                force: false,
            })
        }),
        ("uac", Tab::Details, |h| {
            h.app.pending_uac_virtualization = Some(PendingUacVirtualization {
                identity: h.first_process(),
                name: "x".into(),
                enabled: true,
            })
        }),
        ("affinity", Tab::Details, |h| {
            let identity = h.first_process();
            let ctx = h.ctx.clone();
            crate::tabs::details::open_affinity_dialog(
                &mut h.app,
                &ctx,
                identity.clone(),
                vec![identity],
                Some("x".into()),
            )
        }),
        ("service stop", Tab::Services, |h| {
            h.app.pending_service_control = Some(("Spooler".into(), ServiceAction::Stop))
        }),
        ("sign out", Tab::Users, |h| {
            h.app.pending_session_logoff = Some((1, "tester".into()))
        }),
        ("clear history", Tab::AppHistory, |h| {
            h.app.pending_app_history_clear = true
        }),
    ];
    for (name, tab, open) in dialogs {
        let mut harness = Harness::new(tab);
        let list = harness.focused();
        open(&mut harness);
        harness.settle();
        // The affinity mask arrives from a worker.
        if name == "affinity" {
            harness.wait_for("the processor boxes", |output| {
                nodes(output).any(|node| node.role() == egui::accesskit::Role::CheckBox)
            });
        }
        // Confirmations mirror Tab onto their own two buttons.
        harness.walk(name, Modifiers::NONE);
        harness.press(Key::Escape);
        assert!(!harness.app.modal_open(), "{name}: Escape closes");
        assert_eq!(harness.focused(), list, "{name}: focus returns");
    }
}

#[test]
fn startup_properties_values_copy_from_the_keyboard() {
    let mut harness = Harness::new(Tab::Startup);
    let list = harness.focused();
    harness.app.startup_props = Some(tm_core::model::StartupItem {
        id: "a".into(),
        name: "Alpha".into(),
        command: "C:\\Alpha.exe".into(),
        location: "HKCU".into(),
        publisher: None,
        enabled: true,
        impact: Default::default(),
    });
    harness.settle();
    let stops = harness.walk("startup properties", Modifiers::NONE);
    assert!(stops.iter().any(|stop| stop.contains(": ")), "{stops:?}");
    for _ in 0..8 {
        if harness.label().contains(": ") {
            break;
        }
        harness.press(Key::Tab);
    }
    harness.press(Key::ArrowDown);
    harness.press(Key::ArrowDown);
    let output = harness.send(egui::Event::Copy);
    assert_eq!(copied(&output), Some("C:\\Alpha.exe"));
    harness.press(Key::Escape);
    assert_eq!(harness.focused(), list);
}

/// A menu entry that opens a confirmation must not pull the focus back out of
/// it, and cancelling returns to the list the menu was opened on.
#[test]
fn a_confirmation_opened_from_a_row_menu_keeps_the_focus_until_it_closes() {
    let mut harness = Harness::new(Tab::Details);
    harness.open_properties_page(i18n::tr(i18n::K::Modules));
    harness.wait_for_rows("modules");
    assert!(harness.tab_to("modules"));
    harness.press(Key::ArrowDown);
    let list = harness.focused();
    harness.press_with(Key::F10, Modifiers::SHIFT);
    let unload = i18n::tr(i18n::K::UnloadModule);
    for _ in 0..6 {
        if harness.label() == unload {
            break;
        }
        harness.press(Key::ArrowDown);
    }
    harness.press(Key::Enter);
    assert_eq!(harness.label(), i18n::tr(i18n::K::Cancel));
    harness.press(Key::Escape);
    assert!(harness.app.proc_props.is_some());
    assert_eq!(harness.focused(), list);
}

/// Regression: the Enter or Space that pressed a button was still in the input
/// when the dialog it opened read its keys on the same frame, so a
/// confirmation cancelled itself and could not be reached from the keyboard.
#[test]
fn the_press_that_opens_a_dialog_does_not_answer_it() {
    for key in [Key::Enter, Key::Space] {
        let mut harness = Harness::new(Tab::Services);
        assert!(harness.tab_to(i18n::tr(i18n::K::StopService)));
        harness.press(key);
        assert!(
            harness.app.pending_service_control.is_some(),
            "{key:?} opened the confirmation and left it open"
        );
        assert_eq!(harness.label(), i18n::tr(i18n::K::Cancel));
    }
}

/// Regression: with the last command still in the field, Enter on "Run new
/// task" opened the dialog and submitted it at once.
#[test]
fn opening_the_run_dialog_does_not_submit_it() {
    let mut harness = Harness::new(Tab::Processes);
    harness.app.run_dialog_text = "notepad".into();
    assert!(harness.tab_to(i18n::tr(i18n::K::RunNewTask)));
    harness.press(Key::Enter);
    assert!(harness.app.run_dialog_open);
}

/// The logical-processor grid and every other Performance resource walk both
/// ways too, not only the overall CPU graph the page opens on.
#[test]
fn every_performance_resource_tabs_through_both_ways() {
    let mut harness = Harness::new(Tab::Performance);
    harness.app.shared.settings.cpu_graph_mode = "logical".into();
    let snapshot = harness.app.latest_snapshot().unwrap();
    let keys: Vec<String> = ["cpu".to_string(), "mem".to_string()]
        .into_iter()
        .chain(
            snapshot
                .disks
                .first()
                .map(|disk| format!("disk:{}", disk.mount)),
        )
        .collect();
    for key in keys {
        harness.app.perf_selected_key = key.clone();
        harness.settle();
        let forward = harness.walk(&key, Modifiers::NONE);
        let back = harness.walk(&format!("{key} reversed"), Modifiers::SHIFT);
        assert_eq!(forward.len(), back.len(), "{key}: {forward:?} / {back:?}");
    }
}

/// The same for a dialog opened from a row's context menu.
#[test]
fn a_dialog_opened_from_a_row_menu_stays_open() {
    let cases = [
        (Tab::Details, i18n::K::ProcessProperties),
        (Tab::Startup, i18n::K::Properties),
    ];
    for (tab, entry) in cases {
        // Only the basic startup list has a properties dialog of its own.
        let mut harness = Harness::with_startup_view(tab, false);
        harness.press(Key::ArrowDown);
        harness.press_with(Key::F10, Modifiers::SHIFT);
        for _ in 0..30 {
            if harness.label() == i18n::tr(entry) {
                break;
            }
            harness.press(Key::ArrowDown);
        }
        assert_eq!(harness.label(), i18n::tr(entry));
        harness.press(Key::Enter);
        assert!(harness.app.modal_open(), "{}", tab.key());
    }
}

/// Regression: Windows treated the title bar as its own even where a dialog
/// covered it, so the dialog's close button dragged the window in a small one.
#[test]
fn a_dialog_in_a_small_window_claims_its_part_of_the_title_bar() {
    let mut harness = Harness::new(Tab::Performance);
    let covered = |harness: &Harness| crate::app_ui::titlebar_overlays(&harness.ctx);
    harness.window = egui::vec2(720.0, 480.0);
    harness.settle();
    assert!(covered(&harness).is_empty());

    harness.app.show_settings = true;
    let output = harness.settle();
    let close = nodes(&output)
        .find(|node| node.label() == Some("Close window"))
        .and_then(|node| node.bounds())
        .expect("the dialog's close button");
    assert!(close.y1 < 42.0, "the case under test: {close:?}");
    assert!(
        covered(&harness).iter().any(|[left, top, right, bottom]| {
            f64::from(*left) <= close.x0
                && f64::from(*top) <= close.y0
                && f64::from(*right) >= close.x1
                && f64::from(*bottom) >= close.y1
        }),
        "{close:?} is not in {:?}",
        covered(&harness)
    );

    harness.press(Key::Escape);
    harness.settle();
    assert!(!harness.app.show_settings);
    assert!(covered(&harness).is_empty());

    // The help dims the whole window, title bar included, but covers none of it.
    harness.app.show_help = true;
    harness.settle();
    assert!(covered(&harness).is_empty());
}
