//! Package identity of a process, and the application name native Task Manager
//! shows for it.
//!
//! A process started from an MSIX package — a Store app, a system app such as
//! Search or Start, or a desktop program's *sparse* package that only exists to
//! give its File Explorer context-menu handler an identity — runs with that
//! package's identity, and every child it starts inherits it. The identity is
//! therefore what ties a `dllhost.exe` COM surrogate to "Notepad++", and
//! SearchHost's six WebView2 renderers to "Search": the image names say
//! nothing of the kind.
//!
//! The name is the one the package declares for the application the process
//! runs (`<Application Id=…><VisualElements DisplayName=…>`), resolved through
//! the package's own resource index into the user's display language. A name
//! that cannot be resolved stays unknown; it is never made up from the package
//! id.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::Storage::Packaging::Appx::{
    GetApplicationUserModelId, GetPackageFullName, GetPackagePathByFullName,
};
use windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows::core::{HSTRING, PWSTR};

use super::win32::{RawWin32, handle::open_process};

/// Package full names and application ids are short; anything longer than this
/// is not one, and is reported as unknown rather than queried again.
const MAX_ID_CHARS: u32 = 1024;
/// Manifests of real packages are tens to a few hundred KiB.
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

/// The package a process runs under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProcessPackage {
    /// `GetPackageFullName`, e.g. `NotepadPlusPlus_1.0.0.0_neutral__2247w0b46hfww`.
    pub full_name: String,
    /// `GetApplicationUserModelId`, e.g. `NotepadPlusPlus_2247w0b46hfww!NotepadPlusPlus`,
    /// when the process runs a declared application of the package.
    pub app_id: Option<String>,
}

/// The package identity of `pid`, or `None` for an unpackaged process and for
/// one this token cannot open.
pub fn process_package(pid: u32) -> Option<ProcessPackage> {
    let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid).ok()?;
    // SAFETY: `query_wide` passes a buffer of the length it announces.
    let full_name = query_wide(|len, buf| unsafe { GetPackageFullName(process.raw(), len, buf) })?;
    // SAFETY: as above.
    let app_id =
        query_wide(|len, buf| unsafe { GetApplicationUserModelId(process.raw(), len, buf) });
    Some(ProcessPackage { full_name, app_id })
}

/// Run a "length in, length out" string query: a size probe, then the exact
/// buffer. `None` for every failure, including "this process has no package".
///
/// The buffer passed to `query` always has the length passed with it.
fn query_wide(mut query: impl FnMut(*mut u32, Option<PWSTR>) -> WIN32_ERROR) -> Option<String> {
    let mut len = 0u32;
    let status = query(&mut len, None);
    if status != ERROR_INSUFFICIENT_BUFFER || len == 0 || len > MAX_ID_CHARS {
        return None;
    }
    let mut buffer = vec![0u16; len as usize];
    if query(&mut len, Some(PWSTR(buffer.as_mut_ptr()))) != ERROR_SUCCESS {
        return None;
    }
    let text = super::win32::from_wide(&buffer);
    (!text.is_empty()).then_some(text)
}

/// What a packaged application shows of itself: its name and its logo. Either
/// may be unknown; neither is ever made up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppVisuals {
    pub name: Option<String>,
    pub logo: Option<tm_core::model::PackageLogo>,
}

static APPS: Mutex<Option<HashMap<String, AppVisuals>>> = Mutex::new(None);

/// Localized display name and logo of the application `package` runs, cached
/// per application (a package's manifest, resources and files do not change
/// while it is installed under this full name).
pub fn app_visuals(package: &ProcessPackage) -> AppVisuals {
    let Some(app_id) = package.app_id.as_deref() else {
        return AppVisuals::default();
    };
    let key = format!("{}|{app_id}", package.full_name);
    if let Some(cached) = tm_core::sync::lock(&APPS)
        .as_ref()
        .and_then(|apps| apps.get(&key))
    {
        return cached.clone();
    }
    let resolved = resolve_app_visuals(&package.full_name, app_id);
    tm_core::sync::lock(&APPS)
        .get_or_insert_with(HashMap::new)
        .insert(key, resolved.clone());
    resolved
}

