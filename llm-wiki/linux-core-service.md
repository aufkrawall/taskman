# Linux Elevated Core Service and Desktop Integration

Last cross-checked: 2026-12-27

Primary sources:

- `crates/tm-platform/src/linux_core_service.rs` (wire protocol, manifest, peer policy)
- `crates/tm-platform/src/linux_sensors.rs` (sensor reading types and conversions)
- `crates/tm-platform/src/linux/code_samples.rs` (per-thread `perf_event_open` sampler)
- `crates/tm-platform/src/linux_core_bridge.rs` (wire types to platform types)
- `crates/tm-platform/src/linux/core_service/` (root-side server, GUI-side client)
- `crates/tm-platform/src/linux/core_service/approval.rs` (what needs polkit)
- `crates/tm-platform/src/linux/sensors.rs` (sysfs + NVML collection)
- `crates/tm-service/src/main.rs` (the `taskman-service` binary)
- `crates/tm-app/src/main.rs` (tray lifecycle), `crates/tm-app/src/tray/`
- `packaging/linux/`, `build.py`

## Why a service on Linux

The Windows backend already splits the product in two: an interactive GUI
renders and samples, and a LocalSystem service owns a narrow allowlist of
privileged actions and root-only evidence (`core-service.md`). The Linux
backend had only per-action `pkexec` elevation for `systemctl`, and every
process tab read `/proc/<pid>` under the GUI's own token, so another user's
process showed unavailable I/O, modules, connections and threads.

The Linux core service closes that gap with the same shape:

- `taskman-service` runs as a systemd system unit (`taskman-core.service`) as
  root. It serves one Unix socket, authorizes each peer from kernel-reported
  credentials plus a root-owned manifest, and dispatches a fixed allowlist.
- The GUI stays unelevated. When a request needs more privilege than the GUI
  token has, it asks the broker first; if the broker is absent it may try the
  operation under its own token. An explicit broker rejection NEVER falls back
  (a safety decision must not become permission), exactly like Windows. The
  exception is per-process code samples: sampling needs `CAP_PERFMON` even for
  the GUI's own process at the default `kernel.perf_event_paranoid`, so that
  read asks the broker first and drains locally only when no broker answers at
  all.
- The service never samples the machine on its own schedule and never keeps
  GUI state. Its only shared state is the cached sensor snapshot the GUI asks
  for, plus the sampled-code sessions a visible Modules page keeps alive
  (demand-only; a 2 s maintenance tick drops a session that has gone 30 s
  without a drain, independent of whether the file tracer is active).

## Trust boundary

1. The socket is `/run/taskman/core.sock` in a root-owned directory; the file
   is root-owned, mode `0666` (ordinary users must be able to connect), and
   the broker rejects a socket that is writable by a non-root user.
2. Peer identity is `SO_PEERCRED` — the kernel's pid/uid/gid of the connected
   socket — never a client-sent field.
3. `/etc/taskman/core-service.json` is a root-owned, not-group/world-writable
   manifest pinning the protocol version, the authorized uids and the
   installed client executables. The service validates it before listening and
   refuses to start when it cannot be proven safe.
4. Unless `allow_user_writable_client` is set (development only; the packaged
   installer never sets it), the peer's `/proc/<pid>/exe` must be a manifest
   client path, owned by root and not writable by group or others.
5. uid 0 is always accepted: it already possesses everything the broker can do.
   Any other uid that is not enrolled is refused before anything about it is looked up,
   without draining its request.
6. The service binary must live below `/usr/lib/taskman` and be root-owned and
   non-writable. A user-writable image is never executed as root.

## Approval

Rules 1 to 5 show that a program of an enrolled user is asking, not that the user wants
it: `LD_PRELOAD`, or connecting and then `exec`ing the real GUI, passes all of them. So
`approval.rs` puts everything the user could not do anyway to polkit (since 2026-12-27):

