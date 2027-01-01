//! Advanced autoruns view: every autostart extensibility point (Winlogon,
//! IFEO, AppInit DLLs, KnownDLLs, LSA, network providers, print monitors,
//! Explorer extensions, scheduled tasks, services, drivers, codecs, Winsock
//! LSPs) plus the basic Run-key/Startup-folder entries, grouped by category
//! with collapsible headers, signature status, and Microsoft / Windows entry
//! filters.
//!
//! Shown inside the Startup tab when `settings.startup_advanced_view` is on;
//! the basic view stays the default.

use eframe::egui;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tm_core::i18n::{self, K};
use tm_core::model::{AutorunCategory, AutorunEntry};

use crate::app::TaskManApp;
use crate::search::Query;
use crate::tabs::inspector::{self, Poll};
use crate::theme;
use crate::widgets::menu;

/// Refresh at most this often; the registry scan is read-only but not free.
const REFRESH_FLOOR: Duration = Duration::from_secs(30);

/// Category filter for the dropdown: all categories or one specific one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CategoryFilter {
    #[default]
    All,
    One(AutorunCategory),
}

pub struct State {
    poll: Poll<Vec<AutorunEntry>>,
    rows: Option<Result<Vec<AutorunEntry>, String>>,
    stale: Option<String>,
    filter: CategoryFilter,
    selected: Option<String>,
    /// Categories the user has collapsed; everything else is expanded.
    collapsed: HashSet<AutorunCategory>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            poll: Poll::default(),
            rows: None,
            stale: None,
            filter: CategoryFilter::All,
            selected: None,
            collapsed: HashSet::new(),
        }
    }
}

impl State {
    pub fn request_refresh(&mut self) {
        self.poll.request();
    }

    fn toggle_collapsed(&mut self, category: AutorunCategory) {
        if !self.collapsed.remove(&category) {
            self.collapsed.insert(category);
        }
    }
}

/// The i18n key for a category's display name.
fn category_label_key(category: AutorunCategory) -> K {
    match category {
        AutorunCategory::Logon => K::AutorunsCategoryLogon,
        AutorunCategory::Winlogon => K::AutorunsCategoryWinlogon,
        AutorunCategory::IFEO => K::AutorunsCategoryIFEO,
        AutorunCategory::AppInitDLLs => K::AutorunsCategoryAppInitDLLs,
        AutorunCategory::KnownDLLs => K::AutorunsCategoryKnownDLLs,
        AutorunCategory::Lsa => K::AutorunsCategoryLsa,
        AutorunCategory::NetworkProviders => K::AutorunsCategoryNetworkProviders,
        AutorunCategory::PrintMonitors => K::AutorunsCategoryPrintMonitors,
        AutorunCategory::Explorer => K::AutorunsCategoryExplorer,
        AutorunCategory::ScheduledTasks => K::AutorunsCategoryScheduledTasks,
        AutorunCategory::Services => K::AutorunsCategoryServices,
        AutorunCategory::Drivers => K::AutorunsCategoryDrivers,
        AutorunCategory::Codecs => K::AutorunsCategoryCodecs,
        AutorunCategory::Winsock => K::AutorunsCategoryWinsock,
    }
}

fn category_label(category: AutorunCategory) -> &'static str {
    i18n::tr(category_label_key(category))
}

/// The signature status label, parsed back from the model's string form.
fn sig_label(signature: &str) -> &'static str {
    match signature {
        "Microsoft" => i18n::tr(K::SigMicrosoft),
        "Signed" => i18n::tr(K::SigSigned),
        "Unsigned" => i18n::tr(K::SigUnsigned),
        _ => i18n::tr(K::SigUnknown),
    }
}

fn sig_color(signature: &str, pal: &theme::Palette, dark: bool) -> egui::Color32 {
    match signature {
        "Microsoft" => pal.ok_green,
        "Signed" => {
            if dark {
                pal.accent
            } else {
                egui::Color32::from_rgb(0x00, 0x67, 0xc0)
            }
        }
        "Unsigned" => {
            if dark {
                egui::Color32::from_rgb(0xff, 0x6b, 0x6b)
            } else {
                egui::Color32::from_rgb(0xc4, 0x2b, 0x1c)
            }
        }
        _ => pal.text_dim,
    }
}

/// Whether an entry is hidden by the Microsoft/Windows filters.
fn is_hidden_by_filter(entry: &AutorunEntry, hide_microsoft: bool, hide_windows: bool) -> bool {
    if hide_microsoft && entry.signature == "Microsoft" {
        return true;
    }
    if hide_windows && let Some(path) = &entry.path {
        let lower = path.to_ascii_lowercase();
        // Both prefixes carry a trailing backslash so that sibling
        // directories such as C:\WindowsApps do not match C:\Windows.
        if let Ok(win_dir) = std::env::var("SystemRoot") {
            let prefix = format!("{}\\", win_dir.trim_end_matches('\\').to_ascii_lowercase());
            if lower.starts_with(&prefix) {
                return true;
            }
        }
        // Also match the conventional default when SystemRoot is unset.
        if lower.starts_with(r"c:\windows\") {
            return true;
        }
    }
    false
}