fn resolve_app_visuals(full_name: &str, app_id: &str) -> AppVisuals {
    let Some(application) = app_id.rsplit_once('!').map(|(_, id)| id) else {
        return AppVisuals::default();
    };
    let Some(root) = package_path(full_name) else {
        return AppVisuals::default();
    };
    let Some(text) = read_manifest(&root.join("AppxManifest.xml")) else {
        return AppVisuals::default();
    };
    let Some(app) = manifest_app(&text, application) else {
        return AppVisuals::default();
    };
    AppVisuals {
        name: app
            .display_name
            .and_then(|raw| resolve_display_string(full_name, &raw)),
        logo: app.logo.and_then(|relative| resolve_logo(&root, &relative)),
    }
}

fn read_manifest(path: &std::path::Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(
        &mut std::io::Read::take(file, MAX_MANIFEST_BYTES),
        &mut text,
    )
    .ok()?;
    Some(text)
}

fn package_path(full_name: &str) -> Option<PathBuf> {
    let name = HSTRING::from(full_name);
    // SAFETY: `query_wide` passes a buffer of the length it announces.
    let path = query_wide(|len, buf| unsafe { GetPackagePathByFullName(&name, len, buf) })?;
    Some(PathBuf::from(path))
}

/// What the manifest declares for one application's visual elements.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ManifestApp {
    /// `DisplayName`: a literal or an `ms-resource:` reference.
    pub display_name: Option<String>,
    /// `Square44x44Logo`: a path relative to the package root, naming the
    /// unqualified file the qualified variants on disk are derived from.
    pub logo: Option<String>,
}

/// The visual elements the manifest declares for `application`. Deliberately
/// NOT the package's `<Properties>`: one package can host many applications,
/// and that name ("Windows Feature Experience Pack") would land on Search,
/// Start's input host and the rest.
pub(crate) fn manifest_app(manifest: &str, application: &str) -> Option<ManifestApp> {
    // A byte-order mark is legal in front of the declaration.
    let doc = roxmltree::Document::parse(manifest.trim_start_matches('\u{feff}')).ok()?;
    let app = doc.descendants().find(|node| {
        node.tag_name().name() == "Application" && node.attribute("Id") == Some(application)
    })?;
    let Some(visual) = app
        .descendants()
        .find(|node| node.tag_name().name() == "VisualElements")
    else {
        return Some(ManifestApp::default());
    };
    let attribute = |name: &str| {
        visual
            .attribute(name)
            .map(str::to_owned)
            .filter(|value| !value.trim().is_empty())
    };
    Some(ManifestApp {
        display_name: attribute("DisplayName"),
        logo: attribute("Square44x44Logo"),
    })
}

/// The application's logo files, from its manifest path.
///
/// The manifest names `Assets\AppList.png`, but a package ships qualified
/// variants of it (`AppList.targetsize-32_altform-unplated.png`, `…scale-200.png`)
/// and often no file under the plain name at all; the shell picks among them.
/// A resource-reference logo, or one whose folder cannot be read, stays
/// unknown and the row keeps its image's icon.
fn resolve_logo(root: &std::path::Path, relative: &str) -> Option<tm_core::model::PackageLogo> {
    if relative.starts_with("ms-resource:") {
        return None;
    }
    let declared = root.join(relative.replace('/', "\\"));
    let folder = declared.parent()?;
    let file = declared.file_name()?.to_str()?;
    let names: Vec<String> = std::fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    let dark = pick_logo_variant(file, &names, false)?;
    let light = pick_logo_variant(file, &names, true).unwrap_or_else(|| dark.clone());
    let full = |name: String| folder.join(name).to_string_lossy().into_owned();
    Some(tm_core::model::PackageLogo {
        dark: full(dark),
        light: full(light),
    })
}

/// Edge, in pixels, the logo is picked for: the size the process lists'
/// shell icons are extracted at.
const LOGO_EDGE: u32 = 32;
/// `Square44x44Logo` is 44 px at `scale-100`.
const LOGO_BASE_EDGE: u32 = 44;