| Request | polkit action |
| --- | --- |
| `service` | `org.freedesktop.systemd1.manage-units`, with `unit` and `verb` as systemd passes them |
| process actions on anything but the user's own processes (all four uids; for a tree, every descendant) | `io.github.aufkrawall.taskman.manage-processes` |
| `CreateProcessDump` with `kernel.yama.ptrace_scope` 1 | `io.github.aufkrawall.taskman.dump-process` (the user's own password) |
| the same with a stricter scope | `io.github.aufkrawall.taskman.manage-processes` |

- The two own actions are declared in `packaging/linux/io.github.aufkrawall.taskman.policy`.
  Packages depend on polkit; without `pkcheck` these requests are refused.
- The broker runs `pkcheck` for the client's pid, start time and uid. The dialog may
  stay open for `APPROVAL_DEADLINE_MS` (120 s), which the client's deadline includes.
  It is withdrawn when the client disconnects, so an approval that nobody waits
  for starts nothing.
- Requests that wait for approval, and all dumps, run on a thread of their own, one per
  user at a time (`SlowSlot`). A second one is answered `busy`.
- A denial is `Refusal::NotAuthorized` and, like every refusal, final.
- A dump stops at `DUMP_DEADLINE_MS` or when the service stops, and is refused if it does
  not fit into the space free for ordinary users: the service could use root's reserve.

## Protocol

`linux_core_service.rs` owns the contract; it compiles on every host and its
authorization decisions are unit-tested there.

- Frame: big-endian `u32` body length + JSON body (with optional `SCM_RIGHTS`
  file descriptor on `CreateProcessDump`). Requests are capped at 64 KiB,
  responses at 2 MiB. `RequestEnvelope { protocol, request }` and
  `ResponseEnvelope { protocol, response }` make a version mismatch an explicit
  error instead of a misread field (`PROTOCOL_VERSION = 9`).
- One request per connection: the server drops the stream after writing the
  response, and `client.rs` opens a fresh local socket per exchange rather than
  reusing a closed descriptor.
- Requests (`Request`): `Status`, `Sensors` (includes `memory_hardware` SMBIOS
  RAM facts in v7), `ProcessModules`, `ProcessThreads` (includes `name` and
  `wait_channel` in v7), `ProcessConnections`, `ProcessFileIo` (combines
  `/proc/<pid>/fd` open handles with the root eBPF VFS tracer in
  `linux/file_trace.rs` using `CAP_BPF` + `CAP_PERFMON` + `bpf` syscall; v6 adds
  `WireFileIoEntry::idle_ms`), `SyncFileIoTracking` (v8: controls the eBPF
  tracer's lifecycle across `OnDemand` [60 s idle detach], `WhileRunning` [25 s
  GUI session lease, immediate detach on `ReleaseLease`], and `Always`
  [persisted in `/var/lib/taskman/service-policy.json` via systemd
  `StateDirectory=taskman` and started by `tm-file-trace` at service boot]),
  `ProcessCodeSamples`, `ProcessEvidence`,
  `ProcessTelemetry` (batched `/proc/<pid>/io`, `/proc/<pid>/smaps_rollup`, and
  `/proc/<pid>/fd` socket-inode ownership for other-user/root services and
  setuid/setgid/file-capability binaries; unprivileged same-UID
  `PR_SET_DUMPABLE=0` processes are distinguished via `/proc/<pid>/status` and
  skipped rather than bypassed with `CAP_SYS_PTRACE`), `Action`,
  and `CreateProcessDump` (`SCM_RIGHTS` FD-passing for same-UID dumpable
  ELF64 core dumps in v7). Owner and dumpable flag are checked again once every
  thread is stopped: PID and start ticks survive the `exec` of a setuid program,
  so an earlier check alone would let the service dump that program's memory.
- Actions (`ActionRequest`): `kill` (optionally the descendant tree),
  `suspend`, `resume`, `set-priority`, `set-affinity`, `set-efficiency-mode`
  (`SCHED_IDLE` + `IOPRIO_CLASS_IDLE`, v7; through the raw system call, because
  musl's `sched_setscheduler` is a stub that returns `ENOSYS`), `service` (`start`, `stop`,
  `restart`). Every process action carries `start_ticks`, the kernel creation
  identity, and the service re-reads `/proc/<pid>/stat` before acting so a
  recycled pid cannot address a different process.
- Refusals are typed (`Refusal`): `unauthorized-user`, `missing-client-image`,
  `client-not-listed`, `unprotected-client`, `protocol-mismatch`,
  `malformed-request`, `unsupported`, `not-found`, `rejected`, `not-authorized` (v9),
  `failed`, `busy`. Only transport failure (no socket, timeout) allows a fallback.
