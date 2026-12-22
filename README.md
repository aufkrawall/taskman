# TRusty Task Man

A faithful, native-feeling Windows Task Manager reimplementation in Rust —
down to ClearType text rendering and a software renderer that needs no GPU
driver at all.

Four-crate workspace built around a strict platform boundary, with an
optional protected Windows service for privileged operations and for
telemetry an ordinary process cannot get unelevated.

## Screenshots

**Processes** — Apps / Background / Windows grouping driven by window
ownership, with CPU, memory, GPU, network, disk I/O and disk active time
sampled live.

![TRusty Task Man Processes tab](docs/screenshots/processes.png)

**Performance** — overall and per-logical-processor CPU graphs with a
cursor-anchored readout, alongside memory, per-disk, per-adapter network and
per-engine GPU views.

![TRusty Task Man Performance tab](docs/screenshots/performance.png)

**Details** — the literal PPID tree over the typed column catalog; the
User name column is redacted in this capture.

![TRusty Task Man Details tab](docs/screenshots/details.png)

## Support

[![GitHub Sponsors](https://img.shields.io/badge/Sponsor%20on%20GitHub-%23EA4AAA?style=for-the-badge&logo=githubsponsors&logoColor=white)](https://github.com/sponsors/aufkrawall)
[![Ko-fi](https://img.shields.io/badge/Support%20on%20Ko--fi-%23FF6433?style=for-the-badge&logo=kofi&logoColor=white)](https://ko-fi.com/aufkrawall)
[![Buy Me a Coffee](https://img.shields.io/badge/Buy%20Me%20a%20Coffee-%23FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black)](https://buymeacoffee.com/aufkrawall)

Support through GitHub Sponsors, Ko-fi, or Buy Me a Coffee helps with development
time, hardware, and tooling. My other open-source projects would also profit from
donations; they are listed in [Other projects](#other-projects) at the bottom of
this page.

## Highlights

- **Processes** — native-style grouped presentation (Apps / Background /
  Windows) with window-ownership-driven app grouping, plus a literal PPID
  tree on Details. Multi-select, search across name, publisher, PID, user,
  image path and command line, keyboard navigation, and PID-reuse-safe
  destructive actions.
- **Performance** — CPU (overall + per-logical-processor with kernel times),
  memory, disk, network (per-adapter with IPv4/IPv6/SSID/signal metadata),
  and GPU with per-engine graphs.
- **Real telemetry, honestly missing** — per-process network comes from a
  real-time ETW session (hosted by the optional service so the unelevated
  GUI can see it), GPU engines from DXGI/PDH, process owners from token
  queries. When telemetry is unavailable the UI shows "—", never a
  fabricated zero.
- **Details** — typed column catalog with persisted visibility/order/width,
  a module inspector with guarded unload, full-memory dumps, priority,
  affinity, efficiency mode, and UAC virtualization.
- **Privileged operations behind a protected broker** — `taskman-service.exe`
  is a delayed-auto LocalSystem service that owns only an allowlisted set of
  commands over a local named pipe with kernel-derived PID +
  executable-path checks, protected DACLs, and staged hash-verified upgrades
  in Program Files.
- **Our own egui fork**, [egui-clearcpu](https://github.com/aufkrawall/egui-clearcpu),
  which adds sub-pixel (ClearType) text rasterization and a native CPU
  renderer, alongside the glow/wgpu backends. Its
  [FORK.md](https://github.com/aufkrawall/egui-clearcpu/blob/clearcpu/FORK.md)
  lists every difference from upstream egui.
- Tray with close-to-tray and autostart, single-instance coordination, an
  optional Task Manager replacement (IFEO), German/English localization,
  and light/dark themes.

## Keyboard shortcuts

The full, localized list is always one keystroke away: press <kbd>F1</kbd>
for the in-app help.

| Keys | Action |
| --- | --- |
| <kbd>F5</kbd> | Refresh data (also refreshes tab-local caches while paused) |
| <kbd>F6</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | Move between the search box, the sidebar, the command buttons and the page content |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> / <kbd>Alt</kbd>+<kbd>F</kbd> | Focus the process search |
| <kbd>Ctrl</kbd>+<kbd>Tab</kbd> | Next page |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> | Previous page |
| <kbd>Ctrl</kbd>+<kbd>1</kbd>…<kbd>9</kbd> | Jump directly to page 1–9 |
| <kbd>Ctrl</kbd>+<kbd>,</kbd> | Settings |
| <kbd>Ctrl</kbd>+<kbd>N</kbd> | Run new task |
| <kbd>Del</kbd> | End the selected processes (asks for confirmation; Processes/Details) |
| <kbd>Menu</kbd> / <kbd>Shift</kbd>+<kbd>F10</kbd> | Open the context menu of the selection |
| <kbd>↑</kbd> <kbd>↓</kbd> <kbd>Home</kbd> <kbd>End</kbd> <kbd>PgUp</kbd> <kbd>PgDn</kbd> | Move the selection |
| <kbd>←</kbd> <kbd>→</kbd> | Move between column headers; scrub a focused chart; resize a focused column splitter |
| <kbd>Ctrl</kbd>+<kbd>←</kbd> <kbd>→</kbd> | Resize the focused column (<kbd>Shift</kbd> for larger steps) |
| <kbd>Alt</kbd>+<kbd>←</kbd> <kbd>→</kbd> | Move the focused column one position |
| <kbd>Enter</kbd> | Run the row action / commit the search / sort the focused column |
| <kbd>Space</kbd> | Add or remove the row from the selection |
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> | Move between controls |
| <kbd>Esc</kbd> | Close a dialog / clear the search |
| <kbd>F1</kbd> | Show or hide this help |

Open dialogs keep keyboard ownership while they are up: the global
shortcuts above stand down until the dialog is closed.

## Requirements

- Windows 11 (developed for and tested on; Linux/macOS platform backends
  exist in the tree but are secondary)
- Rust 1.95+ (edition 2024; the dependencies need it)
- Python 3.10+ for the `build.py` release driver

### Linux / Wayland

On Wayland, applications cannot position themselves or force their stacking
order, so **Always on top**, **window position** (remembering/restoring it) and
**Replace Task Manager** must be handled by the Wayland compositor instead of
TRusty Task Man, e.g. with KWin window rules (System Settings → Window Management →
Window Rules).

## Building

The program was called TaskMan before. Files, folders, the service and the
repository keep the short name `taskman`, so updates and settings carry over.

```bash
# development loop (fast, debug)
cargo build -p tm-app

# full quality gate: fmt --check + clippy -D warnings + all workspace tests
# (including Windows integration tests) + the winit fork gate
python build.py --check

# release build of the host binary
python build.py --host-only

# release packaging into dist/ (always adds Linux x86_64; glibc when
# cross/cargo-zigbuild is installed, otherwise a static musl build via rust-lld)
python build.py
```

The binaries land in `target/release/taskman.exe` and
`target/release/taskman-service.exe`. `taskman.exe --selfcheck` runs a
headless sampling smoke test and prints a JSON summary.

## Installing on Windows

Release packaging produces two ways to install:

- **Setup installer (recommended):** run
  `taskman-v<version>-windows-<arch>-setup.exe`. It installs to
  `%ProgramFiles%\TaskMan`, registers and starts the background service (so
  the app works without UAC prompts afterwards), creates Start menu and
  optional desktop shortcuts, and adds an uninstall entry to Settings > Apps.
  The wizard follows the Windows 11 dark/light theme. Unattended installs use
  `/S`; see `taskman-setup.exe --help` for `--uninstall`, `--no-start-menu`,
  `--desktop`, `--launch` and `--no-service`. The install directory is fixed
  at `%ProgramFiles%\TaskMan` because the service must live in a protected
  directory.
- **Portable archive:** extract `taskman-v<version>-windows-<arch>.zip` into
  an administrator-protected folder and register the service from an elevated
  prompt with `taskman.exe --core-service=install --core-service-user=<sid>`
  (or skip the service; protected actions then ask for elevation).

## Variable refresh rate on Windows

With the D3D12 renderer on Windows, add `taskman.exe` to its own application
profile in the GPU driver and disable variable refresh rate (VRR) for it.
TRusty Task Man presents only when something on screen changes, and a VRR display
follows that idle presentation rate: the refresh rate swings with every burst
of input, and the panel can flicker or dim while the window just sits there.

- **NVIDIA:** create a new profile for `taskman.exe` in NVIDIA Profile
  Inspector, then set **Gsync - Application State** to **Force Off**.
- **AMD Radeon:** add `taskman.exe` under the driver panel's application
  profiles and disable VRR inside that added profile.

None of this is necessary with CPU rendering: the CPU renderer never creates a
DXGI swapchain, so the driver never considers TRusty Task Man a VRR candidate.

## Repository layout

| Path | What it is |
| --- | --- |
| `crates/tm-core` | Platform-agnostic model, engine, settings, app history, i18n |
| `crates/tm-platform` | OS collectors and actions behind traits (Windows stack under `win/`) |
| `crates/tm-ui` | Shared Windows-11 theme palette and font setup (app + installer) |
| `crates/tm-app` | The eframe GUI |
| `crates/tm-service` | The optional Windows service executable |
| `crates/tm-installer` | The self-contained Windows setup (`taskman-setup.exe`) |
| `vendor/winit` | Vendored winit with a few window and event-loop patches |
| `audit.md`, `hardening/`, `llm-wiki/` | Parity audit, security-analysis artifacts, and maintainer documentation |

## Diagnostics

| Environment variable | Effect |
| --- | --- |
| `TASKMAN_RENDERER=cpu\|d3d12\|vulkan\|metal\|opengl\|software\|wgpu` | Pin one compiled renderer backend |
| `TASKMAN_GPU=cpu\|d3d12\|vulkan\|metal` | Override the saved renderer preference for one run (fallbacks allowed) |
| `TASKMAN_FPS_PROBE=1` | Continuous repaints + fps overlay |
| `TASKMAN_DIALOG=settings\|run` | Open a dialog at startup |
| `TASKMAN_PERF=<key>` | Preselect a Performance resource |
| `TASKMAN_DATA_DIR` / `TASKMAN_CONFIG_DIR` | Isolate data/config directories |

## Status

Substantially at parity for daily use. The precise remaining gaps (SRUM-backed
app history, startup-impact telemetry, memory composition, accessibility, and
more) are itemized in `audit.md` and `llm-wiki/known-debt.md`.

## Other projects

- [capture-engine](https://github.com/aufkrawall/capture-engine) — game capture,
  recording, overlays, graphics overrides, and frame pacing for Windows
- [green-curve](https://github.com/aufkrawall/green-curve) — open-source GPU curve undervolting and overclocking
- [testsmem4u](https://github.com/aufkrawall/testsmem4u) — cross-platform RAM testing tool using proven patterns
- [Shader-Stress](https://github.com/aufkrawall/Shader-Stress) — CPU stress test with shader-compilation-like
  workloads
- [obs-indicator](https://github.com/aufkrawall/obs-indicator) — a low-overhead OBS recording-status indicator

More projects are available on [my GitHub profile](https://github.com/aufkrawall?tab=repositories). All of these
projects would also profit from donations — see [Support](#support) at the top of this page.

## License

MIT — see [LICENSE](LICENSE). The [egui fork](https://github.com/aufkrawall/egui-clearcpu)
is MIT OR Apache-2.0; the vendored winit is Apache-2.0.