/// The file among `names` that shows `declared` (`AppList.png`) best in a
/// process list on a dark (`light == false`) or light background.
///
/// Preference, as the taskbar and Start pick it: an *unplated* variant (drawn
/// for a transparent background; `lightunplated` for a light one), then a
/// plated `targetsize` variant, then a `scale` variant, then the plain file.
/// Within one kind the smallest image at least [`LOGO_EDGE`] wide wins, else
/// the largest. High-contrast variants, other alternate forms and the other
/// theme's files are never picked. Case-insensitive, like the file system.
pub(crate) fn pick_logo_variant(declared: &str, names: &[String], light: bool) -> Option<String> {
    let (stem, extension) = declared.rsplit_once('.')?;
    let stem = stem.to_ascii_lowercase();
    let extension = extension.to_ascii_lowercase();
    // Lower rank wins; then (not large enough, distance to the target edge).
    let mut best: Option<((u8, bool, u32), &String)> = None;
    for name in names {
        let lower = name.to_ascii_lowercase();
        let Some(rest) = lower
            .strip_prefix(&stem)
            .and_then(|rest| rest.strip_suffix(&extension))
            .and_then(|rest| rest.strip_suffix('.'))
        else {
            continue;
        };
        let qualifiers = if rest.is_empty() {
            ""
        } else if let Some(qualifiers) = rest.strip_prefix('.') {
            qualifiers
        } else {
            continue;
        };
        let Some((rank, edge)) = variant_rank(qualifiers, light) else {
            continue;
        };
        let size_key = match edge {
            Some(edge) if edge >= LOGO_EDGE => (false, edge - LOGO_EDGE),
            Some(edge) => (true, LOGO_EDGE - edge),
            None => (false, u32::MAX),
        };
        let key = (rank, size_key.0, size_key.1);
        if best.as_ref().is_none_or(|(current, _)| key < *current) {
            best = Some((key, name));
        }
    }
    best.map(|(_, name)| name.clone())
}

/// Rank and pixel edge of one qualifier list (`targetsize-32_altform-unplated`),
/// or `None` when the variant is not for this theme or not a normal-contrast
/// logo at all.
fn variant_rank(qualifiers: &str, light: bool) -> Option<(u8, Option<u32>)> {
    let mut target = None;
    let mut scale = None;
    let mut unplated = false;
    let mut light_unplated = false;
    for qualifier in qualifiers.split('_').filter(|q| !q.is_empty()) {
        let (name, value) = qualifier.split_once('-')?;
        match (name, value) {
            ("targetsize", size) => target = Some(size.parse::<u32>().ok()?),
            ("scale", percent) => scale = Some(percent.parse::<u32>().ok()?),
            ("altform", "unplated") => unplated = true,
            ("altform", "lightunplated") => light_unplated = true,
            ("contrast", "standard") => {}
            ("theme", "dark") if !light => {}
            ("theme", "light") if light => {}
            _ => return None,
        }
    }
    if light_unplated && !light {
        return None;
    }
    let edge = target.or_else(|| scale.map(|percent| LOGO_BASE_EDGE * percent / 100));
    let rank = match (target, scale) {
        _ if light_unplated => 0,
        (Some(_), _) if unplated => 1,
        (Some(_), _) => 2,
        (None, Some(_)) => 3,
        (None, None) => 4,
    };
    Some((rank, edge))
}

/// A manifest display string as the user reads it: a literal is itself, an
/// `ms-resource:` reference is looked up in the package's resource index.
fn resolve_display_string(full_name: &str, raw: &str) -> Option<String> {
    let Some(reference) = raw.strip_prefix("ms-resource:") else {
        return Some(raw.to_owned());
    };
    let package_name = full_name
        .split('_')
        .next()
        .filter(|name| !name.is_empty())?;
    resource_candidates(package_name, reference)
        .into_iter()
        .find_map(|uri| load_indirect(&format!("@{{{full_name}?{uri}}}")))
}

