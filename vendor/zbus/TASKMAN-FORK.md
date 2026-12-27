# TaskMan fork of zbus

This directory is [`zbus`](https://github.com/z-galaxy/zbus) **5.19.0** from crates.io without its
examples, benches and tests, reached only through `[patch.crates-io]` in the root `Cargo.toml`.
AccessKit's Linux adapter and `atspi` are its only users. TaskMan's own D-Bus code uses `zbus` 6.

## Why

RUSTSEC-2026-0724: a message with a header field that `zbus` does not know ends the connection. Any
program that may send TaskMan a message on the accessibility bus could so cut it off from screen
readers. An unknown flag has the same effect in 5.x. Upstream fixed both in 6.x only, and
AccessKit has no release for `zbus` 6 yet
([AccessKit #881](https://github.com/AccessKit/accesskit/issues/881),
[atspi #391](https://github.com/odilia-app/atspi/pull/391)).

## The change

`grep -rn "TaskMan fork" src tests` finds every place.

- `src/message/unknown_fields.rs` (new): finds the known fields by skipping the values of unknown
  ones byte by byte, after `skip_value` of 6.9.0. Decoding and discarding them is not enough. It
  fails for values that a bus passes on, such as 32 nested structures or the handle of a missing
  file descriptor, and a failure ends the connection.
- `src/message/fields.rs`: `Fields::read` decodes as before and only takes that path if it fails, so
  nothing changes for other messages.
- `src/message/header.rs`: unknown flags are dropped.
- `tests/unknown_fields.rs` (new): both cases over a socket.

Decoding a `Header` through serde still refuses unknown fields. Nothing here does that.

## Checking and removing it

`build.py --check` runs its tests; the Linux job of the CI runs the socket test. The
crate has no registry source any more, so **`cargo audit` does not report advisories for it**: check
new ones for `zbus` 5 by hand. Delete this directory, its `[patch.crates-io]` entry, `exclude`,
the `build.py` commands and the CI step once `cargo tree --target all -i zbus@5` finds nothing.
