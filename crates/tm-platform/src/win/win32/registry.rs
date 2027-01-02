//! Registry access through Microsoft's `windows-registry` crate, plus the few
//! rules TaskMan's own values share.

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::core::{Error, Result};
pub use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE, Type, USERS, Value};

/// A `REG_SZ` value longer than this was not written by TaskMan or for it.
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// What a value that should hold text holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    /// The value or its key does not exist.
    Absent,
    /// Something that is not well-formed `REG_SZ` text, or that this token may
    /// not read. The caller must not treat it as absent.
    Unreadable,
    Text(String),
}

/// Whether an operation failed because the key or the value does not exist.
pub fn is_missing(error: &Error) -> bool {
    error.code() == ERROR_FILE_NOT_FOUND.to_hresult()
}

/// The text of value `name` in the key at `path`.
pub fn text(root: &Key, path: &str, name: &str) -> Text {
    match root.open(path).and_then(|key| key.get_value(name)) {
        Err(error) if is_missing(&error) => Text::Absent,
        Ok(value) if is_well_formed_text(&value) => Text::Text(decode(&value)),
        _ => Text::Unreadable,
    }
}

fn is_well_formed_text(value: &Value) -> bool {
    value.ty() == Type::String
        && (2..=MAX_TEXT_BYTES).contains(&value.len())
        && value.len().is_multiple_of(2)
}

/// The UTF-16 text in `bytes` up to the first NUL. An odd last byte is ignored.
pub fn decode(bytes: &[u8]) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|pair| u16::from_le_bytes(*pair));
    super::from_wide(&units.collect::<Vec<_>>())
}

/// A `REG_DWORD` value, or `None` for any other type and when it is missing.
pub fn dword(root: &Key, path: &str, name: &str) -> Option<u32> {
    let value = root.open(path).ok()?.get_value(name).ok()?;
    let bytes = (value.ty() == Type::U32).then_some(&*value)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// A `REG_QWORD` value, or `None` for any other type and when it is missing.
pub fn qword(root: &Key, path: &str, name: &str) -> Option<u64> {
    let value = root.open(path).ok()?.get_value(name).ok()?;
    let bytes = (value.ty() == Type::U64).then_some(&*value)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// A `REG_BINARY` value, or `None` for any other type and when it is missing.
pub fn bytes(root: &Key, path: &str, name: &str) -> Option<Vec<u8>> {
    let value = root.open(path).ok()?.get_value(name).ok()?;
    (value.ty() == Type::Bytes).then(|| value.to_vec())
}

/// Delete a value. One that does not exist is already deleted.
pub fn remove_value(key: &Key, name: &str) -> Result<()> {
    match key.remove_value(name) {
        Err(error) if !is_missing(&error) => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_by_type_and_absence_is_not_an_error() {
        if crate::in_agent_sandbox() {
            eprintln!("skipping: requires registry/token access denied by agent sandbox");
            return;
        }
        let path = format!(r"Software\TaskManTest-registry-{}", std::process::id());
        let key = CURRENT_USER
            .options()
            .read()
            .write()
            .create()
            .volatile()
            .open(&path)
            .expect("test key");
        let read = |name: &str| text(CURRENT_USER, &path, name);
        let results = (|| -> Result<_> {
            key.set_string("text", "a b")?;
            key.set_u32("number", 7)?;
            key.set_bytes("bytes", Type::Bytes, &[65, 0, 0, 0])?;
            Ok((
                read("text"),
                read("number"),
                read("bytes"),
                read("missing"),
                dword(CURRENT_USER, &path, "number"),
                dword(CURRENT_USER, &path, "text"),
                remove_value(&key, "text").is_ok(),
                remove_value(&key, "text").is_ok(),
                read("text"),
            ))
        })();
        drop(key);
        let _ = CURRENT_USER.remove_tree(&path);
        assert_eq!(
            results.expect("registry access"),
            (
                Text::Text("a b".into()),
                Text::Unreadable,
                Text::Unreadable,
                Text::Absent,
                Some(7),
                None,
                true,
                true,
                Text::Absent,
            )
        );
        assert_eq!(read("text"), Text::Absent, "the whole key is gone");
    }

    #[test]
    fn text_ends_at_the_first_nul_and_ignores_half_a_unit() {
        assert_eq!(decode(b"a\0b\0\0\0c\0"), "ab");
        assert_eq!(decode(b"a\0b"), "a");
        assert_eq!(decode(b""), "");
    }

    #[test]
    fn qword_reads_only_u64_values() {
        if crate::in_agent_sandbox() {
            eprintln!("skipping: requires registry/token access denied by agent sandbox");
            return;
        }
        let path = format!(
            r"Software\TaskManTest-registry-qword-{}",
            std::process::id()
        );
        let key = CURRENT_USER
            .options()
            .read()
            .write()
            .create()
            .volatile()
            .open(&path)
            .expect("test key");
        let results = (|| -> Result<_> {
            key.set_u64("qword", 0x1122_3344_5566_7788)?;
            key.set_u32("dword", 7)?;
            Ok((
                qword(CURRENT_USER, &path, "qword"),
                qword(CURRENT_USER, &path, "dword"),
                qword(CURRENT_USER, &path, "missing"),
            ))
        })();
        drop(key);
        let _ = CURRENT_USER.remove_tree(&path);
        assert_eq!(
            results.expect("registry access"),
            (Some(0x1122_3344_5566_7788), None, None)
        );
    }
}