/// The resource URIs an `ms-resource:` reference can mean, most specific first.
///
/// A bare key (`AppName`) lives in the default `Resources` map. A key with a
/// path (`Cortana.UI/Resources/TileDisplayName`,
/// `StartMenuExperienceHost/AppName/Text`) usually names its own map, but some
/// packages write it relative to `Resources` (`AppName/Text`), so both are
/// tried. A reference that is already absolute is used as written.
pub(crate) fn resource_candidates(package_name: &str, reference: &str) -> Vec<String> {
    if reference.starts_with("//") {
        return vec![format!("ms-resource:{reference}")];
    }
    if let Some(rooted) = reference.strip_prefix('/') {
        return vec![format!("ms-resource://{package_name}/{rooted}")];
    }
    let mut out = Vec::with_capacity(2);
    if reference.contains('/') {
        out.push(format!("ms-resource://{package_name}/{reference}"));
    }
    out.push(format!(
        "ms-resource://{package_name}/Resources/{reference}"
    ));
    out
}

/// The text a reference like `@file.dll,-100` stands for.
pub(super) fn indirect_text(source: &str) -> Option<String> {
    load_indirect(source)
}

fn load_indirect(source: &str) -> Option<String> {
    let source = HSTRING::from(source);
    let mut buffer = vec![0u16; 512];
    // SAFETY: the source is NUL-terminated and the output slice carries its
    // own length; the reserved pointer must be null.
    unsafe { SHLoadIndirectString(&source, &mut buffer, None) }.ok()?;
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..end]);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
  <Properties><DisplayName>ms-resource:ProductPkgDisplayName</DisplayName></Properties>
  <Applications>
    <Application Id="InputApp" Executable="TextInputHost.exe">
      <uap:VisualElements DisplayName="ms-resource:AppDisplayName" AppListEntry="none"/>
    </Application>
    <Application Id="NotepadPlusPlus" Executable="notepad++.exe">
      <uap:VisualElements DisplayName="Notepad&#43;&#43;" Square44x44Logo="Assets\AppList.png" AppListEntry="none"/>
    </Application>
    <Application Id="Bare" Executable="bare.exe"/>
  </Applications>
