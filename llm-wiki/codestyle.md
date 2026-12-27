# Code Style

Last cross-checked: 2026-09-08

Primary sources:
- `AGENTS.md`
- `build.py` (quality gate)
- `Cargo.toml` (edition, MSRV, profiles)
- representative modules (`crates/tm-core/src/format.rs`,
  `crates/tm-app/src/tabs/*`, `crates/tm-platform/src/win/*`)

## Scope

This page records style rules that are tool-backed or strongly reflected in
the current tree. A touched subsystem's established local pattern still wins
when it clearly differs.

## Tool-Backed Rules

### Rust

- Edition 2024, MSRV 1.95 (workspace package metadata; the egui fork,
  `wgpu` and `sysinfo` require it).
- `cargo fmt --all -- --check` is enforced by `python build.py --check`.
  There is no `rustfmt.toml`, so rustfmt defaults apply (4-space indent,
  100-column width, standard brace and import layout). Do not add a rustfmt
  config or reformat whole files for style-only reasons.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` is
  enforced by the same gate. There is no lint ratchet or accepted baseline:
  the tree is expected to stay warning-free.
- Targeted `#[allow(...)]` is acceptable only when justified inline, e.g.
  `#[allow(dead_code)] // kept for future committed-limit charts`. It is not
  a way to silence fixable lints.
- `unsafe` rules. `tm-core`, `tm-ui` and `tm-service` forbid it. Elsewhere:
  - Look for a safe function first: `tm_platform::win::win32` on Windows
    (also for the installer and the app), `rustix` and `linux/sys.rs` on Linux,
    `windows-registry` for the registry.
  - `win32::api` re-declares only functions that no argument can make
    unsound. Do not add one that takes a raw pointer, a callback, a structure
    with its own size field or a window message, or that ends the life of a
    handle; wrap it with checked inputs in the matching `win32` module instead.
  - Handles, keys, GDI objects and mappings are owned by a type that releases
    them. Read OS buffers through `AlignedBuf` and `Pod`, never with a pointer
    cast of a `Vec<u8>`.
  - Load system DLLs with `win32::module::Library::load_system`, so that no
    other folder is searched.
  - No references into memory the kernel changes (`sys::SharedMemory`).
  - Every `unsafe` block has a `SAFETY:` comment that says why it is sound.
    Clippy enforces it (`undocumented_unsafe_blocks`), and that no safe
    code claims one (`unnecessary_safety_comment`).

## Common Tree Conventions

- Standard Rust naming: `snake_case` modules/functions/files, `PascalCase`
  types/traits, `SCREAMING_SNAKE_CASE` constants. No project-specific name
  prefixes.
- Module-level `//!` docs state purpose and architecture; public items get
  `///` docs. Comments explain why, not what; comment density follows the
  surrounding module.
- GUI tabs are one module per tab under `crates/tm-app/src/tabs/` (wired by
  `mod.rs`); Windows platform concerns are one module per concern under
  `crates/tm-platform/src/win/`. Keep new modules focused the same way.
- Unit tests live in `#[cfg(test)] mod tests` beside the code they cover;
  Windows integration tests live in `crates/tm-platform/tests/integration.rs`.
- Tests are deterministic and event-driven (`wait_for` with deadlines); no
  sleeps or timing assumptions.
- Source files are UTF-8 with LF line endings.

## Practical Notes

- Do not run a whole-file automatic formatter on existing source unless
  explicitly requested; a tree with legacy formatting or mixed line endings
  can produce large unrelated diffs from a narrow intended edit.
- Preserve the touched file's existing formatting and line endings. Inspect
  the diff before building.
- Naming and local-pattern guidance here is medium confidence; re-check it
  against the files you touch.
- If formatter output, local file style, and this page disagree, preserve the
  local subsystem's established pattern unless the user explicitly requested
  a formatting migration.

### Current lint debt and triage

No lint ratchet or accepted exceptions: `build.py --check` runs clippy with
`-D warnings`, so any new warning is a gate failure, not debt.