/// Whether an entry matches the category filter and the search query.
fn matches_filters(
    entry: &AutorunEntry,
    filter: CategoryFilter,
    q: &Query,
    hide_microsoft: bool,
    hide_windows: bool,
) -> bool {
    if let CategoryFilter::One(cat) = filter
        && entry.category != cat
    {
        return false;
    }
    if is_hidden_by_filter(entry, hide_microsoft, hide_windows) {
        return false;
    }
    if q.is_empty() {
        return true;
    }
    q.matches_any([
        entry.name.as_str(),
        entry.publisher.as_deref().unwrap_or(""),
        entry.path.as_deref().unwrap_or(""),
        entry.command.as_deref().unwrap_or(""),
        entry.location.as_str(),
        entry.description.as_deref().unwrap_or(""),
        sig_label(&entry.signature),
        category_label(entry.category),
    ])
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let ctx = ui.ctx().clone();
    let dark = ui.visuals().dark_mode;

    // Pick up a finished scan.
    if let Some(res) = app.autoruns.poll.take() {
        inspector::merge(&mut app.autoruns.rows, &mut app.autoruns.stale, res);
    }

    // Start a new scan when due.
    let now = Instant::now();
    let every = inspector::page_interval(app.shared.settings.update_speed, REFRESH_FLOOR);
    if app.autoruns.poll.due(now, every) {
        let actions = app.actions.clone();
        app.autoruns.poll.start(&ctx, "tm-autoruns", move || {
            actions.list_autoruns().map_err(|e| e.to_string())
        });
    }

    // Filter bar: category dropdown + hide checkboxes.
    ui.horizontal(|ui| {
        let filter_text = match app.autoruns.filter {
            CategoryFilter::All => i18n::tr(K::AutorunsAllCategories).to_string(),
            CategoryFilter::One(cat) => category_label(cat).to_string(),
        };
        let resp = menu::menu_button(ui, egui::Button::new(filter_text), |ui| {
            ui.set_min_width(220.0);
            if menu::item(ui, i18n::tr(K::AutorunsAllCategories)).clicked() {
                app.autoruns.filter = CategoryFilter::All;
                ui.close();
            }
            for cat in AutorunCategory::ALL {
                if menu::item(ui, category_label(cat)).clicked() {
                    app.autoruns.filter = CategoryFilter::One(cat);
                    ui.close();
                }
            }
        });
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, i18n::tr(K::ColCategory))
        });

        ui.add_space(16.0);
        let mut hide_ms = app.shared.settings.autoruns_hide_microsoft;
        if ui
            .checkbox(&mut hide_ms, i18n::tr(K::AutorunsHideMicrosoft))
            .changed()
        {
            app.shared.settings.autoruns_hide_microsoft = hide_ms;
            app.save_settings();
        }
        let mut hide_win = app.shared.settings.autoruns_hide_windows;
        if ui
            .checkbox(&mut hide_win, i18n::tr(K::AutorunsHideWindows))
            .changed()
        {
            app.shared.settings.autoruns_hide_windows = hide_win;
            app.save_settings();
        }
    });
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);

    // Clone the rows so the scroll closure below can borrow `app` mutably
    // (selection, collapsed categories, shell actions) without colliding
    // with a borrow of `app.autoruns.rows`.
    let entries: Vec<AutorunEntry> = match &app.autoruns.rows {
        None => {
            ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
            return;
        }
        Some(Err(err)) => {
            let msg = i18n::trf(K::AutorunsUnavailable, &[err]);
            ui.centered_and_justified(|ui| ui.colored_label(pal.heat_high, msg));
            return;
        }
        Some(Ok(entries)) => entries.clone(),
    };

    let q = Query::new(&app.search);
    let hide_microsoft = app.shared.settings.autoruns_hide_microsoft;
    let hide_windows = app.shared.settings.autoruns_hide_windows;
    let filter = app.autoruns.filter;

    // Group the visible entries by category, in ALL display order.
    let mut grouped: Vec<(AutorunCategory, Vec<&AutorunEntry>)> = Vec::new();
    for cat in AutorunCategory::ALL {
        let members: Vec<&AutorunEntry> = entries
            .iter()
            .filter(|e| {
                e.category == cat && matches_filters(e, filter, &q, hide_microsoft, hide_windows)
            })
            .collect();
        if !members.is_empty() {
            grouped.push((cat, members));
        }
    }

    if grouped.is_empty() {
        ui.centered_and_justified(|ui| ui.label(i18n::tr(K::NoMatches)));
        return;
    }

    let row_h = app.row_height("startup");
    egui::ScrollArea::vertical()
        .id_salt("autoruns-scroll")
        .show(ui, |ui| {
            for (cat, members) in &grouped {
                let collapsed = app.autoruns.collapsed.contains(cat);
                // Category header row: chevron + name + count.
                let header_resp = ui
                    .horizontal(|ui| {
                        let chevron_text = if collapsed { ">" } else { "v" };
                        ui.label(
                            egui::RichText::new(format!(
                                "{}  {} ({})",
                                chevron_text,
                                category_label(*cat),
                                members.len()
                            ))
                            .strong(),
                        )
                    })
                    .response
                    .interact(egui::Sense::click());
                if header_resp.clicked() {
                    app.autoruns.toggle_collapsed(*cat);
                }
                if collapsed {
                    continue;
                }

                for entry in members {
                    let selected = app.autoruns.selected.as_deref() == Some(entry.id.as_str());
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), row_h),
                        egui::Sense::click(),
                    );
                    if selected {
                        ui.painter()
                            .rect_filled(rect, 0.0, pal.accent.gamma_multiply(0.22));
                    } else if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, 0.0, pal.accent.gamma_multiply(0.10));
                    }

                    // Column layout: name | publisher | signature.
                    let sig_w = 90.0_f32;
                    let pub_w = 200.0_f32;
                    let sig_left = rect.right() - sig_w - 8.0;
                    let pub_left = sig_left - pub_w - 8.0;
                    let name_left = rect.left() + 24.0;

                    // Clip each column so long text ellipsizes instead of
                    // overflowing into the next column. The max X is clamped
                    // to the column's left edge so a very narrow window
                    // cannot invert the clip rect.
                    let name_clip = egui::Rect::from_min_max(
                        egui::pos2(name_left, rect.top()),
                        egui::pos2((pub_left - 8.0).max(name_left), rect.bottom()),
                    );
                    let pub_clip = egui::Rect::from_min_max(
                        egui::pos2(pub_left, rect.top()),
                        egui::pos2((sig_left - 8.0).max(pub_left), rect.bottom()),
                    );

                    // Name, indented under the category header, clipped.
                    ui.painter().with_clip_rect(name_clip).text(
                        egui::Pos2::new(name_left, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        &entry.name,
                        egui::FontId::proportional(13.0),
                        pal.text,
                    );

                    // Publisher, clipped to its column.
                    if let Some(publisher) = &entry.publisher {
                        ui.painter().with_clip_rect(pub_clip).text(
                            egui::Pos2::new(pub_left, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            publisher.as_str(),
                            egui::FontId::proportional(12.0),
                            pal.text_dim,
                        );
                    }
                    ui.painter().text(
                        egui::Pos2::new(sig_left, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        sig_label(&entry.signature),
                        egui::FontId::proportional(12.0),
                        sig_color(&entry.signature, &pal, dark),
                    );

                    // Tooltip: built lazily on hover so no string is allocated
                    // for rows the user is not pointing at.
                    let resp = resp.on_hover_ui(|ui| {
                        let mut parts: Vec<&str> = Vec::new();
                        if let Some(path) = &entry.path {
                            parts.push(path.as_str());
                        }
                        if let Some(cmd) = &entry.command {
                            parts.push(cmd.as_str());
                        }
                        parts.push(entry.location.as_str());
                        if let Some(desc) = &entry.description {
                            parts.push(desc.as_str());
                        }
                        ui.label(parts.join("\n"));
                    });

                    if resp.clicked() {
                        app.autoruns.selected = Some(entry.id.clone());
                    }
                    menu::context_menu_kb(&resp, false, |ui| {
                        ui.set_min_width(180.0);
                        if menu::item_enabled(
                            ui,
                            i18n::tr(K::OpenFileLocation),
                            entry.path.is_some(),
                        )
                        .clicked()
                            && let Some(path) = &entry.path
                        {
                            let actions = app.actions.clone();
                            let path = path.clone();
                            app.run_shell_action(ui.ctx(), move || {
                                actions.open_file_location(&path)
                            });
                            ui.close();
                        }
                        if menu::item_enabled(ui, i18n::tr(K::Properties), entry.path.is_some())
                            .clicked()
                            && let Some(path) = &entry.path
                        {
                            let actions = app.actions.clone();
                            let path = path.clone();
                            app.run_shell_action(ui.ctx(), move || actions.open_properties(&path));
                            ui.close();
                        }
                        if menu::item(ui, i18n::tr(K::OnlineSearch)).clicked() {
                            let url = crate::search::online_search_url(&entry.name);
                            let actions = app.actions.clone();
                            app.run_shell_action(ui.ctx(), move || actions.open_url(&url));
                            ui.close();
                        }
                    });
                }
                ui.add_space(4.0);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        category: AutorunCategory,
        name: &str,
        signature: &str,
        path: Option<&str>,
    ) -> AutorunEntry {
        AutorunEntry {
            id: format!("{}:{}", category.as_str(), name),
            category,
            name: name.to_string(),
            path: path.map(str::to_string),
            command: None,
            publisher: None,
            signature: signature.to_string(),
            enabled: true,
            location: "test".to_string(),
            description: None,
        }
    }

    #[test]
    fn hide_microsoft_filter_drops_microsoft_signed_entries() {
        let ms = entry(AutorunCategory::Logon, "ms", "Microsoft", None);
        let third_party = entry(AutorunCategory::Logon, "app", "Signed", None);
        assert!(is_hidden_by_filter(&ms, true, false));
        assert!(!is_hidden_by_filter(&ms, false, false));
        assert!(!is_hidden_by_filter(&third_party, true, false));
    }

    #[test]
    fn hide_windows_filter_drops_entries_under_the_windows_dir() {
        let win = entry(
            AutorunCategory::KnownDLLs,
            "kernel32",
            "Microsoft",
            Some(r"C:\Windows\System32\kernel32.dll"),
        );
        let vendor = entry(
            AutorunCategory::KnownDLLs,
            "vendor",
            "Signed",
            Some(r"C:\Vendor\vendor.dll"),
        );
        assert!(is_hidden_by_filter(&win, false, true));
        assert!(!is_hidden_by_filter(&win, false, false));
        assert!(!is_hidden_by_filter(&vendor, false, true));
        // No path means the Windows filter cannot apply.
        let no_path = entry(AutorunCategory::IFEO, "app.exe", "Unknown", None);
        assert!(!is_hidden_by_filter(&no_path, false, true));
    }

    #[test]
    fn hide_windows_filter_ignores_sibling_directories_of_the_windows_dir() {
        // C:\WindowsApps must not match the C:\Windows prefix; the same
        // holds for a sibling of whatever SystemRoot the machine uses.
        // Both assertions fail without the trailing backslash on the
        // SystemRoot prefix.
        let store_app = entry(
            AutorunCategory::Logon,
            "storeapp",
            "Signed",
            Some(r"C:\WindowsApps\Vendor.App\app.dll"),
        );
        assert!(!is_hidden_by_filter(&store_app, false, true));
        if let Ok(win_dir) = std::env::var("SystemRoot") {
            let sibling = format!("{}Apps\\app.dll", win_dir.trim_end_matches('\\'));
            let sibling_entry = entry(
                AutorunCategory::Logon,
                "sibling",
                "Signed",
                Some(sibling.as_str()),
            );
            assert!(!is_hidden_by_filter(&sibling_entry, false, true));
        }
    }

    #[test]
    fn category_filter_narrows_to_one_category() {
        let logon = entry(AutorunCategory::Logon, "run", "Signed", None);
        let ifeo = entry(AutorunCategory::IFEO, "app.exe", "Unknown", None);
        let q = Query::new("");
        assert!(matches_filters(
            &logon,
            CategoryFilter::All,
            &q,
            false,
            false
        ));
        assert!(matches_filters(
            &logon,
            CategoryFilter::One(AutorunCategory::Logon),
            &q,
            false,
            false
        ));
        assert!(!matches_filters(
            &logon,
            CategoryFilter::One(AutorunCategory::IFEO),
            &q,
            false,
            false
        ));
        assert!(matches_filters(
            &ifeo,
            CategoryFilter::One(AutorunCategory::IFEO),
            &q,
            false,
            false
        ));
    }

    #[test]
    fn search_matches_name_publisher_path_and_location() {
        let mut e = entry(
            AutorunCategory::Explorer,
            "My BHO",
            "Signed",
            Some(r"C:\Vendor\bho.dll"),
        );
        e.publisher = Some("Vendor Inc".to_string());
        e.location = r"HKLM\...\Browser Helper Objects".to_string();
        assert!(matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("bho"),
            false,
            false
        ));
        assert!(matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("vendor"),
            false,
            false
        ));
        assert!(matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("helper"),
            false,
            false
        ));
        assert!(!matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("zzz"),
            false,
            false
        ));
    }

    #[test]
    fn every_category_has_a_label_key() {
        // Exhaustive match: adding a category without a label fails to compile.
        for cat in AutorunCategory::ALL {
            let _ = category_label_key(cat);
        }
    }
}