</Package>"#;

    #[test]
    fn the_application_of_the_process_names_it_not_the_package() {
        let name = |manifest: &str, app: &str| manifest_app(manifest, app)?.display_name;
        assert_eq!(
            name(MANIFEST, "InputApp").as_deref(),
            Some("ms-resource:AppDisplayName")
        );
        // Entities are decoded: the literal is what the user reads.
        assert_eq!(
            name(MANIFEST, "NotepadPlusPlus").as_deref(),
            Some("Notepad++")
        );
        // No visual elements and an unknown id stay unknown; the package-wide
        // name would put "Feature Experience Pack" on Search's helpers.
        assert_eq!(name(MANIFEST, "Bare"), None);
        assert_eq!(name(MANIFEST, "Missing"), None);
        assert_eq!(name("<not xml", "InputApp"), None);
        let with_bom = format!("\u{feff}{MANIFEST}");
        assert_eq!(
            name(&with_bom, "NotepadPlusPlus").as_deref(),
            Some("Notepad++")
        );
    }

    #[test]
    fn the_logo_is_the_applications_own() {
        let logo = |app: &str| manifest_app(MANIFEST, app)?.logo;
        assert_eq!(
            logo("NotepadPlusPlus").as_deref(),
            Some(r"Assets\AppList.png")
        );
        assert_eq!(logo("InputApp"), None);
        assert_eq!(logo("Bare"), None);
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_unplated_logo_for_the_list_size_and_theme_is_picked() {
        // WhatsApp's set, abridged.
        let shipped = names(&[
            "AppList.scale-200.png",
            "AppList.scale-200_altform-colorful_theme-light.png",
            "AppList.targetsize-16_altform-unplated.png",
            "AppList.targetsize-24_altform-unplated.png",
            "AppList.targetsize-32_altform-lightunplated.png",
            "AppList.targetsize-32_altform-unplated.png",
            "AppList.targetsize-32.png",
            "AppList.targetsize-48_altform-unplated.png",
            "AppList.targetsize-256_altform-unplated.png",
            "AppList.targetsize-32_altform-unplated_contrast-black.png",
            "Other.targetsize-32_altform-unplated.png",
            "AppListX.png",
        ]);
        assert_eq!(
            pick_logo_variant("AppList.png", &shipped, false).as_deref(),
            Some("AppList.targetsize-32_altform-unplated.png")
        );
        assert_eq!(
            pick_logo_variant("AppList.png", &shipped, true).as_deref(),
            Some("AppList.targetsize-32_altform-lightunplated.png")
        );
        // Case-insensitive, like the file system.
        assert_eq!(
            pick_logo_variant("applist.PNG", &shipped, false).as_deref(),
            Some("AppList.targetsize-32_altform-unplated.png")
        );
    }

    #[test]
    fn the_logo_falls_back_to_larger_then_smaller_then_scaled_then_plain() {
        // No 32: the next larger beats a smaller one.
        let sizes = names(&[
            "L.targetsize-24_altform-unplated.png",
            "L.targetsize-48_altform-unplated.png",
            "L.targetsize-256_altform-unplated.png",
        ]);
        assert_eq!(
            pick_logo_variant("L.png", &sizes, false).as_deref(),
            Some("L.targetsize-48_altform-unplated.png")
        );
        // Without a light variant, light uses the unplated one.
        assert_eq!(
            pick_logo_variant("L.png", &sizes, true).as_deref(),
            Some("L.targetsize-48_altform-unplated.png")
        );
        // Only smaller ones: the largest of them.
        let small = names(&["L.targetsize-16.png", "L.targetsize-24.png"]);
        assert_eq!(
            pick_logo_variant("L.png", &small, false).as_deref(),
            Some("L.targetsize-24.png")
        );
        // Scale variants: scale-100 is 44 px, the smallest large enough.
        let scaled = names(&["L.scale-200.png", "L.scale-100.png", "L.png"]);
        assert_eq!(
            pick_logo_variant("L.png", &scaled, false).as_deref(),
            Some("L.scale-100.png")
        );
        // The Windows feature pack ships the plain name only.
        assert_eq!(
            pick_logo_variant("L.png", &names(&["L.png"]), true).as_deref(),
            Some("L.png")
        );
        // High contrast only, or nothing at all: no logo.
        let contrast = names(&[
            "L.scale-100_contrast-black.png",
            "L.targetsize-32_altform-colorful.png",
        ]);
        assert_eq!(pick_logo_variant("L.png", &contrast, false), None);
        assert_eq!(pick_logo_variant("L.png", &[], false), None);
        assert_eq!(pick_logo_variant("no-extension", &scaled, false), None);
    }

    #[test]
    fn resource_references_try_their_own_map_before_the_default_one() {
        assert_eq!(
            resource_candidates("Microsoft.WindowsTerminal", "AppName"),
            ["ms-resource://Microsoft.WindowsTerminal/Resources/AppName"]
        );
        assert_eq!(
            resource_candidates(
                "MicrosoftWindows.Client.CBS",
                "Cortana.UI/Resources/TileDisplayName"
            ),
            [
                "ms-resource://MicrosoftWindows.Client.CBS/Cortana.UI/Resources/TileDisplayName",
                "ms-resource://MicrosoftWindows.Client.CBS/Resources/Cortana.UI/Resources/TileDisplayName",
            ]
        );
        assert_eq!(
            resource_candidates("Pkg", "/Strings/Name"),
            ["ms-resource://Pkg/Strings/Name"]
        );
        assert_eq!(
            resource_candidates("Pkg", "//Other/Resources/Name"),
            ["ms-resource://Other/Resources/Name"]
        );
    }

    #[test]
    fn a_literal_display_string_needs_no_lookup() {
        assert_eq!(
            resolve_display_string("Pkg_1.0.0.0_x64__abc", "WhatsApp").as_deref(),
            Some("WhatsApp")
        );
    }

    #[test]
    fn this_test_process_has_no_package() {
        // `cargo test` runs unpackaged: a package here would be a misread of
        // the "no package" status as an identity.
        assert_eq!(process_package(std::process::id()), None);
    }
}
