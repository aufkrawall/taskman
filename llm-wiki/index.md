# llm-wiki Index

Last cross-checked: 2026-12-19 (multi-volume taskbar free-space metrics); 2026-12-11 (configurable per-file I/O tracking modes, Windows protocol v15, Linux protocol v8)

Primary sources:

- `AGENTS.md`
- `Cargo.toml`, `build.py`
- `crates/tm-core`, `crates/tm-platform`, `crates/tm-ui`, `crates/tm-app`,
  `crates/tm-service`, `crates/tm-installer`
- tests beside each subsystem

## Purpose and trust model

`llm-wiki` is compact, derived project memory for maintainers and agents. It
is not the implementation: cross-check security-, startup-, and
correctness-sensitive claims against current source, tests, and build scripts.
When they disagree, code and observed behavior win.

## Recommended read order

1. Read `repo-map.md` before changing an unfamiliar subsystem.
2. Read `current.md` for the current feature and architecture summary.
3. Route to the topic page below; use `log/recent.md` for change history.
4. Read `AGENTS.md` and `build.md` before running gates or producing releases.

## Content catalog

- `current.md` — compact current state and recent major changes.
- `repo-map.md` — crate/module ownership, high-risk files, and test matrix.
- `core-service.md` — privileged broker, IPC trust boundary, filesystem ACLs,
  install/upgrade/uninstall lifecycle, and fallback behavior.
- `linux-core-service.md` — the Linux counterpart of the broker: systemd
  unit, Unix-socket protocol and manifest, inode-based peer identity, the
  sensor/NVML path, the StatusNotifierItem tray, and the install/Arch
  packaging layout.
- `installer.md` — the self-contained Windows setup (`taskman-setup.exe`):
  payload format, service-helper contract reuse, elevation model, uninstall
  self-relocation, and silent flags.
- `module-unload.md` — destructive module-unload contract, identity checks,
  and force-unload semantics.
- `build.md` — release driver, packaging, profile and renderer policy.
- `render-pipeline.md` — egui fork rationale, sub-pixel text, and the native
  CPU rasterizer.
- `debug-tools.md` — headless diagnostics and interactive-only tools.
- `debug-tools-security-audit.md` — security, dump, and binary-analysis tool
  inventory plus audit rules.
- `changelog-guidelines.md` — changelog and release-note maintenance,
  bold-anchor format, and unreleased section policy.
- `secret-leak-prevention.md` — mandatory pre-commit and post-commit secret-leak
  gates, scanner fallbacks, and remediation.
- `codestyle.md` — coding and tooling conventions.
- `known-debt.md` — deliberate remaining parity and platform gaps.
- `log/recent.md` — recent chronology; `log.md` routes to older archives.

## Maintenance

- Keep dates and primary sources current when durable behavior changes.
- Record accepted limitations in `known-debt.md`, not scattered TODO comments.
- Never treat logs, dumps, captures, or generated `target/`/`dist/` files as
  documentation fixtures; they may contain user or machine data.
