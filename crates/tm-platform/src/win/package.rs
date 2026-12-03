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

use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::Storage::Packaging::Appx::{
    GetApplicationUserModelId, GetPackageFullName, GetPackagePathByFullName,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows::core::{HSTRING, PWSTR};

/// Package full names and application ids are short; anything longer than this
/// is not one, and is reported as unknown rather than queried again.
const MAX_ID_CHARS: u32 = 1024;
/// Manifests of real packages are tens to a few hundred KiB.
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

/// The package a process runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    // SAFETY: the handle is checked, used only for the two queries below and
    // closed on every path.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let full_name = query_wide(|len, buf| GetPackageFullName(handle, len, buf));
        let app_id = full_name
            .as_ref()
            .and_then(|_| query_wide(|len, buf| GetApplicationUserModelId(handle, len, buf)));
        let _ = CloseHandle(handle);
        Some(ProcessPackage {
            full_name: full_name?,
            app_id,
        })
    }
}

/// Run a "length in, length out" string query: a size probe, then the exact
/// buffer. `None` for every failure, including "this process has no package".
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
    // `len` counts the terminating NUL.
    let text = String::from_utf16_lossy(&buffer[..(len as usize).saturating_sub(1)]);
    (!text.is_empty()).then_some(text)
}

static NAMES: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

/// Localized display name of the application `package` runs, cached per
/// application (a package's manifest and resources do not change while it is
/// installed under this full name).
pub fn app_display_name(package: &ProcessPackage) -> Option<String> {
    let app_id = package.app_id.as_deref()?;
    let key = format!("{}|{app_id}", package.full_name);
    if let Some(cached) = tm_core::sync::lock(&NAMES)
        .as_ref()
        .and_then(|names| names.get(&key))
    {
        return cached.clone();
    }
    let resolved = resolve_app_display_name(&package.full_name, app_id);
    tm_core::sync::lock(&NAMES)
        .get_or_insert_with(HashMap::new)
        .insert(key, resolved.clone());
    resolved
}

fn resolve_app_display_name(full_name: &str, app_id: &str) -> Option<String> {
    let application = app_id.rsplit_once('!').map(|(_, id)| id)?;
    let manifest = package_path(full_name)?.join("AppxManifest.xml");
    let file = std::fs::File::open(&manifest).ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(
        &mut std::io::Read::take(file, MAX_MANIFEST_BYTES),
        &mut text,
    )
    .ok()?;
    let raw = manifest_app_display_name(&text, application)?;
    resolve_display_string(full_name, &raw)
}

fn package_path(full_name: &str) -> Option<PathBuf> {
    let name = HSTRING::from(full_name);
    let path = query_wide(|len, buf| unsafe { GetPackagePathByFullName(&name, len, buf) })?;
    Some(PathBuf::from(path))
}

/// The `DisplayName` the manifest declares for `application`'s visual
/// elements. Deliberately NOT the package's `<Properties><DisplayName>`: one
/// package can host many applications, and that name ("Windows Feature
/// Experience Pack") would land on Search, Start's input host and the rest.
pub(crate) fn manifest_app_display_name(manifest: &str, application: &str) -> Option<String> {
    // A byte-order mark is legal in front of the declaration.
    let doc = roxmltree::Document::parse(manifest.trim_start_matches('\u{feff}')).ok()?;
    let app = doc.descendants().find(|node| {
        node.tag_name().name() == "Application" && node.attribute("Id") == Some(application)
    })?;
    app.descendants()
        .find(|node| node.tag_name().name() == "VisualElements")
        .and_then(|visual| visual.attribute("DisplayName"))
        .map(str::to_owned)
        .filter(|name| !name.trim().is_empty())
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
      <uap:VisualElements DisplayName="Notepad&#43;&#43;" AppListEntry="none"/>
    </Application>
    <Application Id="Bare" Executable="bare.exe"/>
  </Applications>
</Package>"#;

    #[test]
    fn the_application_of_the_process_names_it_not_the_package() {
        assert_eq!(
            manifest_app_display_name(MANIFEST, "InputApp").as_deref(),
            Some("ms-resource:AppDisplayName")
        );
        // Entities are decoded: the literal is what the user reads.
        assert_eq!(
            manifest_app_display_name(MANIFEST, "NotepadPlusPlus").as_deref(),
            Some("Notepad++")
        );
        // No visual elements and an unknown id stay unknown; the package-wide
        // name would put "Feature Experience Pack" on Search's helpers.
        assert_eq!(manifest_app_display_name(MANIFEST, "Bare"), None);
        assert_eq!(manifest_app_display_name(MANIFEST, "Missing"), None);
        assert_eq!(manifest_app_display_name("<not xml", "InputApp"), None);
        let with_bom = format!("\u{feff}{MANIFEST}");
        assert_eq!(
            manifest_app_display_name(&with_bom, "NotepadPlusPlus").as_deref(),
            Some("Notepad++")
        );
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