- Sampled code execution is a protocol-5 request pair: the request is
  `Request::ProcessCodeSamples { pid, start_ticks }` and the answer is
  `Response::CodeSamples(Option<Box<WireCodeSamples>>)` — one drained window
  (`window_ms`, `events_seen`, `events_decoded`, `events_lost`,
  `target_samples`, `attributed_samples`, `tracked_threads`) with
  `WireModuleSamples { base_address, samples }` per attributed module;
  `code_window_from_wire` converts it to the platform window the Modules page
  renders. Like every other per-process read it carries `start_ticks`, and the
  module inventory the samples are credited against is read inside the same
  generation bracket as the drain.
- The perf capability is the service's, not the GUI's: the unit grants
  `CAP_PERFMON`, its `SystemCallFilter=` names `perf_event_open`, and
  `linux/code_samples.rs` keeps one event per target thread open between
  drains so a page that polls every couple of seconds still reads one
  continuous measurement. Only when no broker can be reached at all does the
  GUI drain under its own token, which the kernel permits only where it
  already allows inspection; a service that did answer is never retried
  locally.
- A window the kernel never produced is never fabricated: a `perf_event_open`
  refusal answers `Refusal::Failed` with the `errno` in the detail, plus the
  current `kernel.perf_event_paranoid` for `EPERM`/`EACCES` (the only
  actionable part) or "this kernel has no perf event support" for `ENOSYS`.
  `CodeSamples(None)` means "this service has no sampler at all"; the Linux
  backend never answers it, because it always has one.

## Sensors

`linux_sensors.rs` holds the reading model and every conversion; sysfs and
NVML access lives in `linux/sensors.rs`.

- hwmon: every `/sys/class/hwmon/hwmonN` chip, every `temp*/fan*/in*/curr*/
  power*/energy*/humidity*` input plus its `_max`/`_crit`/`_alarm` siblings.
  Values are scaled to °C/RPM/V/A/W/J and range-checked, so a driver sentinel
  reads as unavailable, never as a plausible lie.
- thermal zones and the RAPL powercap tree (energy counters are root-only on
  current kernels; the unelevated sampler reports them absent instead of 0).
- NVML: `libnvidia-ml.so.1` is loaded dynamically (no build-time dependency),
  giving the fields sysfs does not publish for the proprietary driver —
  utilization, VRAM use, die/memory temperature, fan, power, clocks, PCIe
  link. This is what makes NVIDIA telemetry work at all; it works unelevated
  when `/dev/nvidiactl` is readable (the `video` group), and the root service
  supplies the same readings when it is not.
- `Request::Sensors` is polled (2 s) only while the GUI needs those GPU
  readings. The static RAM facts every unprivileged GUI lacks are settled by the
  first answer, after which the worker ends.
- `drm.rs` joins NVML readings to DRM cards by normalized PCI slot and keeps
  `util_pct_available`/`dedicated_mem_available` honest when no source exists.

## Desktop integration

- Tray: a `StatusNotifierItem` at `/StatusNotifierItem` plus
  `com.canonical.dbusmenu` at `/MenuBar` on the session bus (pure-Rust `zbus`,
  no GTK/libappindicator at build time). Three items — Open / Settings / Exit —
  and a left click that activates Open. The served `Status` is `Active` or
  `Passive` following the requested visibility, and the UI thread only stores
  the desire and wakes the tray thread, which owns the connection and emits
  `NewStatus`.
- The tray lifecycle is the Windows one: the window is hidden only once the
  icon is registered, `--minimized-to-tray` falls back to showing the window
  when there is no icon, and a tray click restores it.
- Wayland hides the window by unmapping it (winit fork §5: null-buffer
  commit; a bare commit remaps, and presents wait for the fresh configure).
  `can_hide_window` accepts X11 and Wayland, so close-to-tray and the
  autostart entry's `--minimized-to-tray` work on both (2026-11-26; before
  that a Wayland session refused to hide and the autostart opened the window).
  The backend is detected once from the window's display handle with
  `WAYLAND_DISPLAY` as the fallback; an unresolved backend still never hides.
- Second launch: the running instance always acknowledges the handover, so
  there is one GUI process per session; the promise is "handled", never
  "focused". A launch started with `XDG_ACTIVATION_TOKEN` writes it to a
  nonce-named mode-0600 file beside the activation socket
  (`linux/activation.rs`); the running instance consumes it once and, for a
  visible Wayland window, calls `xdg_activation_v1.activate` through the winit
  fork's `WindowExtWayland::request_activation` (`vendor/winit/TASKMAN-FORK.md`
  §6). A tray restore is a remap and needs no token. Without a token the
  window is still shown and the compositor decides whether it is raised. A
  `REJECT` answer is still understood from an older running build, whose
  refusal makes the launch open its own window.
