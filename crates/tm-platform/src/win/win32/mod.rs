//! The reviewed boundary between TaskMan and Win32.
//!
//! The `windows` crate marks every function `unsafe`, including the many that
//! cannot corrupt memory whatever they are given. Wrapping each call site in
//! its own `unsafe` block hides the calls that do need an argument for their
//! soundness. This module separates the two:
//!
//! * [`api`]: functions without a memory-safety precondition, as safe
//!   functions under their Win32 names.
//! * [`handle`]: kernel handles that close themselves, and the calls that
//!   create them.
//! * [`buffer`]: aligned byte buffers whose contents are read back as Win32
//!   structures with the alignment and the bounds checked.
//! * [`file`]: moves, final paths and device names.
//! * [`info`]: queries that fill one fixed-size structure.
//! * [`security`]: SIDs, tokens and security descriptors.
//! * [`registry`]: registry values.
//! * [`scm`]: service-manager handles and queries.
//! * [`module`]: system DLLs, loaded from System32 only.
//! * [`memory`]: regions, reads and image views of another process.
//! * [`pipe`]: the server end of a named pipe, with time limits.
//! * [`window`]: windows, messages, enumerations and event hooks.
//! * [`gdi`]: bitmaps, icons and regions that free themselves.
//! * [`com`]: COM apartments and object creation.
//!
//! New code should call these instead of `windows` directly where one fits. A
//! function belongs into [`api`] only if NO argument value can make it read or
//! write memory out of bounds, call an arbitrary address or free something
//! that is still referenced. That excludes raw pointers and callbacks, structs
//! that carry their own size, window messages (their parameters can be
//! pointers), `DestroyWindow`, and `CloseHandle`, which would let a safe caller
//! close somebody else's handle.

pub mod api;
pub mod buffer;
pub mod com;
pub mod file;
pub mod gdi;
pub mod handle;
pub mod info;
pub mod memory;
pub mod module;
pub mod pipe;
pub mod registry;
pub mod scm;
pub mod security;
pub mod window;
pub mod winsock;
pub mod wmi;

pub use buffer::{AlignedBuf, Pod};
pub use handle::{OwnedHandle, RawWin32};

/// NUL-terminated UTF-16 copy of `text` for a `PCWSTR` argument.
///
/// An interior NUL ends the string for Windows, as it always has for the
/// callers of this function.
pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// The text of a fixed-size, NUL-padded UTF-16 field.
pub fn from_wide(units: &[u16]) -> String {
    let end = units.iter().position(|unit| *unit == 0);
    String::from_utf16_lossy(&units[..end.unwrap_or(units.len())])
}
