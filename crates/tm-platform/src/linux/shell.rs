//! Linux shell integration through `org.freedesktop.FileManager1` (when
//! available) with `xdg-open` fallback, without command interpolation.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use tm_core::error::{Result, TmError};

use super::launch;

pub(super) fn open_file_location(path: &str) -> Result<()> {
    let path = existing_absolute_path(path, "open file location")?;
    #[cfg(feature = "dbus")]
    if call_file_manager1("ShowItems", &path).is_ok() {
        return Ok(());
    }
    let target = containing_directory(&path);
    spawn_xdg_open(target.as_os_str())
}

/// Ask `org.freedesktop.FileManager1` to open the item's properties dialog;
/// if D-Bus is unavailable or the desktop file manager does not implement it,
/// fall back to opening the containing directory via `xdg-open`.
pub(super) fn open_properties(path: &str) -> Result<()> {
    let path = existing_absolute_path(path, "open properties")?;
    #[cfg(feature = "dbus")]
    if call_file_manager1("ShowItemProperties", &path).is_ok() {
        return Ok(());
    }
    let target = containing_directory(&path);
    spawn_xdg_open(target.as_os_str())
}

#[cfg(any(feature = "dbus", test))]
fn file_path_to_uri(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.contains(&0) {
        return None;
    }
    let mut uri = String::with_capacity("file://".len() + bytes.len());
    uri.push_str("file://");
    for &b in bytes {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/');
        if unreserved {
            uri.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(uri, "%{b:02X}");
        }
    }
    Some(uri)
}

#[cfg(feature = "dbus")]
fn call_file_manager1(method: &str, path: &Path) -> std::result::Result<(), ()> {
    use std::sync::mpsc;
    use std::time::Duration;

    let uri = file_path_to_uri(path).ok_or(())?;
    let method = method.to_owned();
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("tm-filemanager1".into())
        .spawn(move || {
            let res: zbus::Result<()> = zbus::block_on(async {
                let conn = zbus::Connection::session().await?;
                conn.call_method(
                    Some("org.freedesktop.FileManager1"),
                    "/org/freedesktop/FileManager1",
                    Some("org.freedesktop.FileManager1"),
                    method.as_str(),
                    &(vec![uri], ""),
                )
                .await?;
                Ok(())
            });
            let _ = tx.send(res.is_ok());
        });
    if spawned.is_err() {
        return Err(());
    }
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(true) => Ok(()),
        _ => Err(()),
    }
}

pub(super) fn open_url(url: &str) -> Result<()> {
    validate_http_url(url).map_err(|error| TmError::platform("open URL", error))?;
    spawn_xdg_open(OsStr::new(url))
}

fn validate_http_url(url: &str) -> std::result::Result<(), &'static str> {
    if url.contains('\0') {
        return Err("URL contains NUL");
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("only http:// and https:// URLs are supported");
    }
    Ok(())
}

fn spawn_xdg_open(target: &OsStr) -> Result<()> {
    launch::spawn_detached_reaped(OsStr::new("xdg-open"), &[target.to_os_string()], &[])
        .map_err(|error| TmError::platform("xdg-open", error.to_string()))
}

fn existing_absolute_path(path: &str, context: &'static str) -> Result<PathBuf> {
    if path.contains('\0') {
        return Err(TmError::platform(context, "path contains NUL"));
    }
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(TmError::platform(context, "path is not absolute"));
    }
    std::fs::metadata(&path).map_err(|error| TmError::platform(context, error.to_string()))?;
    Ok(path)
}

fn containing_directory(path: &Path) -> &Path {
    if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_paths_must_be_absolute_and_cannot_contain_nul() {
        assert!(existing_absolute_path("relative/path", "test").is_err());
        assert!(existing_absolute_path("/tmp/bad\0name", "test").is_err());
    }

    #[test]
    fn file_locations_open_the_containing_directory() {
        let path = Path::new("/tmp/example.txt");
        assert_eq!(containing_directory(path), Path::new("/tmp"));
    }

    #[test]
    fn only_http_urls_are_forwarded_to_xdg_open() {
        assert!(validate_http_url("https://example.invalid/path").is_ok());
        assert!(validate_http_url("HTTP://example.invalid").is_ok());
        assert!(validate_http_url("file:///tmp/secret").is_err());
        assert!(validate_http_url("custom-scheme:payload").is_err());
        assert!(validate_http_url("https://bad\0url").is_err());
    }

    #[test]
    fn file_path_to_uri_encodes_special_bytes_and_rejects_relative() {
        assert_eq!(file_path_to_uri(Path::new("relative/file")), None);
        assert_eq!(
            file_path_to_uri(Path::new("/usr/bin/taskman")).as_deref(),
            Some("file:///usr/bin/taskman")
        );
        assert_eq!(
            file_path_to_uri(Path::new("/tmp/My App #1%20/bin")).as_deref(),
            Some("file:///tmp/My%20App%20%231%2520/bin")
        );
    }
}