- Settings → Elevated privileges reads the broker's state on Linux (the
  Windows-only core-service block is not shown there): with the service
  running it says protected actions go through the service instead of "may be
  limited".
- A panel restart replaces the watcher; the tray thread records the watcher's
  unique owner and re-registers on every 30 s tick when it changed or vanished.
  A failed re-registration stores `FAILED` and wakes the UI, so an already
  hidden window is restored instead of becoming unreachable.
- GNOME without the AppIndicator extension has no watcher. Registration fails
  once with a single explanatory log line, the state becomes `FAILED`, and the
  window stays visible.
- Install layout (`packaging/linux/install-linux.sh`):
  - `/usr/bin/taskman` (the GUI)
  - `/usr/lib/taskman/taskman-service` (root:root 0755) and the two support
    files the scriptlet needs: `install-linux.sh` and `core-service.json.in`
  - `/usr/lib/systemd/system/taskman-core.service`
  - `/etc/taskman/core-service.json` (root:root 0644) — a pacman `backup`
    file, so an upgrade keeps the live policy instead of replacing it; the
    new placeholder arrives as `.pacnew` and is removed after the merge
  - `/usr/share/applications/io.github.aufkrawall.Taskman.desktop`
  - `/usr/share/icons/hicolor/scalable/apps/io.github.aufkrawall.Taskman.svg`
    (one scalable icon: both KDE and GNOME's icon themes load SVG, and it
    needs no raster size table; `*.png` stays gitignored in this repository)
  - `/usr/share/metainfo/io.github.aufkrawall.Taskman.metainfo.xml`
  - `/usr/share/polkit-1/actions/io.github.aufkrawall.taskman.policy`
  - `/run/taskman` via the unit's `RuntimeDirectory=`, and `/var/log/taskman`
    via `LogsDirectory=` (the unit runs with `ProtectSystem=strict`, so the
    service cannot create that directory itself)
- Arch package: `packaging/arch/PKGBUILD` + `taskman.install`. `package()`
  runs the installer into `$pkgdir`, so the package contents and the tarball
  install cannot drift; the `.install` scriptlet refreshes the desktop/icon
  caches and enables the unit. With no known invoker (a root login, a chroot)
  it warns, leaves the unit disabled and names the one command that fixes it —
  a scriptlet must never fail the pacman transaction, and enabling a unit with
  an empty policy would only burn its start limit.
- `build.py` ships the packaging tree with the Linux artifact and builds the
  Arch package on every run: a native `makepkg` on an Arch host, or the first
  Arch WSL distro that has one on Windows (`TASKMAN_ARCH_WSL_DISTRO` names a
  distro instead of searching for it). A host with neither is a skip, not a
  failure. Verify a built package without installing it: `pacman -Qip`/`-Qlp`
  on the file for its metadata and payload, then extract it and run
  `taskman --selfcheck`, which is the cheapest proof that the packaged binary
  links and samples a live system. The musl artifact stays headless: it
  carries the two binaries and the README, no desktop entry and no unit.
- A Windows host without `cross`/`zig` can only produce that headless
  fallback, so `packaging/linux/build-artifact.sh` builds the GUI-capable
  glibc tarball natively on any Linux host (desktop, WSL2, CI container) with
  the same layout, and `build.py` keeps such an archive in `dist/` when it
  rebuilds only musl. The Arch package is the other GUI-capable path.
- CI runs the Linux half in two extra jobs (`.github/workflows/ci.yml`): the
  tests/clippy/scripts/artifact job, and an `archlinux:latest` job that diffs
  `makepkg --printsrcinfo` against `.SRCINFO` and validates the unit and the
  desktop entry. The Windows gate can type-check Linux code but cannot execute
  any of it — a broker that refused every start and two Linux-only test
  fixtures all passed it.

## Invariants

- Missing telemetry renders as unavailable, never as a fabricated zero.
- Normal GUI startup never elevates and never requires UAC/polkit.
- The service never runs from a user-writable directory.
- A broker rejection never degrades into an unelevated retry.
- One connection-level error never stops the broker.
- No sleeps as race fixes; readiness is event-driven with deadlines.
