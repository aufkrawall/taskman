# Current State

Last cross-checked: 2026-12-19 (taskbar volume free-space metric); 2026-12-10 (Linux CPU cost round); 2026-11-29 (Linux per-file inline path walk, Linux parity suite + ELF64 core dumps, core-service protocol 7)

## Summary

Windows Task Manager-style desktop app (Rust, eframe/egui), six-crate
workspace with a separate optional Windows core-service executable. The large
audit/implementation plan that used to live in `implement.md` (deleted in
`fc4ecb7c`; see `repo-map.md`) was implemented to the extent verifiable without
interactive Windows sessions.
The 2026 parity audit (`audit.md`) is now substantially implemented across
correctness, table interaction, Performance visuals, and advanced process
diagnostics; remaining telemetry and accessibility work is itemized precisely
in `known-debt.md`. Normal GUI startup remains unelevated; privileged controls
can cross a protected, allowlisted service boundary after one explicit install.
Linux has the same split since 2026-11-26: `taskman-core.service` runs a root
broker over a Unix socket (kernel peer credentials + a root-owned manifest,
client image identified by device/inode), while the GUI stays unelevated and
asks it only after its own token is denied. The exception is per-process code
samples, which ask the broker first and read locally only when no broker can be
reached at all — sampling needs `CAP_PERFMON` even for one's own process at the
default `kernel.perf_event_paranoid`. Linux also has a StatusNotifierItem
tray, NVML-based NVIDIA telemetry, full hwmon/thermal/RAPL polling, a one-command
installer and an Arch package — see `linux-core-service.md`.

## Linux CPU cost round (2026-12-10)

An external audit of Linux CPU spikes was checked claim by claim; the rules it left:

- `LinuxActions::capabilities()` is called several times per frame, so anything it
  probes goes through `systemd_surfaces()` (10 s cache, `linux/mod.rs`). Running
  `systemctl`/`loginctl` still validates the tool's path every time.
- `systemctl show` is the expensive call, not `list-units` (measured: 175 ms against
  4 ms of CPU for 105 units, mostly PID 1). `services.rs` caches unit properties and
  asks only for units whose state or main process (PID + start ticks) changed, at the
  latest after `PROPERTIES_TTL` (60 s).
- Icon directory listings live for `LISTING_TTL`. `xdg_icons::prune_transient_caches()`
  keeps valid ones and says when to come back; only a hidden window releases them
  (`release_transient_caches()`). One walk runs at a time, decoding stays parallel, and
  `shared_indexes()` builds all three `.desktop` indexes from one scan.
- `process_net.rs` retries an owner lookup that failed after 2 s, doubling to 60 s.
  Sockets with inode 0 are dropped while decoding: no descriptor refers to them.
- `file_trace.rs`: the shared `TraceStats` slot is written on first transfers and
  failures only, never on repeated ones. The map is read with `BPF_MAP_LOOKUP_BATCH`
  (per-key fallback before 5.6) and pruned when its insert counter says so: at 3/4
  occupancy, or 10 s after the last prune if anything was inserted. If live processes
  alone crowd it, the least recently used entries are evicted into a per-process sum
  that stays in the totals and in the omitted remainder.
- Frame pacing per backend: Wayland by frame callback, Windows by `WM_PAINT`, GPU by
  vsync, and the CPU renderer on X11 by `next_frame_due`
  ([egui fork](https://github.com/aufkrawall/egui-clearcpu/blob/clearcpu/FORK.md) #22).

## Processes findability round (2026-12-03)

Driven by a side-by-side capture against native Windows 11 Task Manager.

- **Classification.** `tm_core::classify::WINDOWS_SHELL_IMAGES`
  (`explorer.exe`, `sihost.exe`, `ShellExperienceHost.exe`) are System while
  windowless (or window ownership unknown) and an App with a window; they are
  NOT tree boundaries (`is_core_os_image` excludes them, so Explorer stays an
  app root). `vmmem`/`vmmemWSL` are kernel-created minimal processes: bare
  kernel name, no image, same rule as Memory Compression
  (`sampler::kernel_pseudo_role`). None of these is `IsProcessCritical`
  (checked live), so the list is the only signal.
- **Package identity** (`win/package.rs`). `GetPackageFullName` +
  `GetApplicationUserModelId` per process generation (cached in `PidAttrs`
  with the command line). The entry process of a package (parent does not
  share it) gets `ProcessEntry::package_app_name`: the manifest's
  `<Application Id><VisualElements DisplayName>` for its AUMID, resolved via
  `SHLoadIndirectString("@{<full name>?ms-resource://<pkg>/<path>}")`, trying
  `<pkg>/<ref>` before `<pkg>/Resources/<ref>` for references with a path.
  Reproduces native names (Suche, Starten, Terminal, Windows-Widgets,
  Smartphone-Link, Notepad++ for a `dllhost.exe` sparse-package surrogate). No
  AUMID or no resolvable name → `None`, never the package id or the package's
  Properties name (that is "Windows Feature Experience Pack" for Search).
- **Grouping.** Processes sharing a package fold into the entry's family
  regardless of image, publisher or CPU (`joins_family`); same-image sibling
  runs are keyed by package too, so packaged COM surrogates are separate rows.
  Section headers count top-level rows in every section (native counted 72
  rows over 130+ processes), via `FlatLayout::top_level_rows`.
- **Search keeps context.** Search builds the fully expanded grouped model and
  keeps matches plus their ancestors (`search_context_rows`); non-matching
  ancestors are `RowData::context` (dimmed, group rows unselectable), no
  chevrons, every section shown, headers count shown top-level rows. Matches
  keep their own values. Search also matches package app name/id and window
  titles; the main box has its own hint (`GlobalSearchHint`).
- **Windows and Switch to.** `windows_enum` records each App window's
  top-level handle and title (`InternalGetWindowText`: no `WM_GETTEXT`, which
  would block on TaskMan's own UI thread) into
  `ProcessEntry::windows`. Rows carry every member's windows; the name tooltip
  lists titles; the context menu leads with "Switch to" (submenu by title when
  several). `windows_enum::switch_to_window` re-checks the handle belongs to
  the pid (or its Store-app frame), restores via `ShowWindowAsync`, then
  `SetForegroundWindow`. A minimized Store app's window is the detached
  `ApplicationFrameWindow` that `pair_minimized_views` pairs with its cloaked
  `CoreWindow` by AUMID (`paired_app_frames`); `switch_to_window` accepts such
  a frame when its `PKEY_AppUserModel_ID` equals the pid's AUMID
  (`frame_claims_app`, skipped for a hung frame).
- **Package logos.** `package::app_visuals` resolves the name and the
  manifest's `Square44x44Logo` together (cached per AUMID). The manifest
  names an unqualified file; `pick_logo_variant` picks among the qualified
  files beside it: `altform-unplated` (dark) / `altform-lightunplated`
  (light, falls back to unplated), then plated `targetsize`, then `scale`
  (44 px at 100), then the plain file; smallest edge >= 32, else largest;
  `contrast-*` (except standard), other `altform`s and the other `theme` are
  never picked. `ProcessEntry::package_logo` carries both absolute paths, set
  only with `package_app_name`. `RowData::icon_key(dark)` paints the logo; the
  file actions keep `icon_path` (the exe). The Windows `process_icon_rgba`
  decodes an absolute `.png` path itself (`xdg_icons::decode_png_rgba`, box
  downscale to <= 64) instead of asking the shell, which would return the PNG
  file-type icon.
- **Details header drag.** Details is `reorderable(0..visible)`;
  `State::drag_visible` moves the dragged column next to the target's place in
  the full `order` (hidden columns keep their slots) and persists through
  `persist_column_prefs`.
- **Process Properties width.** The window's default width is
  `process_io::FILE_TABLE_WIDTH` (sum of the file table's default column widths)
  plus `PROPERTIES_CHROME_WIDTH`.
- **I/O page file table.** A `TmTable` (`proc_io_files`) for the header, the
  widths and the row background, but with its own cells (`show_file_cell`),
  because their text can be selected. It does not use `scrolled_rows`: the whole
  page scrolls, so the page also scrolls sideways to the header column that the
  keyboard is on (`TmTable::focused_column`).
- **Left/Right in dialogs.** `consume_dialog_keys_tab_through` leaves them to the
  controls, because table headers in dialogs need them. Only the two-button
  dialogs (`consume_dialog_keys`) take them.
- **Processes optional columns.** `InfoColumn` (Type, Publisher, PID,
  Process name, Command line; ids `type`/`publisher`/`pid`/`image`/`cmdline`)
  are toggled from a header right-click or Menu key on a focused header
  (`header_menu` → `menu::area_menu`, a popup anchored at a remembered
  position because the header cells keep their own clicks). Display layout:
  Name, Status, visible info columns in catalogue order, then the draggable
  value block from `State::value_lead()`. Logical sort index of an info
  column is `FIXED_COLS + VALUE_COLS + catalogue index`, so value sorts never
  renumber; `column_ids()` appends the info ids. Info sorts keep the sections
  (`is_value_sort` gates flattening) and order by `cmp_info`, then name.
  Group rows show only Type and Publisher. Visibility persists in
  `col_visible["processes"]` (`id -> true`), applied after the sort restore so
  a sort on a hidden column falls back to Name.

## Linux GPU engines and the per-process parity round (2026-11-29)

The Performance page's per-engine GPU graphs never worked on Linux, and the
per-process GPU verdict was wrong on the proprietary NVIDIA driver. Both were
gating/detection faults, not missing hardware support.

- **Adapter engines were gated on the wrong demand.** `ProcessGpu::apply` was
  the only place an adapter's engine list was ever filled, and `linux/mod.rs`
  called it only when `Providers::process_gpu` was set — i.e. only while the
  Processes/Details GPU columns asked. The Performance tab demands
  `GPU_ADAPTER` alone. On Windows that single bit keeps the PDH "GPU Engine"
  group warm, which produces adapter *and* per-process records, so the page
  worked there; on Linux the list stayed empty and every configured engine
  slot resolved to "overall". Engine lists now follow
  `Providers::measure_gpus` (any GPU bit) and only the per-process columns
  wait for `PROCESS_GPU`/`PROCESS_GPU_MEMORY`. Do not re-gate the walk on the
  process bits: that is the regression.
- **`drm-driver` is not a measurement.** The kernel prints `drm-driver`,
  `drm-client-id` and `drm-pdev` for every DRM file; the engine and memory
  counters come from the driver. The probe treated the first line as "this
  driver publishes usage stats", so on an NVIDIA host every render-node holder
  became a covered, measured `0 %` with `0 B` VRAM and the fd walk ran for
  nothing. `DrmClient::publishes_usage_stats()` is the predicate both the probe
  and the per-process coverage use; a driver without counters now skips the
  walk entirely.
- **Coverage is a property of the source.** A process reads a measured `0 %`
  only when a source that enumerates GPU users answered for it (NVML's
  system-wide enumeration, or its own counters-publishing DRM client).
  `nvml::process_usage()` returns `None` for a refused/unavailable per-process
  window on purpose: its `Some` is the only signal that says "NVML covered
  everyone", so a refusal that came back as `Some` would manufacture a zero for
  every row (the columns read "—" instead).
- **NVML's per-process query is not a list API.** `nvmlDeviceGetProcessUtilization`
  was probed with a NULL buffer, a convention only the `…RunningProcesses`
  calls document; a driver that refuses it left the sample set empty every
  tick. It now reads a bounded buffer, retries once on
  `NVML_ERROR_INSUFFICIENT_SIZE`, advances `lastSeenTimeStamp` (µs, driver CPU
  clock) only from a timestamp it received, and treats `NOT_FOUND` as the
  measured idle window it is.
- **One engine-list shape for every backend.**
  `GpuInfo::normalize_engines()` (tm-core) sorts busiest-first then by name and
  caps at `MAX_GPU_ENGINE_TYPES`; Windows complied already, Linux now calls it.
  Idle-but-published engines stay in the list (they are chartable); an engine a
  platform cannot measure at all is absent, never 0.
- **Class average, not busiest instance.** `drm-usage-stats` publishes time
  summed over `drm-engine-capacity-<class>` instances with no per-instance
  split, so Linux charts `delta_busy / (interval * capacity)` where PDH charts
  the busiest instance. They agree on every single-instance class. Documented
  as debt rather than faked.
- **UI honesty rule for engine slots.** A slot whose engine the adapter never
  reported resolves to the overall view AND says so in its caption; its header
  is the dash, not `0 %`; a series for a never-reported engine is gaps while a
  measured idle tick stays `0`. `unreported_engine_is_idle()` is
  `cfg!(target_os = "windows")` because PDH's engine *types* are a fixed
  enumeration while the Linux backends name whatever the driver exposes.
- **The file-trace path ring is sized in RECORDS, not bytes.**
  `PathEvent` is 544 bytes (552 in the ring), and the close hook names a file
  only through that ring. At 256 KiB the buffer held 475 records while one
  drain was sized for 4096, so on a box where every `/proc` read is an
  open/read/close the kernel refused most reserves and those bytes stayed
  unnamed for the trace's lifetime — the case a reader sees as a written total
  with no file to show for it. It is 4 MiB (about 7 600 records) with the drain
  sized to empty it, and `const _: () = assert!(...)` ties the two constants so
  a future buffer growth cannot quietly reintroduce the loss. Refused events
  are still not counted anywhere: if unnamed bytes stay large, that counter is
  the missing diagnostic.
- **A share line must compare against the numbers it is printed under.** The
  I/O tab's file-share note used the trace's own copy of the process counter,
  one sampling tick older than the Disk I/O block above it ("of 66,6 MB" under
  "Read bytes 67,2 MB"). A trace that covered the process's whole life now uses
  that block's lifetime totals; a trace that started later compares against its
  own window, which its scope prefix names.

Same round, per-process parity (each verified against the Windows source):

- `commit_bytes` = `VmData` from the `status` read already made for `VmHWM`
  (was `statm` size, i.e. VmSize; kernel threads read "—", no silent fallback).
- Visible I/O byte columns and totals = `rchar`/`wchar` (Windows
  `IO_COUNTERS` semantics: cache hits and pipes included); `read_bytes` /
  `write_bytes` remain the physical-disk pair and the disk-time attribution's
  input. Two families, one reason: Windows counts file-API level.
- Loopback-to-loopback TCP pairs are dropped in `linux_net_accounting.rs`
  (Windows drops loopback events); listeners, localhost-bound clients reaching
  a remote peer and unknown families keep their bytes.
- App history only records network availability from a positive delta on a
  class-limited source: a TCP-only zero is unknown, not measured.
- Users rows fall back to the account when a process has no login session
  (SSH/daemon/cron, non-systemd hosts), and session row kind travels
  explicitly so Disconnect/Sign-out can never target a synthetic account id —
  those ids exist only to key expansion/scroll state. The dispatch path
  re-validates against the platform's session list.
- The Properties dialog demands the bits its visible rows read
  (`PROCESS_GPU`, `PROCESS_GPU_MEMORY`, `PROCESS_DISK`, `DISK_RATE`); a hidden
  window still demands nothing.

Verification notes for this round: unit tests and clippy ran on `main` for
every merged branch (Linux host). Two `tm-platform` tests fail in the agent
sandbox only — `a_known_handle_count_does_not_imply_listable_descriptors` and
`a_client_file_is_judged_through_the_chain_above_it_not_as_a_directory` —
because the sandbox runs in a PID namespace where `/proc/1` is the agent's own
process; they pass in a real session. Workers must never build, so their
branches arrive uncompiled: `cargo check`/`test` with
`CARGO_TARGET_DIR=<main checkout>/target` verifies a worktree, but cargo's
mtime freshness makes it reuse another worktree's artifacts — run
`cargo clean -p <crate>` first or the test list lies.

## Linux code-sample axis (2026-11-29)

The Modules page's **Code samples** and **Sample share** columns are no longer
Windows-only: `Capabilities::code_samples` is now true on Linux too, and the
columns are measured there from the kernel's own sampler instead of ETW.
`crates/tm-platform/src/linux/code_samples.rs` is the whole backend;
`crates/tm-platform/src/linux/mod.rs` binds it to
`PlatformActions::process_module_code_samples`, served by the root broker as
the protocol-5 `ProcessCodeSamples` request (`linux-core-service.md`).

- **Per-thread perf clock sampling.** One `perf_event_open` software event per
  thread of the exact process instance (`PERF_COUNT_SW_CPU_CLOCK`, 5 ms
  period, `exclude_kernel` + `exclude_hv`, `PERF_FLAG_FD_CLOEXEC`), each with
  its own 8-data-page ring. One event per thread is forced, not chosen: the
  kernel refuses `mmap` of a ring belonging to an event with `inherit` set
  (`EINVAL`), so process-wide coverage comes from the thread fan-out. No eBPF
  program and no tracepoint is involved.
- **Ring-buffer drain.** A drain resumes at the tail the previous drain stored,
  walks the records the kernel has fully written, decodes `PERF_RECORD_SAMPLE`
  (instruction pointer, then `PERF_SAMPLE_TID`), `LOST`/`LOST_SAMPLES` and
  `THROTTLE`/`UNTHROTTLE`, and stops at the first record that is still being
  written or whose size is nonsensical rather than reading past it. A sample
  naming another pid is seen but never counted. One window per Modules refresh
  and `window_ms` is the time since the previous drain; the events stay open
  between drains, so consecutive windows cover one continuous measurement.
- **Attribution to executable spans.** A sample is credited to the module whose
  `/proc/<pid>/maps` span contains its instruction pointer
  (`ip - base < size` over the inventory sorted by base), against the inventory
  read inside the same generation bracket as the drain so a replaced library
  cannot be credited for an older page. Nothing is symbolized: this is
  execution evidence for the file a page belongs to, and it can credit a
  library that has no thread of its own.
- **Bounds.** 4 sessions, the one idle longest evicted; 64 threads per session,
  the lowest thread ids, with `tracked_threads` reporting the coverage actually
  achieved; 8 data pages per thread ring. A 5000-thread process must not turn
  one page refresh into 5000 kernel events.
- **The thread set is re-read on every drain.** A render thread created after
  the page opened is covered from the next window, and a thread that exits
  between the `/proc/<pid>/task` read and `perf_event_open` (`ESRCH`) is simply
  not covered by that window rather than failing it.
- **Sessions are released on a timer, not by a request.** The service runs a
  2 s maintenance tick that drops any session which has gone 30 s without a
  drain, independent of whether the file tracer is active. Draining also reaps,
  but a drain only happens when a page asks again, so without the tick a closed
  dialog would leave root-owned kernel events attached to another process's
  threads until some unrelated request arrived. A gap longer than the timeout
  therefore starts a fresh session, and that window's `window_ms` covers only
  the new gap.
- **Honest states.** A window with no record yet is *collecting* ("the first
  measurement window is not complete yet"), not zero; a throttled event makes
  `events_lost` `None`, so every count in that window is a lower bound and a
  zero count under it stays "—" instead of reading as a measured idle; zero
  tracked threads and zero decoded records are unavailable; a refused
  `perf_event_open` surfaces as the error text, naming
  `kernel.perf_event_paranoid` (with its current value) when the kernel refused
  for privilege and saying "this kernel has no perf event support" when it
  refused with `ENOSYS`, since no knob helps there. This backend never answers
  `CodeSamples(None)`; the wire keeps it as the "no sampler at all" affordance
  and Linux always has one. A platform without any sampling surface
  (`code_samples: false`: macOS, or any backend keeping the default
  capabilities) renders `CodeSamplesState::Unsupported`, a platform fact rather
  than a privilege the user could fix. Under a refused sample, the module list
  itself still renders.

## Linux parity round (2026-11-26)

Five parallel branches (broker, sensors, client wiring, tray, packaging), each
followed by an independent review and 1-3 fix rounds, then merged and compiled
once (`cargo check --workspace --all-targets` for the host and for
`x86_64-unknown-linux-gnu`). Durable outcomes:

- **A path is not an identity.** The Linux broker authorizes a peer by the
  kernel's `SO_PEERCRED` uid plus the executable's `(st_dev, st_ino)` compared
  against the manifest clients resolved in the broker's own namespace; an
  earlier path-string check was defeated by `unshare -m` + a bind mount. The
  Windows broker already had the equivalent guarantee through its protected
  path + hash manifest.
- **Only transport failure may fall back.** `ClientError::Unavailable` is the
  single fallback-eligible case; a refusal, a failure, or an action frame that
  was fully written is final, so a privileged mutation is never repeated under
  another token. A partially delivered tree kill never escalates at all.
- **A privilege request may not become a stall.** Reads use a 3 s deadline and
  actions 35 s; `status()` is a cache read (no lock across I/O) with a
  single-flighted background probe; the GUI's sensor fallback runs on its own
  thread; the accept path authorizes before queueing; and a refusal is written
  and the request drained inside one 250 ms budget.
- **Honest availability survived every new source.** NVML, hwmon, RAPL, the
  brokered per-file rows and the service status all keep "not measured" as
  absent (never 0), and the first-paint state is `Starting`, not `Stopped`.
- **Linux-only test code needs a compiler in the gate.** `cross_check()` now
  type-checks with `--all-targets`, which is the only thing that compiles
  `cfg(target_os = "linux")` test modules on the Windows host.
- **The Linux half is executed now, not just type-checked** (2026-11-26, WSL2
  Arch): three CI jobs (`ci.yml`) cover the Windows gate, Linux
  tests/clippy/scripts plus the glibc artifact, and `makepkg`'s `.SRCINFO`.
  `packaging/linux/build-artifact.sh` builds the GUI-capable glibc tarball
  natively. A real `pacman -U` found a broker that refused every start (a file
  passed to a directory-chain check) — invisible to the Windows gate by
  construction.

## Four-week review round (2026-11-25)

Every commit from 2026-10-28..2026-11-25 was reviewed by area (Win32 platform, app
shell/settings, tabs and widgets, eframe/egui-wgpu/egui-winit, egui_software/epaint/winit,
Linux platform/installer), and each review was followed by an independent verification
pass. The durable outcomes that outlive the individual fixes:

- **A missing-telemetry sweep found the memory column last.** `MemoryInfo::used_pct` now
  returns `None` for an unreported total and `Aggregates::mem_pct` is optional, so the
  Processes/Users users column, the Performance memory card and page header, the memory
  sparkline and the Committed/Cached/Pool rows all render `—` or a graph gap instead of a
  fabricated zero. The same rule now governs the Process Properties file totals. Treat any
  new average, total or percentage as suspect until it can distinguish "unmeasured".
- **`set_aside` has one rule in both directions:** a file that says something replaces
  `<name>.bad` (newest byte-bearing copy wins), a file that says nothing never replaces
  one. Settings makes the decision where it already knows the INI parsed to no pairs,
  because zero length is not the same question as "holds no settings".
- **`set_aside`'s callers** (`settings`, `app_history`, `startup_impact`) share that rule;
  a contentless store is dropped rather than preserved, and no caller depended on the old
  keep-everything behavior.
- **The software damage frame key must list every global input that changes pixels,
  including the three `debug_*` toggles.** They run after `plan()` hashes the input shapes:
  `debug_paint_text_rects` injects a stroke inside `tessellate_shape` (reached by rotated
  text on the default blit path) and the two clip-rect toggles are applied at the end of
  `tessellate_shapes` (reached by underline strokes). See `render-pipeline.md`.
- **GL device requests are validated against the adapter, not against the target.**
  `small_gpu_footprint` requests `min(8192, adapter.max_texture_dimension_{1,2}d)`; an
  unconditional requirement fails `request_device` outright and leaves the app with no
  window, which is worse than a smaller working surface.
- **Win32 teardown order is clear-while-alive, destroy, then free.** Clearing
  `GWLP_USERDATA` after `DestroyWindow` (or before the `IsWindow` guard) either loses the
  pointer to a freed box or writes into a recycled handle.

## GPU LCD text and Linux fontconfig (2026-11-23)

- **D3D12/Vulkan now have their own LCD font path.** The vendored `egui-wgpu` renderer
  creates a second pipeline with dual-source blending only when the selected device
  actually enabled `DUAL_SOURCE_BLENDING`. It draws only `TextureId::default()` while the
  managed atlas contains the LCD tag and the active mode is non-off. All-`WHITE_UV` solid
  geometry stays on the ordinary pipeline. Grayscale/color glyphs keep the ordinary shader
  arithmetic, every non-font texture stays on the existing pipeline, and Glow or an
  unsupported WGPU device stays grayscale. Device shader/pipeline validation is bounded;
  failure drops only the LCD pipeline and leaves renderer capability false.
- **The atlas contract is now self-identifying.** Every non-empty LCD texel stores
  `(cov_r, cov_g, cov_b, 0)`: neutral, tinted and full coverage share the explicit
  zero-alpha tag, zero coverage stays `(0,0,0,0)`, and premultiplied color glyphs retain
  non-zero alpha. Full atlas replacements recompute the state, partial additions short-
  circuit once true, and BGR is a blend-time swap rather than a second rasterization.
- **Neutral LCD coverage receives contrast.** The previous alpha-min encoding made neutral
  `(c,c,c,c)` look grayscale and skip WGPU's LCD curve. Software direct blits now route
  each texel independently: LCD tags use per-channel coverage, ordinary grayscale/color
  texels use the normal blend. Transformed software text and GPU fallback recover mean
  coverage from RGB.
- **Transform fallback is explicit.** WGPU checks texture derivatives and texel-center
  alignment; rotated, scaled or fractional glyphs render through the grayscale path.
  Software transformed text converts LCD texels to mean coverage before triangle sampling.
- **Capability is wired after window/device creation.** `tm-app` enables the theme
  interlock for the software renderer and for a WGPU renderer whose LCD pipeline exists;
  unsupported WGPU and Glow set it false. `TASKMAN_SUBPIXEL=1` still cannot override that.
- **Monitor moves refresh policy without recreating the renderer.** Windows tracks the
  window rectangle, current monitor identity/rectangle and effective DPI. A change queries
  every monitor intersecting the window; agreement updates only theme parameters, while
  an unavailable query, malformed parameters or conflicting monitor policies disable LCD
  for that window. Moving back to a complete agreement re-enables it.
  `TASKMAN_SUBPIXEL=0` still forces off.
- **WGPU contrast is honored; destination gamma is not claimed.** RGB/BGR and
  `TextOptions::text_contrast` travel through the renderer uniform. Fixed-function
  dual-source blending cannot read the framebuffer, so the nonlinear software
  destination-gamma term remains a documented GPU limitation. The `Locals` uniform is
  explicitly padded to 32 bytes, and Naga parse+validation covers both fragment paths in
  the normal `egui-wgpu` suite.
- **Linux uses the desktop's effective fontconfig policy.** A cached startup query reads
  horizontal `rgba`, `antialias` and `lcdfilter` through a trusted absolute `fc-match`
  path while inheriting the user's KDE/GNOME fontconfig environment. `rgb`/`bgr` enable
  ClearType-like text; disabled antialiasing, unknown/vertical/none orders and malformed
  output fail closed. Default/light/legacy/none map to the fork's filter presets. System
  font lookup uses the same canonical absolute executable and root-owned parent policy;
  one 750 ms deadline caps output at 64 KiB and timed-out children are killed and reaped.
  Linux still has one process-wide fontconfig policy; there is no per-monitor signal.
- **GPU execution remains manual.** The hardware `egui_kittest` tests are ignored unless
  `CLEARCPU_RUN_GPU_TESTS=1`, and they fail if no non-CPU D3D12/Vulkan
  dual-source adapter is present. They are not portable CI coverage.
- **Validated in the integration pass:** `cargo check` for the app/installer, the normal
  `egui-wgpu` unit/Naga suite, and the manual D3D12/Vulkan hardware suite all pass. The
  full release gate and user-visible visual review remain separate final-gate checks.

## Row/total consistency (2026-10-21)

Invariant: a row — a process, an app family, a Users session/app rollup —
can never exceed the header total it is shown under, because both are built
from the same device set with the same "busiest device" rule:

- **GPU:** an engine's load is the SUM of every process's share of it; the
  adapter is its busiest engine, the header the busiest adapter. Per-process
  values cover only the adapters `gpu::merge` produced (the software Basic
  Render Driver is hidden when real hardware exists). Groups aggregate per
  engine through `GpuGroupLoad` (`ProcessEntry::gpu_engines`).
- **Disk active time:** per physical disk — a process's share of THAT disk's
  service time times THAT disk's PDH active %; the row is its busiest disk,
  groups go through `DiskGroupLoad` (`ProcessEntry::disk_active_by_disk`).
  `snap.disks` is one entry per physical disk (`DiskInfo::number`), including
  disks without a drive letter, so header and rows cover the same disks.
- **Network header:** busiest adapter in its busiest direction (full
  duplex); loopback traffic is excluded from per-process bytes.
- **CPU:** "System interrupts" = DPC + ISR time from the same per-core
  records/window as the unattributed residual it is split from.
- **Sorting:** App roots sort by the values their rows display, not by a
  separate subtree sum.

## Sampled module execution and protected inventory (2026-10-26)

- **Modules has two independent evidence axes.** “Threads started here” and
  “Started-thread activity” remain origin-thread evidence. The separate
  **Code samples** and **Sample share** columns use, on Windows, the
  system-profile ETW provider (`SampledProfile`, MOF event type 46 in
  `EVENT_DESCRIPTOR.Opcode`) and attribute the sampled instruction pointer's
  page to the exact process's current module ranges. This is how injected
  hooks such as `rtsshooks64.dll` can show execution on a game/render thread
  despite having zero origin threads. It is sampled execution/share evidence,
  never exact CPU time or symbol-level attribution.
- **Sampling is demand-only and identity-bound.** It runs only while the
  Modules page is visible, uses fixed per-role sessions
  (`TaskMan-Profile-Service|App`), stops after 30 s idle, and is drained
  through the broker's exact PID + creation-time
  `ProcessModuleCodeSamples` request. Long-lived target threads are seeded
  from ToolHelp and maintained by kernel thread start/stop/rundown events; a
  sample header naming the exact target PID can recover a missed thread start.
  The session explicitly enables `SeSystemProfilePrivilege` before
  `StartTrace` and enabling `SystemProfileProviderGuid`; otherwise Windows
  returns `ERROR_PRIVILEGE_NOT_HELD` even when an elevated token holds the
  privilege disabled. The service's SCM required-privilege whitelist must
  include both `SeDebugPrivilege` and `SeSystemProfilePrivilege`; whitelisting
  only the former strips the latter from LocalSystem's service token. Event
  loss or an unqueryable loss count makes counts lower bounds; no decoded
  stream, no known target thread, or page-budget overflow is unavailable,
  never a fabricated zero.
- **Protected module inventory falls back to kernel loader events.** ToolHelp
  module enumeration is still the ordinary path. If access is denied,
  `module_etw.rs` starts a fixed per-role system-logger session with
  `SYSTEM_PROCESS_KW_LOADER`, decodes the version-0 load, compact version-1,
  and full version-2/version-3 Image_Load layouts for the exact PID, applies
  load/unload/DCStart/DCEnd state, and exposes the map only after its initial
  rundown settles with a zero, queryable ETW loss count. The demand-only
  session gets the larger loader buffer set because the system-wide `DCStart`
  burst can exceed the sparse disk/thread session's original buffer ceiling.
  Version 0 has no payload PID, so its load-only record uses the event-header
  PID; unknown versions fail closed. Only target-process paths are decoded;
  decoding every system-wide path made the consumer itself delay the initial
  rundown. This is what lets the service inspect `csrss.exe` modules without
  opening or reading the protected process. The first call returns a collecting
  error; a later Modules refresh returns the complete map, while
  decode/overflow/incomplete states stay unavailable.
- **Normal shutdown releases every ETW session.** The profile and protected
  module owners live in process-static slots, so the GUI and service shutdown
  paths explicitly call `stop_live_etw_sessions`; ETW sessions are kernel
  objects and static destructors do not run at process exit.

## Process identity for protected processes (2026-10-02)

Every Details row that HAS an owner now resolves its user name, SID, elevation
and UAC virtualization. Sources in order (`win/sampler.rs`): the local token
read, the LocalSystem broker's identity-bound `ProcessIdentity` read (protocol
v6 — one bounded payload per PID, bound to the sampled creation time; see
`core-service.md`), the SCM service account, and finally fixed system roles
under EXPLICIT identity evidence (`sampler.rs::RoleEvidence`):

- `VerifiedWindowsImage` — image under `%SystemRoot%` (or Defender's
  directories) with a Microsoft publisher. Gates the boot-critical roles:
  smss/csrss/wininit/winlogon/services/lsass → "SYSTEM", dwm →
  "DWM-\<session\>", fontdrvhost → "UMFD-\<session\>".
- `KernelPseudoProcess` — the kernel's own BARE pseudo-name
  (Registry/MemCompression/Secure System) from
  `NtQuerySystemInformation(SystemProcessIdInformation)`. Those have no image
  file and no token; a real image always resolves to a full device path, so
  the bare name (no directory, no extension) is kernel-produced evidence a
  spoofed image name cannot fake. They report "SYSTEM" and never WOW64.

Nothing else is inferred: an owner no source can prove renders "—". Same rule
for the brokered read — an unanswered identity is retried on a bounded horizon
(`IDENTITY_BROKER_RETRY`) and never guessed.

`win/version.rs` reads FileDescription/CompanyName through each file's own
`\VarFileInfo\Translation` table (UI language first; the English blocks stay as
fallback). Hardcoded English codepages used to blank every binary that ships
only a localized table — on a German Windows that is csrss/smss/wininit/
winlogon/services/dwm/audiodg — which in turn disabled the verified-image
evidence above and blanked exactly those rows' User name/Elevated columns.
Pinned by `windows_core_processes_report_their_owning_account` (live, fails
before on localized systems), `a_windows_core_binary_resolves_its_version_metadata`,
and the `candidate_codepages` unit tests.

## Keyboard interaction model (2026-09-25)

**Focus regions.** F6 / Shift+F6 cycle FOUR egui focus targets on a page
(`FocusRegion` in `app.rs`): search box, sidebar, the page's command buttons
(`finish_toolbar_focus` publishes the current page's button list in Tab order,
enabled commands only), and the page CONTENT; while a toast is up its buttons
are a fifth (`app_ui::toast_stops`, also where Tab goes after a page's table). The Performance tab has no search
box and is skipped. `search::content_focus_id(tab.key())` is that content
target — for a table or the Performance card list it is a single
`Sense::focusable_noninteractive` surface wrapping the whole collection, not
one stop per row, and the active page's key is published under
`tm-active-content`.

**Rules for a new page or dialog** (the whole program must be operable by
keyboard alone):

- A table's id must equal `Tab::key()`: its body and header take focus under
  the table id, while Tab, F6 and the list gates look under the tab key.
- Controls drawn between the header commands and the table (filter chips,
  inline links) must be passed to `app_ui::finish_page_controls` every frame,
  or Tab skips straight from the commands to the column header.
- A row command list must use `menu::context_menu_kb` (Enter, Menu key,
  Shift+F10); plain `context_menu` is mouse-only.
- Only a PAGE's table routes Tab to the shell (`tablekit::on_page`, the
  background layer); in a dialog egui walks the dialog's own controls.
- A list that is not drawn by `scrolled_rows` (the Process I/O file table) is still
  ONE focus target with its own selection; its cells use `Sense::CLICK`.
- Read-only values worth copying go through `details::begin_values` /
  `keyboard_value` (one roving stop), since egui removes labels from Tab.
- A custom-painted control paints its own focus outline, and so does every
  frameless `Button`, egui's color button and a focused list with no selected
  row (`tablekit` draws that one once the user has pressed Tab or F6).
- A focus target that must be found before it is drawn (header, graph, toast)
  is checked with `ctx.read_response`: a request for an absent id lands
  nowhere and the next Tab restarts at the top.
- A dialog ending in a button row pins `app_ui::CONFIRM_DIALOG_SIZE` (the row
  centres itself in all remaining height, so an open size grows to 420 px);
  with variable content, wrap the row in `ui.horizontal` instead.

**Selection is the focus.** The visible selection IS the keyboard focus, the
way native Task Manager behaves: table rows and Performance cards are
click-sensing but never Tab-focusable (`tablekit` allocates them with
`Sense::CLICK | hover`), arrows/Home/End/PageUp/PageDown move the visible
selection from anywhere on the page, and chrome (header cells, splitters,
buttons, charts) keeps Tab. Every list keyboard layer shares the gates in
`search.rs`:

- `nav_gate` (arrows and accumulated type-ahead) requires the page's content
  region to hold focus, plus no open popup and no open dialog.
- `row_action_gate` (Enter/Space row bindings) is `nav_gate` — egui turns
  Enter/Space into a click for whatever holds focus, so a focused widget must
  activate itself, never the row. Page-level call sites additionally stand
  these down while a dialog is open.

Global layer in `app.rs`: Ctrl+Tab / Ctrl+Shift+Tab / Ctrl+1..9 page
switching and the F1 shortcut overlay stand down while a dialog or a popup
is open (`TaskManApp::modal_open` — the same gate as Delete — plus
`Popup::is_any_open`). Enter in the search box commits the page's selection
to the first match under the page's LIVE display order — the same
filtered/sorted model the type-ahead walk uses — and scrolls it into view
(`commit_search_selection`); the field surrenders focus so the arrows take
over; Esc clears globally behind the dialog/popup/help gate. While the field
has focus its lock filter (`SEARCH_FOCUS_FILTER`) keeps Tab AND the arrows —
a Tab-only filter let Left/Right move egui's spatial focus out of the field.

**Charts are focusable and keyboard-scrubbable** (`widgets/chart.rs`).
`keyboard_sample` pins the cursor to a SAMPLE TIMESTAMP rather than an index,
so a live refresh appending samples never slides the selection; it returns
`(index, moved_this_keypress)` and the readout only changes the accessible
value on an actual key gesture. Left/Right step, Home/End jump to the ends.
`chart_multi` spends Up/Down on the series, the CPU logical-core grid spends
it on the core, and only the actively selected member gets a `grouped_sample`
readout — the siblings stay click-only so one focus target drives the grid.
The context menus on the big graphs are gated on `resp.has_focus()`, so a
keyboard-opened one is reachable (Shift+F10 / Menu key).

**Header cells** sort on Enter/Space, open their column menu on the Menu
key, resize with Ctrl+Left/Right (Shift = 32 px instead of 8) and REORDER
with Alt+Left/Right inside the table's `reorderable` range.

Dialog contracts (shared helpers in `app_ui/original.rs`, keys always
consumed BEFORE `Window::show`):

- **Hard-trap destructive confirms** (`consume_dialog_keys` +
  `dialog_button_row`): Tab is consumed and mirrored onto the two-button
  row, and the SAFE button owns the default (Escape and an
  unfocused/disabled Enter resolve to it) — End task, UAC, logoff, unload,
  service control.
- **Tab-through forms** (`consume_dialog_keys_tab_through`): Tab is left to
  egui's focus system, Enter/Space are consumed only while nothing is
  focused, initial focus is anchored on the first control and freshly
  focused controls scroll into view — Settings, Select columns, Process
  properties, Startup properties. An open popup keeps Escape, Enter and the
  arrows; a focused text field keeps Left/Right.
- **The opening press never answers.** egui turns Enter/Space into a click
  without consuming the key, so a dialog opened that way would read it on the
  same frame: `app.rs` (and Process properties for the unload confirmation)
  calls `discard_opening_key_press` before drawing a newly opened dialog.
- **Mirror button row** (`dialog_button_row_mirror`): the app-side focus
  flag follows REAL egui focus instead of pinning it, so Tab can reach the
  affinity dialog's CPU checkboxes.
- **Focus capture/restore** (`capture_focus`/`restore_focus`): a dialog
  remembers the invoking widget on its first frame and hands focus back on
  close.

**Dialogs are genuinely modal.** Every dialog opens with `Window::modal(true)`
— a fork addition (see below) that raises the window to `Order::Foreground`
and calls `memory.set_modal_layer`. The fork's `Focus` now records the
focusable ids it meets ON that top modal layer (`modal_interested`, in Tab
order) and, at `end_pass`, redirects a pending focus request into the dialog
and clamps Tab to its members. This replaced the app-side Tab contracts'
need to guard the background: a focus request for a widget behind an open
dialog lands inside it instead of behind it.

**Screen-reader semantics.** Tables, the card list, the charts, the
Performance splitter and the dropdown arrows build an accesskit tree through
`ui.ctx().accesskit_node_builder` — list/list-item with `position_in_set` /
`size_of_set` / `selected`, the splitter reporting its width, the chart
publishing the selected sample as its `value`. Because the rows and cards are
NOT egui focus targets, their nodes are attached to the collection through
`Context::register_accesskit_parent`; the fork makes that public and repairs
the parent link when it changes after the node was already built (the pointer
used to be recorded before the node existed and silently lost).

Popups on top of a dialog are on their own layer: the fork's clamp accepts
them (`Focus::above_modal_interested`), and `restore_closed_menu_focus` hands
focus back only to a widget of the top dialog. A menu BUTTON pressed by
keyboard requests first-entry focus like a context menu does.

**Headless coverage** is `tm-app/src/app_keyboard_tests.rs`: the real app on
a fake backend, driven by key events. It walks every page (both directions),
dialog and properties page and fails on lost or invisible focus. Add new UI to
it; it cannot judge how an outline looks or what the native title bar does.

Context menus (`widgets/menu.rs`): Tab closes an open menu,
ArrowRight/ArrowLeft open and close submenus, and the Menu/Application key
triggers while any non-text widget holds focus (gate is
`text_edit_focused`, not `egui_wants_keyboard_input`). A menu records the
widget that opened it and `restore_closed_menu_focus` hands focus back once
the popup is gone. Accepted residuals of this model are in
`known-debt.md`.

## 2026-09-24 correctness pass

- Installed core-service upgrades stop and wait through SCM status rather than
  opening the LocalSystem service process for `SYNCHRONIZE`. The GUI's repair
  and switch controls clear their in-flight state on an error. Live upgrade
  and rollback still need disposable-VM validation.
- Windows process `exe_path` comes only from PID-bound handle, SCM, or kernel
  lookups. A same-name file elsewhere on the machine is not an identity and
  cannot select a saved priority or affinity rule. Session 0 or a familiar
  process name alone also does not prove that a process runs as SYSTEM or has
  the SYSTEM SID.
- App History keeps a late deferred-load result and merges CPU/network deltas
  collected while it was loading. Autosave cannot overwrite the previous file
  before that merge. First-sighting rate estimates do not add usage when
  cumulative counters already exist. Unix App History still keys usage by
  executable rather than an exact foreground-window boundary: Linux can
  classify launcher-managed native-Wayland processes by systemd cgroup role,
  but that evidence is not a compositor window inventory, and macOS has no
  collector-side window inventory.
- The GUI's broker telemetry calls use one worker and a two-second response
  deadline. A silent service can make disk/network data unavailable but cannot
  block the whole sampling engine indefinitely. Responses over the bounded
  entry cap are unavailable rather than partial data read as measured zero.

## Background-cost contract (2026-09-19)

A task manager that starts with Windows and lives in the notification area is
a background process for most of its life, and this is what it is allowed to
cost while it is there. Treat every line as a rule, not a description.

- **Nothing machine-wide runs for a surface nobody can see.** `demand_for`
  (tm-app/app.rs) gates on visibility BEFORE it looks at the tab: a hidden,
  minimized or occluded window demands `TelemetryDemand::hidden()`
  (`CORE_PROCESS` alone). The visibility signal is "eframe called `ui` last
  frame", which covers all three cases without asking the window system.
- **Why that matters:** `PROCESS_NET` and `PROCESS_DISK` are real-time kernel
  ETW sessions. With `default_start_page = processes` + `close_to_tray` +
  `start_with_windows` — an ordinary configuration — the machine used to trace
  every disk request, every network datagram and every thread start for the
  whole logon session. Measured 2026-09-19 on the dev box: ~1.25 MB/s of
  kernel trace buffers produced, flushed and consumed continuously.
- **Accepted consequence:** App history stops accumulating NETWORK bytes while
  the window is away. Accumulated CPU time is a counter on the process itself
  and keeps working. This is deliberate; see `demand::hidden`.
- **The hidden tick is `HIDDEN_INTERVAL` (5 s), not paused.** Safe because the
  Performance charts anchor every point on its own `t_ms`
  (`widgets::chart::x_on_axis`), so a sparser series plots where it belongs
  instead of being stretched, and `AppHistoryDb::observe` already scales by the
  engine's current interval. Restoring the window forces one immediate sample.
- **The sampler yields while hidden without risking memory-eviction traps.**
  `surface_visibility_transition` only enters background mode when BOTH the main
  window AND the Windows taskbar monitor are hidden (`!(main || taskbar)`). On
  Windows, `prioritize_control_plane` raises the process to
  `ABOVE_NORMAL_PRIORITY_CLASS`, disables Windows 11 Power Throttling (EcoQoS)
  on the process and control threads (`UI`, `tm-engine`, `tm-taskbar`,
  `tm-service` broker workers), and keeps active threads at
  `THREAD_PRIORITY_ABOVE_NORMAL`. When truly hidden, `win::set_sampler_background`
  lowers `tm-engine` to `THREAD_PRIORITY_LOWEST` (base priority 8, equal to
  normal workloads) with normal memory priority instead of
  `THREAD_MODE_BACKGROUND_BEGIN` (which forced `MEMORY_PRIORITY_VERY_LOW` and
  trapped in-flight ticks under RAM testers), and `wake_sampler_priority`
  restores active priority out-of-band on reveal. Linux calls best-effort
  `setpriority(PRIO_PROCESS, 0, -5)` when permitted by root or `RLIMIT_NICE`.
  Windows slow/cross-process telemetry providers (`AsyncPdhCollector` with 15 s
  freshness expiry, `service_catalog_cached`, and `windows_enum`'s async
  UWP AUMID + `SendMessageTimeoutW` prober) run off `tm-engine` so stalled
  kernel/shell/service subsystems never freeze CPU/RAM/process/taskbar updates.
- **Linux honours the same mask** (2026-11-25). `LinuxCollector::set_demand` →
  `linux_telemetry::providers` selects GPU counters (`any_gpu`), the
  `/proc/diskstats` read (`DISK_RATE`, with a `forget()` so the resumed window
  reads "—" instead of a rate across the gap) and the per-CPU current-frequency
  probe (`CPU_SPEED`). The adapters, the disk list and the process table are
  always filled, as Windows fills them at every demand. One deliberate
  difference: with `CPU_SPEED` off Windows still publishes a sysinfo frequency
  (it gates only its PDH counter and falls back to sysinfo when that counter
  cannot be opened), while Linux publishes "—" — it has no measured counter to
  gate, and the probe it would run is a `scaling_cur_freq` read per CPU, or on a
  cpufreq-less host the whole `/proc/cpuinfo` per CPU.
- **System-wide hooks exist only while the feature that needs them does.**
  - `WH_KEYBOARD_LL` is installed only while TaskMan is the registered Task
    Manager replacement, and removed when it is not. A `RegNotifyChangeKeyValue`
    watch on the IFEO root drives the transition — no polling, and no registry
    read on the input path. The hook callback allocates nothing, locks nothing
    and reads one atomic; everything else happens on `tm-hotkey-worker`.
  - `tm-hotkey-hook` is exempt from EcoQoS
    (`SetThreadInformation(ThreadPowerThrottling, ControlMask=EXECUTION_SPEED,
    StateMask=0)`). It is the ONE thread pushed that way, and it is the
    opposite of what the sampler gets, for the opposite reason: it is not doing
    TaskMan's work, it is on the path of every keystroke on the desktop.
    `THREAD_PRIORITY_HIGHEST` does not cover this — priority picks which
    runnable thread runs, QoS picks how fast the core under it is clocked, and
    Windows throttles a process it considers background, which is what a tray
    icon is. Scoped to the thread on purpose; the PROCESS must stay
    system-managed or `set_sampler_background` is undone.
  - Nothing blocking runs on `tm-hotkey-hook` while a hook is installed. Between
    `SetWindowsHookExW` returning and the next `GetMessageW` there is no
    keyboard input on this machine, so `set_hook` logs BEFORE installing and
    only after removing.
  - The strict-topmost `SetWinEventHook`s are down to `EVENT_SYSTEM_FOREGROUND`
    and `EVENT_OBJECT_SHOW`, and are unhooked when always-on-top is switched
    off. `EVENT_OBJECT_REORDER` was removed: it fires for z-order churn inside
    other processes' windows (lists, trees, tab strips) and every one of them
    cost a cross-process marshal into this process before the callback could
    decide it was uninteresting.
- **Merging input queues is opt-in, and `tm-hotkey-worker` is the only caller.**
  `AttachThreadInput` makes two threads stop responding together (MSDN), and the
  queue being merged with is the FOREGROUND application's — the game or editor
  the user is typing into. So `window_chrome::force_foreground` does NOT attach;
  `force_foreground_attached` does, and only the hotkey worker may call it,
  because it is the only caller that pumps its own queue. Inside it: both the worker
  and target UI threads are attached to the foreground thread during activation (Windows
  restricts `SetForegroundWindow` so that the target window's thread itself must have
  foreground rights), the worker pumps messages while polling `GetForegroundWindow() == target`
  up to a bounded 60ms deadline, and immediately detaches both queues. 3D games confine
  the mouse cursor with `ClipCursor`, so `force_foreground_attached`, `sync_foreground_focus`,
  and `activate_owned` also call `ClipCursor(None)` to unclip mouse input.
  A hung target cancels everything and a hung foreground cancels the merge. It
  does NOT show/restore/raise: the UI thread answers the same hotkey through
  its show request and does that itself (behind the anti-flash cloak).
- **Nothing waits on another thread's window without a way out.**
  `force_foreground` is synchronous only on the window's own thread; from any
  other thread it uses `ShowWindowAsync`/`SWP_ASYNCWINDOWPOS` and skips a
  target `IsHungAppWindow` reports. A cross-thread `ShowWindow`/`SetWindowPos`
  waits with no timeout, and the target is TaskMan's own UI thread — the one
  thing that may be wedged when a task manager is wanted.
- **Ctrl+Shift+Esc is only swallowed when something will answer it.** The hook
  passes the combo through to Explorer until the main window is published
  (`hotkey_hook::set_target_window`, fed by `instance::publish_window`), while
  `WORKER_BUSY` says the previous press is still being served, and while
  `UI_STALLED` says the UI did not answer the last one. Explorer then starts
  the IFEO launcher, whose handshake finds a wedged instance unresponsive and
  opens a fresh one. The worker serves a swallowed press until the UI
  confirms it (`instance::acknowledge_show` → `hotkey_hook::notify_shown`),
  with the launch handshake's stages and deadlines (`FIRST_ACK_MS`, WM_NULL
  probe, `EXTENDED_ACK_MS`); a UI that provably does not pump gets
  `UI_STALLED` plus a fresh `--instance-unresponsive` instance, so a swallowed
  press is never a black hole. The attached activation runs AFTER that
  confirmation, when the UI has restored the window: `force_foreground_attached`
  refuses a minimized target, because Windows hands an activated minimized
  window the foreground without restoring it, and the UI's restore that
  follows has no foreground right over a fullscreen game (2026-10-21: a
  minimized TaskMan stayed behind DOOM; `a_minimized_window_is_never_activated`
  shows `SetForegroundWindow` succeeding on an iconic window without the
  check). A tray-hidden window is still activated up front too. Each served
  press logs one line (`Ctrl+Shift+Esc answered by the hook`, `waited_ms`,
  `moves_to_front`, `activated`, `in_front`, `minimized`).
- **The hook keeps itself at the head of the `WH_KEYBOARD_LL` chain.** Windows
  calls the newest low-level hook first, and one that returns non-zero
  without `CallNextHookEx` hides the key from every older hook and from shell
  hotkeys. TaskMan's hook dates from logon, so games using the "disable
  shortcut keys" pattern starve it (DOOM Eternal: `win_notaskkeys` hook eats
  Escape whenever Ctrl is held — verified by disassembly 2026-10-21). On the
  keydown that completes a fresh Ctrl+Shift chord (`completes_chord`; prior
  async state, so repeats and the other side of a held modifier do not count)
  the callback installs a fresh copy (`begin_move_to_front`) and posts
  `WM_RETIRE_HOOK` so the loop removes the old copy; the Escape that follows
  therefore reaches TaskMan first, race-free. Never two copies beyond that
  one message; failure to post undoes the move. A launch handing off to the
  instance (`instance` show listener → `request_move_to_front`) re-installs
  too, which also restores a hook Windows silently dropped after a
  `LowLevelHooksTimeout` miss. Consequence: tools that deliberately grab
  Ctrl+Shift+Esc with a newer hook (remappers, kiosk/exam lockdown) no longer
  get it while the replacement is enabled.
- **No `ViewportCommand::Focus` on the restore path, ever.** winit's
  `focus_window` ends in `force_window_active`, which `SendInput`s a synthetic
  left-Alt press and release into the system input stream. That Alt lands in
  whatever still holds focus — on this path, by definition another application
  — and a bare Alt opens the menu bar in Explorer, browsers and most Win32
  apps, swallowing the user's next keystroke. `force_foreground` does strictly
  more and injects nothing. The `if !window.has_focus()` guard does not help:
  `has_focus` is a cached flag updated by window messages and the UI thread has
  not pumped yet at that point. (Unpatched upstream behaviour in
  `vendor/winit`; deliberately fixed on our side instead of adding a second
  fork patch.)
- **TaskMan refuses to suspend or throttle itself.** `process_ops::refuse_self`
  rejects Suspend, priority, affinity and Efficiency mode aimed at
  `std::process::id()`, and `app.rs` skips its own pid when replaying saved
  per-image rules. Not paternalism: while the replacement is registered those
  changes stall or throttle the thread every keystroke on the desktop goes
  through, and the UI that would undo it is the one being stopped. The
  repairing directions (resume, Efficiency mode off) stay allowed.
- **The broker's trace watchdogs die with their trace.** `spawn_trace_watchdog`
  (core_service.rs) sleeps straight to the idle deadline and returns once it
  has stopped the session, instead of polling every 5 s for the service's
  lifetime.

Measured non-findings, recorded so they are not "fixed" again:

- `DwmGetWindowAttribute(DWMWA_CLOAKED)` is ~20 ns per call (served from a
  shared section, not an RPC into `dwm.exe`). Calling it per visible top-level
  window per tick is free; do not add a staleness-prone cache for it.
- A keyword mask on `Microsoft-Windows-Kernel-Network` changes nothing: all 22
  of its events carry `KERNEL_NETWORK_KEYWORD_IPV4` (0x10) or `..._IPV6`
  (0x20), so `match_any_keyword = 0` and `0x30` subscribe to the same set. Only
  an `EVENT_FILTER_TYPE_EVENT_ID` filter could narrow it to the eight data
  events; not done, and it has no automated coverage (the per-process network
  integration tests need elevation and live traffic).
- PDH is not the sampler's cost: `GPU Engine(*)` over 522 instances collects in
  0.35 ms, `PhysicalDisk(*)` in 0.06 ms. The per-tick CPU is core process
  enumeration, which is why the hidden path stretches the interval and lowers
  the thread's priority rather than only dropping providers.

## Recently landed (2026-09-17 — UX overhaul: dialogs, discoverability, Startup impact)

An audit pass against native Task Manager conventions, implemented in seven
batches (see `log/recent.md` 2026-09-17 for the commit-level detail).

- **Every confirmation dialog follows the Windows keyboard contract.** The
  SAFE button owns the default: Escape and an unfocused Enter resolve to
  Cancel/Close, and a focused-but-disabled primary falls back to safe too.
  Keys are consumed before `Window::show` so egui's focused-button activation
  cannot double-fire. The End-task dialog now focuses Cancel (it used to
  default to End task, making Enter the kill key), and the UAC dialog's
  Enter-means-Apply path is gone. Shared helpers:
  `app_ui::{consume_dialog_keys, dialog_key_decision, dialog_button_row}`.
- **Startup impact is measured, not a placeholder.** `tm-core::startup_impact`
  accumulates per-image CPU-time and disk-I/O deltas across the boot window
  (120 s) from the sampler's kernel counters and classifies with Microsoft's
  documented thresholds (Low < 300 ms AND < 292 KB; High > 1 s OR > 3 MB).
  Persisted per image; a session that starts after the window leaves the
  column honestly "Not measured". Research note: startup impact is NOT in
  SRUM — SRUDB.dat holds hourly App History aggregates — so it cannot be read
  from there (see `log/recent.md` 2026-09-17).
- **Memory composition bar** (in use / modified / standby / free + legend) on
  the Performance Memory page, from
  `NtQuerySystemInformation(SystemMemoryListInformation)` — a hand-written NT
  class and struct in `win/perfcounters.rs`, pinned by a live kernel test.
  `MemoryInfo` gained `modified_bytes` / `standby_bytes` / `free_bytes`
  (0 = unreported; the bar is then not drawn).
- **GPU memory is two graphs.** `HistoryPoint` now carries a named
  `GpuHistoryPoint` with dedicated and shared usage; the page plots dedicated
  (scaled to VRAM capacity) and shared (scaled to the observed peak with a
  half-of-RAM floor, since Windows publishes no shared limit) separately, the
  way native Task Manager does.
- **Context menus are keyboard-navigable**: a keyboard-opened menu focuses its
  first enabled entry and arrows/Enter/Space ride egui's focus system. The
  focus request is keyed by POPUP id because the popup's first frame is a
  sizing pass (`ui.is_enabled()` false for every entry).
- **Gestures and discoverability**: double-click opens a Processes row on
  Details (a group row lands with all members selected); the searched-out
  table says "no matches"; Details explains every source-gated "—" on hover
  and shows a branch glyph while the Name column is in its tree state;
  Memory/Disk/Network graphs answer right-click with a time-window menu; the
  selected Performance resource persists; truncated text cells expose their
  full value as a row tooltip.
- **Services** gate their actions on the service's real state and confirm
  Stop/Restart; **Users** explains disabled session actions instead of staying
  silent; **App History** confirms the history wipe; **Startup** rolls an
  optimistic toggle back if the SCM write fails; the Settings "Advanced" block
  and the remaining hardcoded strings are localized.

## Recently landed (2026-09-11 — disk attribution, graph readout, network units)

- **The two disk columns say what they measure, and their header total is
  real.** `Disk` / `Disk activity` became `Disk I/O` (`Datenträger-E/A`) and
  `Disk active time` (`Aktive Datenträgerzeit`): the first is the I/O BYTES a
  process asked for, cache hits included, and the second is its share of the
  time the disks were really busy — the Performance page's Active time, split
  per process. Both headers state that machine total, and it was a lie: the
  Windows sampler published `DiskInfo::active_pct` as `0.0` whenever the
  `PhysicalDisk` PDH group was not collecting, and only the Performance page
  ever asked for `DISK_RATE`. One PDH keep-alive (30 s) after leaving that
  page, both disk totals read a confident "0 %" above rows showing a process
  at 51 %. `active_pct` is `Option<f32>` now (unknown renders "—" in the
  header and in the Performance card and Active time stat), and every page
  that shows the columns requests the counters that measure them.
- **"Which process is causing the disk activity" is answerable.** The
  Performance page's Active time had no counterpart on Processes/Details: the
  I/O read/write columns are the kernel's `IO_COUNTERS`, which count cache
  hits, sockets and named pipes and miss paging I/O entirely. The
  `Disk active time` column shows each process's share of the disk service
  time actually spent, measured by `win/disk_etw.rs` from
  `Microsoft-Windows-Kernel-Disk` and hosted by the broker (protocol v4) so an
  unelevated GUI gets it. Details additionally offers `I/O operations/s` and
  `Hard faults/s`, which need no session at all — both come from the same
  `NtQuerySystemInformation` table the CPU accountant already reads.
- **Every Performance graph has a value readout at the cursor.** egui's
  `on_hover_text` anchors to the widget, so on a full-width chart the box
  appeared near a corner and moved from graph to graph; `chart.rs` paints its
  own on the tooltip layer at the pointer, with a colour swatch and name per
  series, the sample's age, and a marker on the sample being read.
- **Chart frames are pixel-snapped** (one physical pixel wide, rounded rects,
  hairlines on pixel centres). The per-core grid was the visible case: its
  cell size is `(width - gaps) / columns` and therefore always fractional.
  Table column guides follow the same rule (`tablekit::guide_width` +
  `GuiRounding::round_to_pixel_center`) and so do the heat band's own cell
  separators (`heat_separator_x`): the band paints over the row divider, so
  inside the numeric block those are the lines a reader sees.
- **Ethernet reads in bytes.** Card, chart scale, readout and Receive/Send
  stats use KB/s and MB/s; only the negotiated link speed stays in bits, now
  switching to Gbps above 1000 Mbps. Byte-rate charts also scale to a rounded
  maximum (`format::nice_rate_max`) so the scale stops moving every tick.
- **Graph captions carry the configured window** instead of a hardcoded
  "60 seconds" that was wrong at every other setting.

## Recently landed (2026-09-09 — native-aligned classification, service names, user identity)

- **Process classification follows native Task Manager's conservative rule.**
  System = kernel pseudo-processes, core OS images (`svchost.exe`,
  `csrss.exe`, `dwm.exe`, `conhost.exe`, ...) or `IsProcessCritical`;
  everything else is Background unless it owns a visible window. WMI Provider
  Host, SmartScreen, `fontdrvhost.exe`, `TextInputHost.exe`, `WUDFHost.exe`,
  the shell brokers (`RuntimeBroker`, `dllhost`, `taskhostw`) and
  windowless `powershell.exe`/`cmd.exe` are Background again, matching a
  side-by-side native screenshot. Superseded in part on 2026-12-03 (see the
  Processes findability round): windowless `explorer.exe`, `sihost.exe`,
  `ShellExperienceHost.exe` and Hyper-V's `vmmem`/`vmmemWSL` are Windows
  processes. The Microsoft-publisher/Windows-path test
  survives only as a spoof guard for core image names; the list lives once in
  `tm_core::classify::is_core_os_image`, which the sampler's tree boundaries
  and the Processes page share.
- **Service hosts are named.** The SCM catalog maps PID → hosted service
  display name(s) and PID → configured account. `svchost.exe` rows read
  `Service Host: Windows Update`; the Windows section still collapses them
  into one expandable `Service Host [N]` row (no per-service spam), whose
  expanded children are individually named and whose tooltip lists every
  hosted service. `ProcessEntry.service_name` is populated, so search and
  Process Properties use it too.
- **User identity is exact.** `process_ops::token_identity` returns the token
  user SID alongside the account name; well-known accounts get one canonical
  spelling (`SYSTEM`, `LOCAL SERVICE`, `NETWORK SERVICE`) regardless of OS
  language, and session-0 hosts whose token cannot be opened take their account
  from the SCM catalog instead of the old blanket "SYSTEM". Protected
  processes (`csrss`, `dwm`, `winlogon`, NVIDIA's session container) refuse
  `OpenProcess` entirely and even `WTSEnumerateProcessesEx` returns a null
  SID for them; a windowless **same-image child of a catalogued service**
  inherits that service's account (`NVDisplay.Container.exe` session 1 →
  SYSTEM), which is the only authoritative source for those helpers. Details
  gained an optional **User SID** column and Process Properties a User SID
  row, so `S-1-5-18`/`S-1-5-19`/`S-1-5-20` and `NT SERVICE\…` are
  distinguishable.
- **UWP/Store apps are attributed to the app.** An `ApplicationFrameWindow`
  is attributed to the process owning its hosted `Windows.UI.Core.CoreWindow`;
  the ghost frame a closed app leaves behind (cloaked, no hosted child) is
  ignored. While a view is minimized the shell detaches the `CoreWindow` and
  cloaks it, so the still-uncloaked frame and the parked `CoreWindow` are
  paired through their application user model id — the app stays in Apps with
  status "Suspended" without the shared `ApplicationFrameHost.exe` broker ever
  becoming an App row. A cloaked `CoreWindow` no frame claims is NOT an App:
  `TextInputHost.exe` and a closed-but-resident `SystemSettings.exe` both keep
  one alive and belong in Background processes.
- **Services → Go to details** navigates to the running process (the reverse of
  the existing Processes → Go to service(s)).
- Fixed pre-existing rustfmt drift in `app_ui.rs` and `explorer_restart.rs` so
  the formatting gate is green.

## Recently landed (2026-09-01 — owners, multi-select, GPU engines, chrome)

Ten reported gaps in one pass; `log/recent.md` carries the root causes.

- **Process owners resolve natively.** `process_ops::token_identity` reads
  `TokenUser` through `PROCESS_QUERY_LIMITED_INFORMATION` (memoized per SID,
  because `LookupAccountSidW` can reach a domain controller) and the kernel
  process table now supplies `session_id` for the protected processes no handle
  opens. The Details User column was "—" for most of session 0.
- **Search covers every field a person would search by** — description, user,
  service name, image path and command line on top of name/publisher/PID —
  cheapest field first. Startup and Services use the same `Query`.
- **Process dumps offer Minimal, Limited, Normal, and Full levels** via a context
  submenu on Processes and Details, matching System Informer / Process Hacker.
  `Normal` writes full memory, handle tables, thread info, memory info, and unloaded
  modules (standard Task Manager / `procdump -ma` debuggable dump with fallback to
  reduced memory if target address space walk is refused). `Minimal` captures thread
  info and data segments for a compact footprint; `Limited` captures full memory
  without handle tables or trace data; `Full` captures all virtual memory pages,
  thread contexts, tokens, handles, headers, and auxiliary registers.
- **Multi-select** on Processes and Details (`selection.rs`): native list-view
  gestures, identities not indexes, fan-out limited to repeatable commands, and
  a confirmation that names every target when there is more than one.
- **Per-GPU-engine graphs** with a "change graph to" context menu, so NVENC is
  answerable while the 3D engine is pinned (the adapter number is the busiest
  engine, not a sum).
- **Application grouping on Processes** uses explicit virtual aggregate rows: a
  collapsed group reports the summed CPU/memory/disk/network of all represented
  processes, while expansion shows every real process — including the former
  root/head — underneath with only its own values. It keeps foreground executables visible unless
  ownership is positively established (same image, or helper-like + matching
  publisher), treats common game/app launchers as launch surfaces rather than game
  owners, and collapses repeat runs of one image under one parent — including
  `svchost.exe` service hosts, which remain individually accessible when expanded.
- **Native caption** painted to match the strip below it, with immersive dark
  mode and the Windows 11 backdrop request. The limits are in `known-debt.md`.
- **Always on top is strict on Windows.** In addition to the toolkit window
  level, WinEvent foreground/show/reorder notifications reinsert TaskMan at
  the front of the topmost band without activating it, so the taskbar and
  ordinary topmost windows cannot remain above an opted-in TaskMan window.
  When the setting is enabled at startup the main window is created in native
  Task Manager's window band 16 (`CreateWindowInBand`, via the vendored
  `vendor/winit` patch), which is above the Start menu's band 6. A band-16
  window is permanently topmost and cannot be demoted, so the settings dialog
  shows "Takes effect at the next start." while the live toggle differs from
  the startup value; runtime toggling applies ordinary band-1 topmost.
- **Built-in Task Manager stays reachable.** A top command-bar button launches
  Windows Task Manager even while TaskMan's IFEO replacement is enabled; it
  uses the debugger-create bypass and immediately detaches rather than racing
  by temporarily removing the replacement registration.
- Window drags from the strip below the caption start on the button press, the
  search box has a clear button, and the dense list rows are 20 px.
- **No white flash when the window appears, on any path.** Cold start, tray and
  taskbar restores all go through the presentation gate
  (`tm_platform::install_present_gate`): the window is created hidden, cloaked
  (`DWMWA_CLOAK`) inside the creation callback, and re-cloaked from a WndProc
  subclass on `WM_SHOWWINDOW`, `SWP_SHOWWINDOW`, `SC_RESTORE`/`SC_MAXIMIZE` on a
  minimized window and the `WM_SIZE` restore that follows. The uncloak is
  `present_gate_release` alone, from the frame after a painted one, bounded by
  8 frames / 2 s. The client area is erased with the app background (winit's
  class has `hbrBackground: 0`) and the caption/border are applied at creation,
  so even a frame that slipped through would be app-coloured, not system white.
  Design and message coverage: `render-pipeline.md` § Presentation gate.
- **GPU-resident state follows visibility.** Hiding the last surface to the
  tray/minimized state/occlusion drops the WGPU surface, renderer, texture cache
  and device while app logic continues; the visible path recreates them lazily
  and replays CPU texture snapshots. Visible sessions use memory-oriented wgpu
  allocator hints and a bounded D3D12 descriptor heap.
- **egui's scroll-edge fades are off.** They read as shadows lying on the
  tables.
- **Row names split by page**: Details shows the image name only
  (`svchost.exe`), Processes shows `Description (image.exe)`. Process counts
  use square brackets on Processes (`Microsoft Edge (msedge.exe) [24]`,
  `Apps [7]`) so they cannot be read as an image name.

## Recently landed (2026-09-01 — CPU renderer and ClearType text)

egui comes from our own fork, [egui-clearcpu](https://github.com/aufkrawall/egui-clearcpu). Two things that stock egui
cannot do are implemented there; `llm-wiki/render-pipeline.md` is the design and the
fork's [FORK.md](https://github.com/aufkrawall/egui-clearcpu/blob/clearcpu/FORK.md) is the divergence inventory and rebase runbook.

- **A native CPU renderer.** New `egui_software` crate plus
  `eframe::Renderer::Software`, presenting through `softbuffer` (`CreateDIBSection`
  + `BitBlt` on Win32). It reimplements `egui_glow`'s pipeline rather than
  inventing one, so a golden-image diff against the GPU is a valid test. Idle cost
  in the tray is 0.04 cores -- the same as wgpu and glow, i.e. rendering is
  effectively free and what remains is the sampling engine.
- **Sub-pixel (ClearType-like) text**, which the debt list called impossible. Glyphs are
  rasterized at 3x horizontal resolution, filtered to per-channel coverage, and
  blended per channel with gamma and enhanced contrast taken from
  `IDWriteRenderingParams` for the monitor -- including the user's own
  `cttune.exe` calibration. It is gated on the display, the user's font-smoothing
  settings, and per-monitor DPI awareness, because enabling it where it is not
  valid looks worse than grayscale. D3D12/Vulkan gained a capability-gated
  dual-source pipeline on 2026-11-23 (see the top section); Linux uses the
  desktop's horizontal fontconfig order/filter.
- CPU rendering is the default. Graphics settings can select D3D12 on Windows,
  Vulkan on Linux, and Metal or OpenGL on macOS. The saved choice applies at
  the next launch. WGPU falls back to native CPU rendering if it cannot start.
- The fork has its own quality gate, run in its own repository: `cargo clippy
  --workspace` here does not reach it.
- `tools/measure-cpu.ps1` measures the app's own CPU cost per renderer.

## Recently landed (2026-08-31 — identity/priority fallback, tray, tree sort)

- Windows prefers 100-ns creation timestamps from the kernel process table
  or a process handle. The kernel table also supplies base priority when
  opening the process fails.
- Unix collectors verify the process generation across the telemetry refresh
  before publishing an action token. macOS verifies the native executable
  identity at microsecond resolution. Linux keeps boot-relative
  `/proc/<pid>/stat` ticks as the token and derives wall time separately.
  The `ProcessEntry::creation_identity()` accessor supplies the right token
  to selections, actions, and per-process history.
- Linux tree termination walks `/proc` parent links together with those
  creation ticks, rejects a child older than the process currently reached
  (a recycled PPID), and delivers `SIGTERM` to descendants child-first and then
  the selected root. Every signal is identity-checked at delivery and uses
  `pidfd` when available; a target that exits mid-action is already done.
  "End task" is two-phase (`process_tree::KillMode`): targets still running
  their recorded generation 2 s after `SIGTERM` get `SIGKILL` (a zombie counts
  as gone). "Force kill" (Linux only, `Capabilities::force_kill`) sends
  `SIGKILL` at once. The mode survives the broker (`ActionRequest::Kill.force`,
  serde-defaulted) and the pkexec helper (`kill-force` action marker).
- The Details process tree is no longer a mode. It IS the Name column's third
  sort state; clicking any other column leaves it and sorts purely by that
  column. `details_tree_view` migrated into `details_tree_hierarchical`.
- Tray: a single left click restores the window, and the notification-area
  menu follows the app's light/dark theme (undocumented uxtheme ordinals 135
  and 136 — the only way Windows themes popup menus).

## Recently landed (2026-08-31 — menu/scroll-bar/tree polish)

- Context menus are drawn by `widgets/menu.rs`: uniform 28 px full-width rows
  with no gaps, a painted check gutter instead of checkbox widgets, and
  submenus in the same style. Every tab's menus and the `…` overflow menus go
  through it. The subject caption (`menu::title`, e.g. the process name) is
  unpainted, full-strength text closed off by a separator: it never lights up
  under the cursor, which is what marks it inert. Painting it is a rejected
  approach — an outlined chip read as a text field and a filled band as a
  selected row, and dimming the text only hurt legibility. Separators derive
  their hairline from the popup surface (`menu::hairline`), not `pal.stroke`,
  which is mixed for the window background and vanishes on a popup.
- Scroll bars reserve their lane (`floating_allocated_width`) instead of
  painting over the last ~14 px of content. `tablekit` mirrors the body's
  reservation onto the header so the two stay aligned.
- Priority / efficiency-mode / UAC-virtualization changes now invalidate the
  sampler's per-PID attribute cache and refresh AFTER the action lands, so the
  menu stops showing the old value for up to ten seconds.
- The Details tree gained a third sort state: a third click on the sorted
  column (or View ▸ Strict hierarchy) drops the column sort and orders
  siblings by creation time — a literal hierarchy, like System Informer.

## Recently landed (2026-08-31 — per-process network without elevation)

- Broker protocol v2 adds one read-only `ProcessNetworkCounters` request. The
  LocalSystem service hosts the ETW trace and answers a bounded aggregate, so
  the ordinary unelevated GUI shows real per-process rates. This reverses the
  documented "no telemetry endpoint" invariant on purpose; the reasoning and
  the constraints that keep it narrow are in `core-service.md`.
- ETW session names are fixed per role. A pid in the name meant every killed
  process leaked a session, and enough orphans stop Windows delivering events
  to the provider at all — which presents as "nothing uses the network".

## Recently landed (2026-08-31 — per-process network)

- **Engine fix that made it visible:** a parked lazy engine used to discard
  every command except `Start`, so the demand the UI sends on its first frame
  (before the engine starts) was lost, and since `update_demand` only re-sends
  on change, `PROCESS_NET` never reached the collector. Pre-start `SetDemand`
  and `SetInterval` are now honored, with regression tests.
- The Network column uses 1024-based KB/s / MB/s like the Disk column rather
  than TM's fixed Mbit/s, in which real per-process traffic always read "0,0".

- `win/net_etw.rs` supplies the Processes/App History Network column from a
  private real-time ETW session on `Microsoft-Windows-Kernel-Network`,
  accumulating the payload `(pid, size)` prefix of the TCP/UDP data events.
  The event-header PID is deliberately NOT used — kernel network events fire
  in System context.
- Requires administrator rights. Unelevated, the session never starts and
  every process keeps `None` → "—", with a hover explanation; availability is
  all-or-nothing so a fabricated zero can never appear.
- Demand-gated on `TelemetryDemand::PROCESS_NET`, so the session exists only
  while a page that shows the column is visible. Measured overhead 4.0 % of
  one core versus ~3 % without.

## Recently landed (2026-08-31 — text rendering and graphics mode)

- **Text**: Segoe UI Variable (`SegUIVar.ttf`, pinned `wght=400`/`opsz=10.5`)
  replaces the Win10 static Segoe UI, and a new `text_smoothing`
  (`sharp` default / `standard` / `smooth`) controls both halves of glyph
  weight: the coverage→alpha ramp in the visuals' text options and the
  grid-fitting target in each face's `FontTweak`. epaint's defaults switch
  horizontal grid-fitting OFF and lift dark-mode coverage by `2c − c²`, which
  together produce the "blurry and fat" look; `sharp` reverses both. Applies
  live, no restart.
- **Sub-pixel (ClearType) rendering stayed impossible at that time (superseded
  2026-09-01 by the fork's RGB atlas and per-channel blend)** — epaint's glyph atlas
  is single-channel and both renderers blend with one scalar alpha. Measured:
  0 RGB channel spread in our text, visible fringing in the reference Task
  Manager capture. See `known-debt.md`.
- **`render_mode`** is `cpu` (default on Windows and Linux), `d3d12` (Windows),
  `vulkan` (Linux), `metal` (macOS), or `opengl`; the legacy `auto`,
  `software`/`warp` and `compatibility` spellings are still accepted on load.
  It is read once at startup: a GPU choice that cannot initialize falls back
  to CPU, Settings offers only the modes the current build compiles, and a
  stored mode the platform does not offer is used as a local fallback without
  being rewritten on disk. `TASKMAN_GPU` overrides the saved preference for
  one launch; `TASKMAN_RENDERER` pins a specific compiled backend
  (`cpu|d3d12|vulkan|metal|opengl|software|wgpu`) for diagnostics.

## Recently landed (2026-08-31 — table look, status glyphs and tree)

- **Efficiency mode was never detected.** `GetProcessInformation` with
  `ProcessPowerThrottling` requires `PROCESS_POWER_THROTTLING_STATE.Version`
  set on INPUT; a zeroed struct fails with `ERROR_INVALID_PARAMETER` for
  every pid, so `power_throttled` was `None` system-wide. Fixed in
  `process_ops::efficiency_mode_state` and pinned by an integration test.
  The flag now refreshes on its own 2 s sub-TTL inside the 10 s attribute
  cache, because it is a live status, not a slow-changing attribute.
- **Heat map.** Every numeric cell is painted from a continuous
  `theme::heat_blue` gradient whose floor is `heat_base`, so idle processes
  no longer leave unpainted holes in the blue band. The curve is ease-OUT:
  intensities are normalized against the column maximum, and the previous
  ease-in curve collapsed everything but the top consumer onto the base tint.
- **Row hover reaches the value columns.** `TmTable::row` records its
  selection/hover fill; `heat_cells` re-applies it over the opaque blue band
  it paints. Light mode uses a dark wash instead of an invisible white one.
- **Status column glyphs on Processes**: orange pause (suspended) and green
  leaf (efficiency mode), with the wording in the row tooltip; only
  "not responding" stays as text. A collapsed group row (`Brave Browser (24)`)
  aggregates the leaf over its display subtree exactly as it aggregates
  CPU/memory — that is where native Task Manager shows it.
- **Type-ahead accumulates.** `search::list_type_ahead` buffers keystrokes for
  1 s, so typing "svc" fast selects svchost.exe instead of the last letter's
  first match; a single letter (or one repeated) still cycles and wraps.
- **Dense list pages.** `TmTable::row_h` / `ROW_H_DENSE` (22 px) pack Details,
  Services and Modules like native TM's Details tab; Processes, Users,
  Startup and App History keep the 32 px app-list spacing.
- **Details tree is fully hierarchical by default.** `details::State.collapsed`
  replaces `expanded`, so the tree shows the complete hierarchy at all times
  instead of leaving subtrees that appeared after page load collapsed. Parent
  links whose parent started after the child are rejected
  (`is_plausible_parent`), matching System Informer's PID-reuse guard.

## Recently landed (2026-08-31 — protected service and reliability)

- Added `taskman-service.exe`, a delayed-auto LocalSystem SCM service that owns
  only allowlisted privileged controls. Sampling, rendering, settings, module
  inventory, dumps, shell commands, and user-selected paths stay in the GUI.
- Protocol v1 is a local-only, first-instance named pipe with a protected
  one-user DACL, kernel-derived client/server PID and protected executable-path
  checks, 64 KiB framed requests/responses, unknown-field rejection, two
  workers, and a bounded queue. Explicit authorization/safety rejection never
  falls back to a weaker local path.
- Process actions require exact PID + positive creation time at the broker and
  revalidate it on the action handle. Critical/system/service/requesting-GUI
  targets are refused; tree kill no longer acts on descendants without captured
  creation identity. Module unload also re-enumerates exact base/path and keeps
  main/system/loader/cross-bitness protections.
- Installer copies both binaries into ACL-protected Program Files through a
  pinned, single-link, hash-verified, synchronized staging path and protects the manifest/
  logs in admin/System-only ProgramData. It rejects reparse points and
  hard-linked or foreign-named log files, pins directories/files against conflicting mutation
  handles while assigning protected owner/group/DACL, and never opens a
  per-user file log or writes per-user redirect state from the elevated helper.
  Upgrade waits
  for the old service process; SCM uses a service SID, only
  `SeDebugPrivilege`, delayed auto-start, and 5/15/60-second recovery. See
  `core-service.md`.
- Successful install records a per-user redirect to the protected GUI after
  the SCM start request is accepted; SCM readiness remains independently
  observable. Matching portable launches transfer there before any window
  exists, while a different package hash stays open to repair/upgrade the
  protected generation. Existing autostart and owned Task Manager replacement
  are migrated. Uninstall removes the privileged SCM capability and marker
  while leaving protected files for safe rollback/reinstall.
- Reliability work adds two independent bounded GUI action lanes, explicit
  overload reporting, above-normal (never high/realtime) GUI/service control
  priority, single-instance restore signaling plus a bounded explicit-elevation
  ownership handoff, eventful race-free SCM accept-loop wakeup, lazy tray
  creation, close-to-tray, owned-command-only per-user autostart migration, and
  a 4 MiB fail-closed settings-input cap at startup. Service worker panics
  abort into SCM recovery instead of leaving a falsely healthy half-broker.
- The Task Manager hotkey is answered before a launch does anything else:
  the running instance is asked to show itself (with the foreground right
  handed over), un-minimizes, and acknowledges from its UI thread. No
  acknowledgement — a wedged, dying or squatted instance — makes the
  launch open its own window instead of exiting silently, and an own
  registration naming a missing executable is repaired wherever that
  needs no consent prompt.
- Details now persists literal process-tree mode, table sort, and per-image
  priority/affinity rules. Its menus show current priority/UAC markers, can
  safely toggle UAC virtualization, and use background affinity queries. The
  affinity dialog offers Select all / Deselect all above the CPU grid (select
  all covers exactly the system-allowed mask).
  Processes reports suspended, not-responding, and efficiency-mode states.
- Table sort order persists across sessions on Processes, Details, Modules,
  Startup, Services, Users, and App History. Delete on process tables opens an
  identity-bound termination dialog; quiet body column guides improve scanning.
- Final window-free verification passed formatting, warnings-as-errors Clippy,
  and all 166 workspace tests, followed by the host release/package build and
  service protocol self-check. The package contains `taskman.exe` (13,873,664
  bytes) and `taskman-service.exe` (1,378,816 bytes).

## Recently landed (2026-08-31 — GUI parity and diagnostics)

- Details now offers flat and a persisted System Informer-style literal PPID
  tree while Processes retains native-style grouped ownership. The raw tree keeps
  ancestors during search, sorts siblings without destroying hierarchy,
  supports expand/collapse commands and tree-aware keyboard navigation, and
  never exposes actions on synthetic CPU-attribution rows.
- Processes and Details gained arrow/Home/End/Page navigation; Delete requests
  process termination through an explicit dialog. Context menus now include
  consistent copy/search/location/properties/dump/module actions as applicable.
- Process Properties (2026-10-21) is the System Informer-style inspector:
  General, Statistics, Threads, Modules, Network, Services, I/O, Security. The
  list pages query only while shown.
  The I/O page (2026-11-08) provides System Informer-style rolling graphs for
  Read, Write, and Inter-Process (Other / IPC) I/O with auto-scaling y-axes,
  fine green gridlines, live rate / delta overlays, and cursor hover inspection.
  Below the graphs, the Disk & Inter-Process I/O table breaks down cumulative
  operation counts (Reads, Writes, Other), cumulative transfer bytes, interval
  byte deltas, and current transfer rates. Inter-process I/O captures operations
  not involving physical disks (named pipes, ALPC, device controls/IOCTLs, and
  socket communication) directly from the kernel process table's `IO_COUNTERS`.
  The open-files list snapshots current handles and their path, size, position
  and access separately from transfer totals. Windows
  (`win/process_file_io.rs`) duplicates each handle and reads every fact from
  that duplicate only: snapshot entries go stale as the target closes handles
  and values get reused (measured: 51/1500 runs of the module's parallel tests
  showed a write-only file as read/write while access came from the snapshot).
  Position is queried with `NtQueryInformationFile(FilePositionInformation)`,
  never `SetFilePointerEx`, which writes the position back into the file object
  shared with the target. Linux (`linux/process_io.rs`) brackets the `/proc`
  walk with the sampled start tick, groups regular files by path, stats deleted
  files through their fd link, and excludes anonymous descriptors and
  non-regular devices. It has no per-file trace, so every row's byte/op counts
  stay `None`; `/proc/<pid>/io` fills only the explicit process-wide counter
  fields and leaves the accounting state unavailable.
  Per-file read and written bytes (2026-11-25) come from an elevated kernel
  `FileIo` trace (`win/file_etw.rs`) that runs for its HOST's whole life: the
  service starts it when it becomes ready, and an elevated GUI with no service
  starts its own once after start-up (`PlatformActions::
  start_background_accounting`, off the UI thread, after a broker `Ping`
  fails). It is no longer idle-stopped with the page: a 60 s maintenance
  thread restarts a session stopped underneath it and prunes exited
  processes. The session also carries `EVENT_TRACE_FLAG_PROCESS`, so it sees
  `Process/Start` (1), the session-start rundown (3) and `Process/End` (2), each
  with a `UniqueProcessKey` at payload offset 0 (assumed from the MOF; only the
  pid offset at `P` is pinned by a live probe) and the pid at `P`. A START
  whose key differs from the pid's recorded one (`State::process_keys`) is proof
  that the pid changed owner, so that is where the reuse is applied: it drops
  the predecessor's buckets, names, pending requests and waiting bytes at once,
  exactly as its exit would have, so nothing of the dead process is ever
  published as the successor's and the fresh bucket (no epoch) cannot be
  mistaken for a stale incarnation by the next `bind_epoch`. An END drops that
  state only while the key it carries still matches; a mismatched one names an
  earlier holder of the pid (Windows reuses a pid within about a second and this
  class can arrive a flush interval late) and is ignored, because the start
  record already dropped that state. The rundown only SEEDS a key — it is a
  snapshot a live start can overtake — and a pid with no recorded key (started
  before the session, or its start record was lost) still drops on any exit.
  Accepted cost: a transfer charged between a reused pid's real start and its
  start record arriving is dropped with whichever bucket the pid owns at that
  moment — the predecessor's, or the fresh one an epoch binding already created —
  and is unknown, never attributed to either process.
  Coverage is stated: a process created after the session started (creation
  ticks > session start) has its whole life traced
  (`traced_since_process_start`); for older ones the
  session snapshots every process's `IO_COUNTERS` just before it starts
  (`process_file_io::snapshot_io_counters`), and `attach_file_io` turns the
  baseline into `counter_window_*` — the process's own counters over exactly
  the traced window. The page's second line compares them with the file
  bytes ("files got X of Y read and … written, the rest went to pipes,
  devices or the network"), which is what explains busy I/O graphs over a
  table of zeros (greencurve-service's IPC). Path budgets now EVICT the least
  recently used closed paths (a quarter at a time, never an open one) into the
  omitted remainder instead of refusing new files. One file object can be
  named for several processes (`OpenFile::others`): an inherited or
  duplicated handle — a parent's redirected stdout written by its child — is
  charged to every process the handle table shows holding it; waiting bytes
  are kept per (object, process). Measured cost (CPU cycles of the threads
  involved, `the_file_trace_costs_little`): ~900 consumer cycles per record,
  0.2% of one core at an idle desktop's ~8.6k records/s; no measurable change
  in an issuing thread's own CPU. Two hosts exist and keep
  separate fixed session names (`FileTraceHost` in `core_service.rs`): the
  installed LocalSystem service (`TaskMan-File-Service`) answers `ProcessFileIo`
  requests from its own session, and the GUI (`TaskMan-File-App`) hosts the same
  trace on the direct `WinActions::list_process_file_io` path whenever a request
  does not get a served answer — no service installed, the broker unavailable,
  or the broker rejecting the request — which still requires elevation, and
  attaches its sample through the one shared `file_etw::attach_file_io`.
  The subscription was MEASURED with an elevated probe on build 26300 (see
  `log/recent.md`): `EVENT_TRACE_FLAG_FILE_IO` alone and the SystemIo
  `SYSTEM_IO_KW_FILE` keyword deliver only `OpEnd` completions (opcode 76);
  `EVENT_TRACE_FLAG_FILE_IO_INIT` delivers the requests (Create 64,
  Cleanup 65, Close 66, Read 67, Write 68, ...), all as `FileIoGuid` records,
  template version 3. The session is a PRIVATE system logger
  (`LoggerKind::SystemFile`) with `EnableFlags = FILE_IO_INIT | FILE_IO` and no
  provider enable; the exclusive NT Kernel Logger (`LoggerKind::KernelFile`,
  same flags) is only the fallback (`file_etw::sources`), and when it is owned
  by another application that refusal still reaches the snapshot as
  `FileIoAccountingState::KernelLoggerInUse` through `file_etw::attach_refusal`
  (an `ERROR_ALREADY_EXISTS` on the kernel logger is never reclaimed).
  `EVENT_TRACE_FLAG_DISK_FILE_IO` was rejected: its file-name rundown arrives
  only when the session STOPS (~79k records at once).
  Counting is by COMPLETION: a Read/Write request is held pending under its
  `Irp`, and its `OpEnd` charges `ExtraInfo` (bytes actually moved) to the
  requesting process and file object; an error status (e.g.
  `STATUS_FLT_DISALLOW_FAST_IO`, the refused fast-I/O attempt that precedes an
  IRP retry of the same cached write) charges nothing, and any other request on
  the same `Irp` retires a pending one whose completion was lost. Paging I/O
  (`IoFlags & IRP_PAGING_IO`: flushes, the lazy writer, page faults) is
  skipped, because it re-charges cached bytes and is not what `IO_COUNTERS`
  count — so a file touched only through a mapped view shows no bytes.
  Names: a Create gives `FileObject -> OpenPath` (device path, translated to the
  DOS path with `QueryDosDeviceW`, matched case-insensitively). Handles opened
  BEFORE the session have no Create; their objects are named from the system
  handle table (`process_file_io::name_file_objects`:
  `SystemExtendedHandleInformation` object addresses — needs SeDebugPrivilege —
  each handle duplicated and named like a row, then verified by a second table
  read that our duplicate still refers to that object). The first sample of a
  process names every file handle it holds; later samples name only objects
  carrying unnamed bytes, throttled by `SEED_INTERVAL` (2 s); bytes that arrived
  before the name move onto it. The live elevated test
  `the_file_trace_measures_exact_bytes_per_file` checks exact (read, written)
  for one file opened before and one after the trace started.
  `attach_file_io` turns a measured path with no handle-walk row into a row
  of its own with `open_handles: 0` (the page renders "(closed)"; size,
  position and access stay `None`/unknown). Before, those bytes went to the
  unnamed remainder, so greencurve-service — which rereads `config.ini`
  (96 KB) every ~3 s through open-read-close — showed "0 B" on every row while
  its read graph spiked. Zero-byte entries (known open, nothing moved) add no
  row.
  Each tracked path also carries the `Instant` the consumer accounted its
  last transfer (`Tracked::last_transfer`; bytes waiting for a name keep the
  time they completed, `Unresolved::last_transfer`), sampled as
  `FileIoSample::idle` and attached as `ProcessFileIo::idle_ms` (most recent
  bucket wins for a row). The stamp is taken at consumption, NOT from the
  record's `TimeStamp`: the consumer opens the trace without
  `PROCESS_TRACE_MODE_RAW_TIMESTAMP`, so that field is a converted wall-clock
  value whose conversion was not verified live, while consumption trails the
  transfer by at most the 1 s `FlushTimer`. The page anchors it to the
  snapshot's arrival (`TrackedFileIo::last_io_at`, never moved backwards by a
  merge) and shows a "Last I/O" age column (sortable, most recent first) plus
  a "Hide closed" view filter that leaves the totals counting closed rows.
  Linux gets the same fact from its own clock: the four `vfs_*` `fexit`
  programs store `bpf_ktime_get_boot_ns` into `IoVal::last_ns` (map offset 32,
  `0` = never stamped) on the hit, insert and concurrent-retry paths, and
  `build_measured_snapshot` subtracts that from one CLOCK_BOOTTIME reading
  taken at snapshot time, so every row of an answer shares one instant and the
  page anchors the age to that snapshot's arrival exactly as it does for the
  Windows consumption stamp. Entries that aggregate onto one row keep the
  SMALLEST idle, i.e. the most recent transfer. A stamp of `0` and a trace
  without stamping both stay `None` ("—"), never "just now". Stamping needs
  `bpf_ktime_get_boot_ns` (Linux 5.8+): `start` attaches the stamped set first
  and, when a load is refused, warns once and reattaches the same four
  programs unstamped, which keeps per-file byte accounting and leaves only the
  age unavailable (`ActiveTracer::stamps_transfers`).
  States: `Undelivered` until the session has decoded one completed transfer
  anywhere; from then on the session is proven, and a process with no transfer
  is `Measured` at zero. Rows the trace knows to be open read "0 B"; rows it
  knows nothing about keep `None`. `Undecodable` means records of the read
  opcodes arrived and none parsed (unknown version is rejected, never guessed),
  `Unavailable` that no session could start. Only `Unavailable` is
  Windows-only gated in the page's note (the Linux backend reports
  `Unavailable` for every snapshot and has no elevated host). Non-zero
  `events_lost`, `dropped_paths` and `cleared_file_objects` are appended to the
  note; the note is suppressed while a displayed row still carries a count.
  An app-side start that fails (the ordinary unelevated GUI) is throttled for
  `APP_FILE_TRACE_RETRY`, and a session is only kept while its maintenance
  thread runs. Bounds: `MAX_OPEN_FILES`, `MAX_PENDING_REQUESTS`,
  `MAX_UNRESOLVED_OBJECTS` (bytes waiting for a name; past it they are unnamed)
  and the per-process/session path budgets (past them bytes go to the omitted
  remainder, counted). Rows plus the unnamed and omitted remainders are the
  process total. Past the per-process cap the Linux snapshot keeps open rows
  and then the LARGEST closed rows (ranked after aggregating every entry, not
  in kernel-map order), and the page's `MAX_RETAINED_IO_ROWS` trim keeps the
  largest closed rows too. The share note's "no name" figure is the file total
  minus the title's row sums (`State::table_sums`), not the answer's own
  unnamed + omitted counts: the page keeps rows across answers, so those
  counts double-counted retained rows and missed rows the page trimmed.
  Limits: a handle duplicated into another process keeps that
  process's bytes unnamed; an object closed before it could be named stays
  unnamed; `events_lost` makes every count a lower bound; totals restart when
  a session is restarted (service restart, an external stop); the payloads
  carry only the object
  address, so a missed Close plus Create pair within one process can still
  charge a reused address to the earlier name.
  Threads come from one
  `SystemExtendedProcessInformation` snapshot (no handle needed, so SYSTEM
  and service processes work unelevated); Windows 11 build 26300 ZEROES that
  record's `Win32StartAddress`/`StartAddress`/stack bounds for callers
  without SeDebugPrivilege, so the start address is read per thread with
  `NtQueryInformationThread(ThreadQuerySetWin32StartAddress)` and shows
  `module+offset` (no symbols). The GUI first tries its own token; when a
  start address or cycle counter is missing, the exact PID+creation-time-bound
  `ProcessThreadDetails` broker request (introduced in v8) retries the per-thread
  handles as LocalSystem and merges evidence only when TID and thread creation
  time match. This fills elevated targets such as Windows Task Manager while
  protected threads may still remain unreadable. Start-address sorting uses
  the numeric address, not the module+offset text, and the page counts partial
  thread evidence above the table. Thread activity distinguishes `Running`
  (kernel state is Running), `Recent` (a counter advanced inside a continuous
  sampling window), `Idle ≥ 5 s` (no execution observed for at least
  `DORMANT_AFTER`), and `Observing` (the initial window or a reset after a
  sampling gap). Ready/Standby/DeferredReady do not count as execution, and
  counter changes across Paused, hidden-page, sleep, or slow-query gaps reset
  to `Observing`; unchanged counters across such a gap remain idle evidence.
  The Threads page shows cumulative CPU time and current/average CPU; its
  tooltip also carries kernel/user CPU and cycle details. Its live filter
  matches decimal/hex TIDs, hex start addresses, `module+offset`, the module
  path, priority, state, activity, CPU percentage, and CPU time. The Modules
  page reports **origin-thread activity** separately from sampled
  executing-module evidence: origin activity covers only threads whose START
  address lies in that module, while Code samples show where sampled code was
  executing. It explicitly distinguishes Running/Recent/Idle/Observing,
  no origin threads, missing start-address evidence, a loading thread list and
  an unavailable thread list. It never claims that all module code is idle or
  active, and module/thread sample ages are displayed separately. The count
  is labelled "threads started here": an injected hook/overlay DLL can
  correctly show zero while its code runs on existing game or render threads;
  the sample columns then show that execution when the system-profile trace
  is available.
  The Modules page is no longer a separate dialog or
  context-menu entry. The pages have no Refresh buttons: they re-query at the
  update speed (floors: Threads 1 s, Modules/Network 2 s, Services 5 s),
  freeze while Paused, and F5 inside the dialog refreshes the open page plus
  the engine sample (the global F5 is gated off while any dialog is up). A
  module unload confirmed during a background refresh is queued behind it
  (`unload_gate`), never refused.
- The on-demand Modules page enumerates DLL name/path/base/size outside the
  hot sampling path, using a LocalSystem kernel-loader rundown when a
  protected target refuses ToolHelp. Unload is an explicitly dangerous,
  confirmation-gated action the user aims at ANY enumerated module (no
  protected-module concept); same-architecture targets only, and process
  creation time plus exact module base/path are revalidated immediately before
  the remote `FreeLibrary` request. FreeLibrary is repeated until the module
  actually leaves (or the bounded budget is spent); the honest outcome —
  unmapped, with how many references were dropped, or still in use — is
  reported as data, not guessed from an error.
- The Users page shows the SAME six value columns as Processes — CPU,
  Memory, Disk I/O, Network, Disk active time, GPU — rolled up per session and per
  app inside it, with the same draggable column order (persisted under
  `[columns.users].order`), the same heat band and the same header totals.
  The catalogue, the display-order permutation and the cell formatting live
  once in `tabs/value_columns.rs`; both pages index rows in LOGICAL order and
  translate to the user's display order only when painting.
- Each rollup carries WHICH columns anything measured. Network, Disk active
  time and GPU come from sources that may not be running, so their sums are marked
  unknown until one process reports: an unknown cell reads "—", is left out of
  the heat band and its column maximum, sorts below a measured zero, and
  explains itself on hover (`value_columns::unavailable_tip`).
- Telemetry demand follows that: the Users tab requests `PROCESS_NET`,
  `PROCESS_DISK`, `DISK_RATE` and `PROCESS_GPU` exactly like Processes.
  Without that its new columns could only ever say "unknown" — which is what
  the page did before, when it aggregated CPU/memory/disk and printed a
  hardcoded dash for network. `app::demand_for` is a pure function precisely
  so a page's sources can be pinned by a test.
- Details adds typed optional columns for description, publisher, parent PID,
  session ID, image path, page faults/sec, and I/O read/write totals. Startup,
  App History, Users, and Services headers now sort; tables draw quiet body
  column guides, and settings can reset persisted widths.
- Performance uses lighter chart treatment and resource-specific colors. CPU
  graph controls live in graph context menus, logical CPU tiles adapt to core
  count and width, and Network combines receive/send while showing cached
  native IPv4, IPv6, link speed, and adapter description. SSID and signal
  are opt-in (`Settings.wifi_details`) because Windows gates them behind
  precise-location consent; see `log/recent.md` for the location-prompt fix.
- Windows WGPU is explicitly D3D12-only, with FIFO/one-frame surface latency
  and low-power adapter preference; Vulkan is not compiled into the Windows
  WGPU backend. Linux remains Vulkan, macOS Metal, and Glow remains a fallback.
  This removes unused WGPU backend dependencies without sacrificing the
  compatibility escape hatch. App-history persistence is coalesced to every
  30 seconds plus clean shutdown instead of writing after every sample.
- Registry startup entries now resolve publisher metadata on their background
  fetch. App History labels unsupported per-process network as unavailable
  (`—`) and states clearly that its database is local rather than Windows SRUM.
- That GUI-parity pass was verified headlessly: the full format/clippy/test gate and
  all 148 tests passed, followed by the host release build; no TaskMan GUI,
  capture helper, or module-unload action was launched. `taskman.exe` is
  13,470,208 bytes, down 1,185,792 bytes (8.09%) from the pre-pass binary.

## Recently landed (2026-08-28)

- Settings dialog elevation block: status, a persisted always-start-elevated
  policy, and a one-shot elevated-restart button are now capability-gated
  independently of the Windows-only taskbar/core-service/Task Manager
  sections. On Windows, startup re-execs elevated via runas before the window
  opens; declined UAC degrades to an unelevated start, and
  `TASKMAN_CONFIG_DIR` overrides skip it. The restart action then closes the
  outgoing instance gracefully. Elevation is cached once at startup
  (`TaskManApp::is_elevated`). `tools/capture.ps1` uses an isolated temp config
  dir. See `log/recent.md` 2026-11-23 and 2026-08-28.
- Chart-freeze fix: `TaskManApp.history` was a `VecDeque` whose ring buffer
  wraps after `history_cap` pop/push cycles; the Performance tab read only
  `as_slices().0` (the OLD half), so all graphs and card sparklines froze on
  stale data for ~cap ticks per ring cycle (one stale-to-fresh blip between
  freezes) — "graphs sometimes stop updating". History is a contiguous,
  append-ordered `Vec` now (see the field doc in `app.rs`; retention via
  `push_history_point`, regression-tested). `visible_slice` also scans
  backward from the newest sample instead of `partition_point`, and
  `chart_multi`'s span math saturates, so a wall-clock step backward (NTP
  correction after resume) degrades to a briefly-too-wide window instead of
  a broken/frozen chart.
- TM-parity resource sorting: the Apps/Background/Windows sections exist
  only when sorted by Name/Status; CPU/memory/disk/network sorts flatten
  everything into one globally sorted list (`sort_blocks_globally` reorders
  depth-0 head blocks with expanded children attached), so the top CPU
  consumer — including the "Terminated processes" pseudo-row — is always
  the first row. Group-collapse toggles apply only to the grouped view.
- CPU attribution completeness: the time-based accountant credits new
  processes their since-creation time and reports the unattributed CPU
  residual (`unattributed_pct`) plus the image names of processes that
  exited during the window. The sampler surfaces the residual as synthetic
  `ProcessEntry` rows (`synthetic: bool`, sentinel pids `u32::MAX`/
  `u32::MAX-1`) — "System Interrupts" (measured `% Interrupt Time` PDH
  counter, Windows group) and "Terminated processes (N)" (Background, with
  exited-image hover tooltip) — shown only above 0.5 % with 5-tick hold
  decay; no context menu on synthetic rows. NT `ImageName.Buffer` is an
  absolute pointer into the output buffer on this build (pinned by a
  live-kernel unit test); the parser also accepts the old offset
  conventions, all validated.
- Details command lines on Windows via
  `NtQueryInformationProcess(ProcessCommandLineInformation)` (= 60 on current
  builds; needs only QUERY_LIMITED), cached in `PidAttrs` (10 s TTL).
- Performance CPU speed is measured (base × PDH `% Processor Performance`,
  demand-gated `CPU_SPEED`; sysinfo/CallNtPowerInformation CurrentMhz only a
  failure fallback — it reports the fixed nominal clock on modern Windows).
- Processes page: Background/Windows groups are flat lists (TM parity — own
  values) where connected same-image families collapse into expandable
  `Name (N)` rows ("Dropbox (7)"); mixed-image trees stay flat so busy CLI
  work under console shells is identifiable. A windowed process folds into a
  windowless ancestor only when plausibly the same application (image or
  publisher; shell brokers + browsers are launch boundaries) — otherwise it
  is its own app row. Absorbed helpers stay in their app's nested tree
  whatever their CPU load (the 2026-08-27 `promote_busy_external_tasks`
  rule that lifted busy different-image helpers into Background was retired
  on 2026-11-26: it split a build across sections — idle `cargo.exe` under
  the app, busy `rustc.exe` in Background — and made rows flip at the 1 %
  threshold; the expanded tree and the app aggregate cover visibility).

- Window placement: "Remember window size and position" checkbox in the
  settings dialog (the flag previously had no UI); maximized state is
  persisted in `window-state.ini` and restored at startup, while maximized
  sessions never clobber the stored restore size/position with monitor
  geometry.
- Type-ahead lists: plain-letter navigation on Processes/Details scrolls
  virtualized rows into view vertically-only (one-shot `focus_row` param
  on `tablekit::scrolled_rows`; `Response::scroll_to_me` was both
  virtualization-blind and two-axis). The Performance card column has the
  same type-ahead via `search::cycle_match` (generic over the identity
  type).
- Details' Select columns dialog uses painted chevron up/down buttons,
  offset 16 px left of the floating scrollbar (the old right-aligned text
  arrows were unclickable under it). Its visibility/order choices persist
  per table in `config.ini` (`[columns.<t>.visible]`/`[columns.<t>.order]`
  sections — overrides only, applied at startup with empty-table/sort
  guards; see the 2026-08-27 log entry).
- Table headers reserve the same right content margin as the body
  (`BODY_PAD_RIGHT`): without it, once a table scrolls fully right the
  last resize handle sits flush at the viewport edge and egui's clipped
  hit-testing leaves only a few pixels of it grabbable.
- Startup architecture: single collector built lazily ON the engine thread
  after the first presented frame; no duplicate platform stack; console
  attach only for CLI modes; early ring logging with deferred file attach;
  async font + app-history loading.
- Event-driven UI: engine publications and worker completions request
  repaint; interval polling removed; toast ids stable; a toast is dismissed
  by its 'x' button (never by a stray click on its body), a stack of them by
  a 'Clear all' button, and an unattended one expires after `TOAST_TTL`.
- Correctness fixes: table/splitter resize math accumulates per-frame
  `drag_delta()` onto the live width (drag-start snapshots were wrong —
  `drag_delta()` is NOT cumulative in egui); F5 forces
  one sample even when paused (state preserved); StartupApproved folder
  subkey path bug; minidump CREATE_ALWAYS truncation; non-blocking
  `run_new_task`; PID-reuse-safe process identity for destructive actions;
  app-history identity by exe path + start-time guard against recycled PIDs.
- Tables: typed ColumnId catalog for Details (every column sorts its own
  field — unit-tested), ID-keyed persisted widths with positional-schema
  migration, O(1) layout geometry, fixed-height virtualization everywhere,
  three Processes groups (Apps/Background/Windows), arbitrary-depth tree
  with cycle-safe O(n) subtree aggregation.
- Process-list interaction: plain alphabetic typing on Processes and Details
  selects the next displayed matching process, cycles repeated initials, and
  scrolls virtualized rows into view (vertical-only, virtualization-aware —
  see the 2026-08-27 log entry) without stealing input from text edits.
  Details' Select columns dialog is compact and lets enabled columns move
  up/down in the rendered table while keeping sort semantics ID-based.
- Native window placement: fresh installs start at 1280×800; remembered size
  continues through `config.ini`, while desktop-space position and maximized
  state are restored from `window-state.ini` and written only on a clean
  close when both config autosave and remember-window are enabled.
- Processes presentation parity: app grouping is window-ownership driven
  instead of a literal PPID tree. Explorer/console-shell launch boundaries
  keep user-launched programs as independent top-level Apps; app resource
  aggregates follow the display topology; `Apps (N)` counts app groups like
  native Task Manager while Background/Windows keep process counts. Raw PPID
  remains untouched.
- Telemetry: TelemetryDemand gating (GPU/PDH groups warm on demand),
  LUID-aware multi-GPU merge (busiest-engine semantics where ONE engine's load
  is the sum of every process's share of it, adapter dedicated/shared
  memory from `\GPU Adapter Memory(*)` rather than process instance sums, dominant
  engine label per process named by the Performance-page GPU index; per-process
  values cover only the merged adapters, so a WARP renderer on the hidden Basic
  Render Driver is not a GPU row; group rows aggregate through
  `GpuGroupLoad`), real token elevation/UAC virtualization/EcoQoS state,
  time-based graph windows whose x axis spans the CONFIGURED window
  (`chart::TimeAxis`) rather than the extent of the samples on hand, CPU
  Overall/Logical modes with kernel-times overlay.
- Graphs reach the left edge of their axis. The axis opens at
  `newest - window`, but samples land where the sampler ticked, so the
  oldest sample INSIDE the window can be up to one interval short of that
  edge — a fixed fraction of the chart, so a visible notch once the window
  is wide. `visible_slice` therefore carries the one point just BEFORE the
  window and `chart::ChartGeometry` places it, with a SIGNED offset, left of
  the rect; the painter clips the overhang and the hover readout clamps to
  `first_on_axis` so it never locks onto it. A lead-in MORE than one window
  old (a resume after a suspend, not a normal tick) is not a plausible entry
  slope and is dropped, because clamping it onto the edge and joining it to
  the first in-window sample draws the bridging stroke that looked like graph
  garbage. The RIGHT end has the same rule for the mirror case: the axis'
  right edge is the newest ARRIVAL, not the largest stamp, so after a clock
  step forward that is later corrected the samples already buffered are
  stamped past the window. `placeable_on_axis` drops those too instead of
  pinning them onto the edge, where they read as the newest measurement (or
  joined the in-window sample before them). The READOUT obeys the same rule
  through `ChartGeometry::placeable_index`: whatever the pointer or the pin
  picked, the marker and the value describe a sample the axis can place (or the
  readout is dropped), because `x_on_axis` clamps a refused stamp onto the edge
  and `sample_age` would saturate it to "Now". The keyboard cursor additionally
  clamps to `first_on_axis` on both charts, so `Home` cannot land on the
  off-axis lead-in. Snapshot timestamps advance on a monotonic epoch-anchored
  clock (`tm_core::monotonic_epoch_ms`, `CLOCK_BOOTTIME` on Linux), while
  `chart::visible_window` stops at backward/duplicate steps and
  `ChartGeometry::runs` trims earlier runs that overlap newer ones so
  translucent fills never stack. See `log/recent.md` 2026-11-27 / 2026-09-11.
- Build: `build.py` release driver (host + Linux by default), profiles
  tuned for compile speed (thin LTO, parallel codegen, line-tables-only
  debuginfo).
- UI text/alignment pass: centralized text-style ladder in
  `theme.rs::install_visuals` (Body/Button 12.5 = hand-painted chrome,
  Heading 15.5 = tab titles, Monospace 12.0) so egui widgets stop leaking
  defaults (13/18) next to custom text; Performance pages share one 16 px
  gutter (`GUTTER`) across captions, charts, core grid and stats;
  table headers draw the aggregate exactly once and anchor the sort caret
  to the label edge (never column-center); painter-drawn texts that can
  overflow (perf cards, kv rows, stats) go through `ellipsize()`;
  Users/Services/Startup show the centered "Gathering data" placeholder
  while their background fetch runs; `cmd_button` measures its label
  instead of a per-char heuristic.

## Windows taskbar monitor (2026-11-16)

- **Module layout (2026-11-17):** `tm-platform/src/win/taskbar_monitor/` —
  `mod.rs` (public `TaskbarMonitorHandle`, shared timer constants,
  `PixelRect` with `is_horizontal`/`cross_extent`), `render.rs` (`Renderer`,
  `DibSurface`, `MeasuredLayout`, `LayoutBounds::cross_px`/`CONTENT_INSET_DIP`,
  `fit_rows_into_box`, `build_display`, light/dark probe), `placement.rs`
  (`solve_taskbar_placement`, `clamp_into_taskbar`, `Gap1D`, `AnchorSlot`,
  `context_menu_anchor`), `occlusion.rs`
  (`scan_above_tray*`, clip-rect helpers, `occlusion_*`), `identity.rs`
  (class-name / shell-host / cloak / frame helpers), `fullscreen.rs`
  (`probe_taskbar_env`, `fullscreen_covering_monitor_state`), `uia.rs`
  (`UiaSession`, `UiaShared`, `UiaScanner`, `uia_worker_main`), `zorder.rs`
  (window bands, band-1 Z-order repair), `hooks.rs` (`LIVE_*` globals,
  `*_event_proc`, `WindowCtx` hook sync), `visibility.rs` (state machine below),
  `window.rs` (`WindowCtx`, refresh pipeline; its tests in `window/tests.rs`),
  `thread.rs` (`WndProcState`, `wnd_proc`, context menu,
  `taskbar_thread_main`), `tooltip.rs` (owned tracking hover details), and
  `test_support.rs` (shared fixtures incl.
  `test_window_ctx`, which every test `WindowCtx` starts from). Items are
  `pub(super)`; tests live next to the code they cover.
- **Optional multi-volume free space (2026-12-19):** `Snapshot::volumes` keeps
  per-mount `total_bytes`/`free_bytes` separate from the physical-disk
  aggregation in `Snapshot::disks`, so selecting `C:` never reports a C:+D:
  total. Settings adds opt-in `taskbar_show_disk` (default off) and an ordered
  `taskbar_disk_volumes` mount list (empty = automatic system volume via
  `SystemDrive`/`SystemRoot`); the former singular key is read as a migration
  fallback. `Metrics` carries a `Vec<DiskMetric>` in selection order, with
  equivalent mounts deduplicated and missing drives retained as unavailable.
  Config+snapshot application and subsequent metric publication are atomic
  under the shared-state lock; the disabled path allocates no disk list.
  The renderer packs every selected drive column-major into at most two rows,
  using actual text widths without a trailing sample reserve and using
  `C: 118 GB` / compact `C:118G` without the word `free`. Warning color is
  independent per drive at 10% or less free. Narrow vertical taskbars drop
  the disk grid before the established Network/CPU/RAM stacking. `tooltip.rs`
  owns a tracking Win32 tooltip, armed after 400 ms and dismissed on
  mouse-leave, clicks, close, and every non-interactive visibility state; it
  lists each drive's free/total/used details and is positioned outside the
  owner rectangle. The tooltip uses the app's dark/light palette through
  `TTM_SETTIPBKCOLOR`/`TTM_SETTIPTEXTCOLOR`, is anchored to the owner rather
  than the cursor, and is not reactivated on ordinary mouse movement, avoiding
  the previous yellow palette and hover flicker. It is activated parked at
  (-32000,-32000), sized by comctl32, then placed once from its real rect (the
  hidden window is 1x1 or holds the previous text's size, so placing it before
  activation flashed it over the widget), requests `DWMWCP_ROUNDSMALL` (4 px) corners and
  keeps a DPI-scaled 6x3 px text margin (`TTM_SETMARGIN`).
  Registration uses
  `TTTOOLINFOW_V2_SIZE` (64 bytes) because the app has no comctl32 v6 manifest.
  Native module and `WindowCtx` integration tests cover actual tooltip
  creation, visibility, theme color readback, and hiding.
- **Explicit visibility state (`visibility.rs`):** `WindowCtx::state:
  WidgetState` holds `Visibility::{Hidden(HideReason), Revalidating, Shown}`
  (Revalidating = on screen but `WS_EX_TRANSPARENT` until a current UIA scan),
  the installed `ActiveClip` (kept beside the phase because a cut-out is
  installed on a still-hidden window right before it is shown) and
  `layout_confirmed` (formerly `restore_from_cached_layout`). Every transition
  goes through `apply_visibility` (debug hide log, clip release, hover reset,
  `ShowWindow` + native reconcile, `LIVE_OCCLUDER_HWND`, notifier, topmost
  recheck timer). Hide reasons are typed; `HideReason::name()` keeps the
  historic log strings and `keeps_confirmed_layout()` encodes which hides keep
  the cached layout (fullscreen, taskbar unavailable/auto-hidden, occluded,
  tray missing, z-order failure) versus discard it (own pipeline failures,
  disabled). Occlusion is decided by the pure `decide_occlusion`
  (`Clear` / `Clip` / `Hide`) and applied by `apply_occlusion_policy`.
  `HideReason::AwaitingRefresh` is the initial state and what a topmost recheck
  leaves when it hands a tray-missing hide over to a full refresh.
- **Software layered rendering:** the `"tm-taskbar"` window
  runs an independent `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`
  unowned popup (without hardcoding `WS_EX_TOPMOST`, and
  with `DWMWA_TRANSITIONS_FORCEDISABLED`) on a dedicated `"tm-taskbar"` thread
  using software Direct2D (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`) + DirectWrite
  with GDI-classic ClearType-matched glyph rendering into a cached 32bpp
  premultiplied ARGB `CreateDIBSection` and `UpdateLayeredWindow` (`Renderer`
  caches `IDWriteTextFormat`, static glyph layouts `↑`/`↓`/`CPU:`/`RAM:`/`C:`/`R:`,
  sample widths, `IDWriteRenderingParams`, and Direct2D text/hover brushes across
  ticks, and skips `measure_layout` when `!last_compact && !force_render &&
  !core_geom_changed && last_display == Some(&normal_display)`). It never
  calls `GetDC(NULL)`/`GetPixel`/`BitBlt` and never uses cross-process
  `SetParent` or window ownership on Explorer's `Shell_TrayWnd` thread. Win32
  ownership across threads implicitly attaches input queues; a dedicated thread
  alone does not isolate an Explorer-owned popup. On Windows hosts that
  allow `CreateWindowInBand` (`ZBID_SYSTEM_TOOLS = 16`, verified via
  `GetWindowBand`), the widget runs in band 16 so taskbar activation synchronously
  raising `Shell_TrayWnd` inside band 1 cannot cover it for even a single
  compositor frame; if band 16 is unavailable/denied, it falls back cleanly to
  standard band 1 (`CreateWindowExW`) with async focus-time Z-order repair. In
  band 16, `scan_above_tray` (single unified `EnumWindows` pass per refresh with
  stack `ClassNameBuf` and `DWMWA_CLOAKED` checked before `OpenProcess`, using
  `DWMWA_EXTENDED_FRAME_BOUNDS` with `GetWindowRect` fallback) hides the widget
  whenever any visible,
  uncloaked, non-transparent window above `Shell_TrayWnd` (including `#32768` /
  `Xaml_WindowedPopupClass` menus, `tooltips_class32`, or `always_on_top`
  apps) overlaps its footprint while ignoring shell overlay canvases
  (`Windows.UI.Core.CoreWindow`, `XamlExplorerHostIslandWindow`,
  and `MultitaskingViewFrame`) owned by verified Windows shell hosts
  (`%SystemRoot%\explorer.exe`, `StartMenuExperienceHost.exe`, `SearchHost.exe`,
  `SearchApp.exe`, `ShellExperienceHost.exe`, `ShellHost.exe` via
  `is_shell_host_overlay_class` / `is_shell_host_overlay_identity` /
  `is_non_occluding_shell_host_window`), ignoring lower-band (`band <
  tray_band`) windows, verifying `saw_tray || tray_band > 1` (with mid-scan band
  retry) before trusting a Band-1 occluder, and treating live `tray_hwnd` in
  elevated/immersive
  bands (`band > 1`, such as band-6 `Shell_TrayWnd` while Start/Search is
  open, which `EnumWindows` omits for non-immersive callers) as clear when no
  higher-band occluder is present (`tray_missing_in_enum` hides still arm the
  500 ms `TOPMOST_RECHECK_TIMER_ID` recovery timer). `show_context_menu`
  (`context_menu_anchor`) anchors the right-click popup flush outside the
  taskbar edge, and `cursor_inside_window` clears stuck hover states. Layered updates still enter
  DWM; Independent Flip/MPO selection is not guaranteed by software rendering.
- **Event-driven fullscreen & auto-hide suppression:** Watches taskbar position,
  `SystemUsesLightTheme` + `ColorPrevalence`/`AccentColor` luminance
  (`WM_SETTINGCHANGE`, `WM_DWMCOLORIZATIONCOLORCHANGED`), `TaskbarCreated`,
  `RegisterShellHookWindow` (`HSHELL_RUDEAPPACTIVATED`, `HSHELL_WINDOWACTIVATED`,
  `HSHELL_WINDOWCREATED`/`DESTROYED`/`REPLACED`, allowed through UIPI via
  `ChangeWindowMessageFilterEx`),
  `EVENT_SYSTEM_FOREGROUND`/`MINIMIZESTART..END`/`MOVESIZEEND` (`LAYOUT_RECHECK_PENDING`
  scoped to `LIVE_TRAY_HWND`),
  `EVENT_SYSTEM_MENUPOPUPSTART..END`, filtered top-level
  `EVENT_OBJECT_DESTROY..EVENT_OBJECT_HIDE` (waking on `LIVE_OCCLUDER_HWND` or
  `LIVE_FS_HWND` destroy), and
  thread-scoped `SetWinEventHook` hooks on: (a) the active foreground thread
  (when `fg_tid != GetCurrentThreadId()`, including TaskMan's main GUI thread),
  (b) any background thread owning a visible, uncloaked, non-transparent
  `WS_EX_TOPMOST` / elevated-band top-level window above `Shell_TrayWnd`
  (`sync_topmost_hooks` -> `EVENT_OBJECT_LOCATIONCHANGE`, unhooked while disabled,
  fullscreen-suppressed, or unavailable, avoiding global
  cursor/caret wakeups while still catching background topmost/PiP moves
  even while telemetry updates are paused), and (c) the
  `Shell_TrayWnd` thread (`EVENT_OBJECT_SHOW`..`EVENT_OBJECT_LOCATIONCHANGE`,
  filtered to `OBJID_WINDOW` `SHOW`/`HIDE`/`LOCATIONCHANGE` on tray + `IsChild`
  descendants plus top-level topmost moves on Explorer's thread and `EVENT_OBJECT_REORDER`),
  and (d) the suppressing fullscreen window's thread (`sync_fullscreen_hook` ->
  `EVENT_OBJECT_DESTROY..EVENT_OBJECT_HIDE` and
  `EVENT_OBJECT_CLOAKED..EVENT_OBJECT_UNCLOAKED`, kept even after `Alt+Tab` moves
  foreground away while the fullscreen window is still settling; its
  `EVENT_OBJECT_LOCATIONCHANGE` hook (`sync_fullscreen_location_hook`) exists only
  while the suppressor's thread differs from the hooked foreground thread, because
  `fg_location_event_proc` also accepts `LIVE_FS_HWND`), plus a global
  top-level `EVENT_OBJECT_CLOAKED..EVENT_OBJECT_UNCLOAKED` hook (`cloak_hook`)
  and a diagnostics-only own-thread cloak hook (`own_cloak_event_proc`, debug
  log + `OWN_CLOAK_STATE`; the system hooks use `WINEVENT_SKIPOWNPROCESS`)
  with `REFRESH_PENDING`,
  `LAYOUT_RECHECK_PENDING`, and `FULLSCREEN_WAKE_PENDING` coalescing (marked on
  foreground/minimize/hide/cloak/destroy fullscreen exits) plus a
  300 ms UIA settle timer (invalidations only) and a bounded 10 ms × 70 fullscreen-exit transition
  recheck when foreground has already left a settling fullscreen/D3D state
  (including when holding `Alt+Tab` or another overlay takes foreground while
  an uncloaked, opaque fullscreen window still sits above `Shell_TrayWnd` in
  Z-order; `SHQueryUserNotificationState` `QUNS_RUNNING_D3D_FULL_SCREEN` /
  `QUNS_PRESENTATION_MODE` only suppresses when `fg` is non-transparent and
  ordered above `tray_hwnd` on the taskbar monitor, and the cheap Z-order test
  runs before the ~57 µs query). A foreground window only counts as covering the
  monitor when it is not a maximized window with a standard caption
  (`is_captioned_maximized_style`): with an auto-hide taskbar the work area is
  the monitor, so every maximized frame covers it while Windows keeps revealing
  the taskbar over it. `is_taskbar_autohidden` checks the slid-away geometry
  before `ABM_GETSTATE`, a synchronous ~25 µs message to Explorer. In the
  band-1 fallback path, Z-order follows `Shell_TrayWnd` using the nearest visible,
  uncloaked same-band predecessor (skipping cross-band windows such as band-6
  `StartMenuExperienceHost` canvases), without fixed-count window walks or
  manipulating Explorer.
  Invisible bookkeeping windows are not placement anchors: a native probe found
  that taskbar focus can put hidden `ForegroundStaging` immediately above the
  tray, and inserting after it returns access denied. If positioning against
  an inaccessible predecessor is denied, only the widget is hidden/demoted.
  Unlike Explorer ownership, shell-event handling is asynchronous; headless
  tests do not establish frame-perfect fullscreen transitions on every driver.
- **Automagic UIA collision-free placement:** Dedicated `"tm-taskbar-uia"` MTA +
  Per-Monitor V2 thread queries visible interactive UIA elements under
  `Shell_TrayWnd` in a single cached `FindAllBuildCache` RPC (`CUIAutomation8`
  with 150 ms / 250 ms timeouts, `AutomationElementMode_None`, 80 ms minimum
  scan interval, event-driven rechecks debounced in the worker
  (`request_debounced_recheck`: one trailing scan once requests are quiet for
  `UIA_RECHECK_SETTLE` = 300 ms, capped at `UIA_RECHECK_MAX_DELAY` = 1 s; startup,
  invalidation, new targets, failure retries and fullscreen return stay immediate;
  measured 2026-11-17: one scan ≈ 15 ms wall / ≈ 38 M Explorer cycles),
  sorted rect diff gating, `collect_cached_rects` propagating any
  per-element error so partial obstacle maps are never published as complete,
  and one-time immediate session re-init on first scan error). `solve_taskbar_placement` projects
  elements (ignoring `>= 60%` container frames) + `TrayNotifyWnd` into 1D
  intervals, preferring `TrayAdjacent`, falling back with hysteresis to an
  outer-edge-anchored `AlternateGap` (e.g. centered Win11 left space),
  adapting to stacked vertical layout when a vertical bar's cross-axis width is
  narrower than side-by-side columns (stepping down font size down to `6.5` pt if
  needed on short/narrow bars; the box itself fills the bar's cross axis
  exactly — `px_h` on a bottom/top bar, `px_w` on a left/right one, taken as an
  integer from `taskbar_rect` and never round-tripped through DIPs, with
  `dip = px / scale` so the Direct2D box, the window and the `1/255`-alpha hit
  area are one box at any scaling — because a box even a few pixels short leaves
  a strip of the bar that takes the click; the solver refuses a non-filling box,
  `clamp_into_taskbar` clamps and reports, `WindowCtx::fit_target_rect` hides
  instead of presenting one, a mismatch logs once per 30 s, and a bar shorter
  than the smallest font scales the row rhythm into the box rather than drawing
  past it, and since a vertical bar's width is pinned the same way, a bar too
  narrow for the stacked columns clips them instead of hiding; across its own
  span the box also covers the bar's inner resize border, which is accepted
  because a bar edge that swallows clicks is exactly the defect), adapting to
  `compact = true` (`"C"`/`"R"` labels) when tight, cleanly hiding via
  `SW_HIDE` if completely packed or occupancy is unknown. Shell window
  creation/destruction/replacement, taskbar root/child/control notifications,
  and `TrayNotifyWnd`-only width/position adjustments (`notify_geom_changed`)
  revalidate transactionally: an already visible widget preserves its pixels
  (and immediately re-solves placement against the new `tray_notify_rect` +
  cached UIA rects when `TrayNotifyWnd` resizes) while setting `WS_EX_TRANSPARENT`
  to pass clicks through until the latest scan completes; new values are still
  re-rendered in place (`rerender_in_place`) when they fit the unchanged
  footprint, and only while that footprint still lies inside the bar — the
  in-place path repaints content and never decides visibility, so a shrunken bar
  is left to the geometry path (hide + invalidate) instead. Moving/resizing
  applies a new or growing cut-out (or a hide) before
  presenting and drops a vanishing cut-out only afterwards
  (`occlusion_leaves_unclipped`). Widgets hidden only by
  transient fullscreen or
  occlusion suppression (`WidgetState::layout_confirmed`) preserve `last_env_geom`
  and reappear immediately click-through (`WS_EX_TRANSPARENT`) on their cached
  occupancy when returning to unchanged core geometry/DPI while background UIA
  revalidates; widgets without a confirmed prior slot (startup,
  `no_placement_slot`, failed scan, or core `taskbar_rect`/DPI/identity change) still wait for
  validation before appearing. If an in-flight scan started after the latest
  `min_valid_generation` invalidation boundary completes with valid rectangles
  while `cache.rects` is still `None`, `publish_at` populates `cache.rects`
  (`current = false`) rather than starving the cache across burst rechecks. There
  can be transient visual overlap during
  revalidation; fresh occupancy relocates or hides the widget before restoring
  interaction. Core
  taskbar/DPI geometry or taskbar identity changes discard the old layout
  (`last_display = None`, `last_anchor_slot = None`, `last_compact = false`)
  and hide immediately so layout bounds are always remeasured once UIA completes. Stacking-only repair runs in the existing taskbar
  foreground/root WinEvent callbacks before posting refresh, without app/UIA
  locks or rendering; it never reveals a hidden widget. Refresh also repairs
  order before text measurement and during revalidation, reconciling native
  visibility after callback-time placement failures. The earlier root-only
  recheck fix missed shell creation and native child layout bursts: opening
  TaskMan still caused hide/rescan/show flashes even when the changed controls
  were far away.
  Every request advances the generation, rejecting older in-flight scans;
  unchanged completed results still wake the window to restore hit testing.
  Failed/empty rechecks of an unchanged target keep the last confirmed rects as
  `UiaCache::stale` (never `current`, so the widget stays put click-through) for up
  to `UIA_STALE_LAYOUT_MAX_FAILURES` = 8 consecutive failures (≈ 28 s) and only
  then clear them and hide; failed scans without prior rects clear as before.
  All failures record progressive failure backoff
  (`500` ms -> `1` s -> `2` s -> `5` s), and re-queue the failed target inside
  `UiaShared::publish_at` so `uia_worker_main` retries automatically after backoff
  even when sampling is paused. Layout and presentation failures have
  rate-limited diagnostics; debug-level visibility transition messages carry
  explicit hide reasons (`"disabled"`, `"fullscreen"`, `"tray_unavailable"`,
  `"tray_autohidden"`, `"uia_unavailable"`, `"no_placement_slot"`,
  `"occluded_above_tray"`, `"tray_missing_in_enum"`, etc.). There is no unverified
  tray-relative fallback.
- **Tray keep-alive & engine decoupled updates:** While enabled, closing the
  main window hides TaskMan to the tray even if `close_to_tray` is off, and
  `tm-engine`'s notifier pushes `Metrics::from_snapshot` (filtering non-finite
  `NaN`/`±∞` values to `None` -> `"—"`) directly to the
  taskbar window at `update_speed.interval()` while either surface is visible.
  The widget publishes visibility transitions through an atomic flag plus an
  app repaint notifier: `surface_visibility_transition` only calls
  `engine.set_interval` when `next_interval != prev_interval` and only calls
  `engine.request_refresh` when the main window just became visible or when
  transitioning from zero visible surfaces to at least one visible surface (unless
  paused), so taskbar monitor transitions while the main window is open do not
  log redundant interval changes or force off-schedule full-system telemetry samples.
  `sync_surface_visibility` only notes that refresh; `update_demand`, which runs next, sends
  the new demand first and then asks. For the main window it asks with `engine.warm_up`: a
  sample now and `WARM_UP_TICKS` (2) more, `WARM_UP_INTERVAL` (300 ms) apart, because rates
  need two readings. The same happens when a visible page demands more than before, and after
  a start with a window. A start into the tray and headless runs keep the plain interval.
  `TelemetryDemand::hidden()` and background sampler mode remain
  preserved while the main window is hidden. Non-Windows targets use a no-op stub in
  `tm-platform/src/lib.rs`.
- **Known limitation — virtual-desktop switch (Ctrl+Win+arrow), measured
  2026-11-17 on 26H2:** the stats are not visible for the ~0.6–0.9 s that
  Explorer's full-screen `VirtualDesktopHotkeySwitcher` (band 2, owned by
  `%SystemRoot%\explorer.exe`) is shown, and this is the shell's animation, not
  TaskMan. The animation draws the taskbar layer *above* every separate window,
  so anything over the taskbar (our band-16 widget, or a band-1 test window)
  shows through its ~97%-opaque background at ~2.5% opacity; the same windows
  above the taskbar slide at full opacity. The widget's own `fullscreen` hide of
  the switcher coincides but changes nothing visible: with the `tm-taskbar`
  thread suspended (no hide at all) the screen gap is the same, and the widget
  already reappears within ~10 ms of the switcher's hide. Child windows of
  `Shell_TrayWnd` (plain or layered) are not drawn on the 26H2 taskbar at all,
  so embedding is not a way out either. Exempting the switcher (`409848e`),
  deferring hides (`2be2939`) and following a taskbar slide (`e53dbf6`; the real
  `Shell_TrayWnd` never moves) were all reverted in `28b1d3e`; do not re-land
  them for this symptom.

## Recently landed (2026-11-22 — window reliability)

The window itself is now treated as a thing that can fail, not as a given:

- **Presentation is owned on Windows.** The software renderer presents through its own
  `CreateDIBSection` surface, checks every `BitBlt`, validates only what it blitted, and
  merges the `WM_PAINT` update region into the present set — so a failed blit or a
  zero-tile repaint can no longer leave stale pixels. Full detail in `render-pipeline.md`.
- **A reveal is not acknowledged until a frame was painted.** `finish_reveal` drives the
  presentation gate every pass: it arms the hold on a gate transition or on a held window
  the app has not adopted yet, releases through `present_gate_release` only after a painted
  frame, and owns `acknowledge_show`, bounded by 8 frames / 2 s. The hotkey worker and the
  second-launch handshake therefore cannot mistake a message loop that merely pumps for a
  window the user can see. `ensure_presentable`, `ensure_window_on_screen` and
  `raise_above_topmost` are the repair primitives (tm-platform), and the first two never
  uncloak a window the gate holds.
- **Placement is physical.** `ui_state` stores `position_px=` beside the legacy logical
  line and the window is fitted into the nearest monitor's work area at startup, on every
  restore and on a monitor-size change; the minimum size is clamped to the largest monitor
  and `ui_zoom` is applied at creation.
- **No path may abort or hang on a graphics resource.** GDI steps are `Result`s, the
  software surface owns its DC (no allocator thread), and a failed `wgpu` surface
  recreation keeps the old entry and retries.
- **Tray, drags and dialogs.** Close-to-tray and start-minimized require a created icon
  (`TRAY_STATE`); a pending start-minimized launch keeps asserting hidden so eframe's
  first-frame reveal cannot flash the window. `WM_CAPTURECHANGED` sends `CursorLeft`
  before releasing held buttons (no click), focus loss clears the held-button state, and
  the dump picker, the Run dialog's Browse and the shell verbs (`open file location`,
  `properties`, URLs) run on the action executor.

## Linux desktop process roles (2026-11-23, source-reviewed, not compiled here)

- Native Wayland no longer depends on X11/EWMH ownership for every
  application. `linux/desktop_session.rs` parses the one unambiguous systemd
  cgroup hierarchy for each PID and supplies positive desktop-role evidence to
  `tm-core::classify`.
- A user-manager or nested `session-N.scope` `app.slice/<unit>.scope` or
  `.service` identifies an app family by cgroup only for the standard `app-*`
  shape or a Snap launcher (`snap.*.*.service`/`.scope`). It becomes an App
  only after a complete capped `/proc/<pid>/environ` read contains a
  non-whitespace `WAYLAND_DISPLAY`, `WAYLAND_SOCKET` or `DISPLAY`. A complete
  headless recognized app unit becomes Background. Arbitrary but well-formed
  units such as `sleep.service` or `run-u42.scope` remain weak context and
  become Apps only with a validated Flatpak/Snap/GIO/BAMF launcher identity;
  inherited display variables alone leave them Unknown. Unavailable, partial,
  oversized or ambiguous environment evidence also leaves the role Unknown.
  Display variables are a gate only, never app-family identity.
- Exact `session-N.scope`, user-manager `init.scope`,
  `background.slice/<valid-unit>` and `session.slice/<valid-unit>` are
  authoritative Background evidence. Generic `user@UID.service/...`
  membership, direct app.slice membership without a unit, and other generic
  session descendants are weak context, not guessed Background. Nested
  session app scopes are parsed before assigning the session-wide role.
- Top-level `system.slice` and `init.scope` are System only when
  `/run/systemd/system` exists and `/proc/1/comm` resolves to exactly
  `systemd`; this check is cached. WSL layouts whose PID 1 is not systemd keep
  their synthetic `/init.scope` evidence Unknown. Hybrid cgroup files parse
  both the unified `0::` and compatibility `name=systemd` candidates. A
  meaningful unified path wins; otherwise a useful named path is used, so a
  root or neutral unified path cannot hide real evidence. Different meaningful
  candidates across the two authorities fail closed, as do conflicting
  candidates within one authority. Escaped, traversal, mismatched-user,
  malformed and unrelated paths remain Unknown.
- The user-scope prefix is canonicalized once with exactly one leading slash,
  and every app-family key uses that canonical prefix. `ProcessEntry` carries
  a serialized/defaulted authoritative desktop-role marker, including explicit
  Unknown, so the UI can distinguish Linux collector facts from Windows or
  legacy fallback data. The Linux collector passes that same marker into
  `ClassifyInput`; it never passes the raw `None`, which would invoke the
  legacy Unix userspace-name fallback for an authoritative Unknown.
- `/proc/<pid>/environ` is read only after the cgroup proves user-session
  context; it is capped at 64 KiB and must be complete.
  `FLATPAK_ID`, `SNAP_INSTANCE_NAME`, `GIO_LAUNCHED_DESKTOP_FILE` and
  `BAMF_DESKTOP_FILE_HINT` may supply family identity only when the underlying
  cgroup role is weak and the graphical gate is positive. They never override
  authoritative Background/System roles, and desktop-wide variables such as
  `XDG_CURRENT_DESKTOP` never identify an app.
- `tm_core::classify::ClassifyInput` now requires a public
  `ProcessPlatform::{Windows, Unix}` discriminator. Windows applies PID <= 4,
  kernel-pseudo evidence only when the kernel's bare-name inventory or an
  unavailable path supports it, `IsProcessCritical`, and verified core images;
  Unix applies boundary-aware kernel-thread prefixes and the conservative
  userspace infrastructure-name fallback. Unix does not apply Windows low-PID
  assumptions, macOS `Migration Assistant` is not the Linux `migration/*`
  thread, and a Windows image such as `migration.exe`/`kworker.exe` is not
  System merely because its name matches a Linux kernel thread.
- Classification precedence is platform-specific hard System evidence,
  observed X11 window, complete X11 no-window evidence, positive
  App/Background role, Unix user-space infrastructure-name fallback, then
  Unknown. A positive Linux role refines userspace names such as the user
  `systemd` manager or `dbus-daemon`, even at a low container PID. An explicit
  collector Unknown does not become a System fact merely from such a name.
- `ProcessEntry::app_group` carries a stable family key derived from the full
  validated transient unit path, or a sanitized launcher-hint identity on weak
  user-session evidence. App-root selection prefers a positively windowed
  member; when no member has a window it uses the deterministic
  creation-tick then PID ordering. The Processes page seeds root evidence from
  both windows and native App roles, synthesizes same-group family edges even
  when PPIDs are disconnected, and never lets window descent overwrite explicit
  Linux Background/Unknown, native app-family evidence, or a parented legacy
  Background row whose name is a cross-platform core boundary.
- Desktop evidence is cached per collector, keyed by PID and the
  already-validated boot-relative start ticks. Every cache hit re-reads
  `/proc/<pid>/stat` and discards/reinspects on a generation mismatch, so PID
  reuse cannot inherit an App/System role, session or app group. Entries expire
  after a deterministic 4.5-5.5 second per-generation stagger around the
  five-second nominal TTL, dead PIDs are pruned each sampling tick, and cached
  evidence is reused for the logind session id as well.
- `execve` preserves PID/start ticks and can replace the environment, while
  cgroup movement also preserves both. Therefore launcher identity and cgroup
  role can trail for at most the staggered cache TTL; the cache does not claim
  that environment or cgroup membership are immutable. This residual is
  deliberate and pinned by tests.
- Linux app identity is systemd app-unit/launcher metadata plus graphical
  evidence, not compositor focus. It is not an exact focus state or window
  list, cannot identify an app that neither uses a recognized user-session
  unit nor exposes a complete graphical environment with trusted launch
  metadata, and deliberately avoids GNOME Shell.Introspect and interactive KWin
  APIs. WSL without real systemd or a relevant systemd user hierarchy retains
  Unknown rather than inferring roles from WSLg or a desktop-wide environment.

## Linux privileged actions (2026-11-23, source-reviewed, not compiled here)

- Linux process actions execute directly and remain same-user operations. A
  permission failure reaches a fail-closed policy: the portable, user-writable
  TaskMan image is never executed as root, so kill/suspend/resume, priority and
  affinity do not gain a privileged fallback.
- Service start/stop/restart execute directly first. A real authorization
  failure retries only a canonical root-owned `systemctl` path through
  `pkexec`; an explicit denial is returned, not hidden by a second fallback.
- A root-only typed `--linux-privileged-action=...` parser remains available
  for a future protected installation, but the portable GUI never gives that
  request to `pkexec`. Elevated GUI relaunch and arbitrary elevated Run remain
  unavailable rather than turning `pkexec` into a mutable-code or shell runner.
- Linux shell actions use direct `xdg-open` argv; Run parses argv without a
  shell, creates a process group and reaps the child off the action lane. Its
  dialog copy names a program plus arguments instead of claiming folder or
  document launch support.
  `run_new_task_probe` remains non-launching on Linux; the Run dialog now calls
  `run_new_task` so it can report a real spawn error.

## Routing

- Build/release: `build.md`.
- Layout: `repo-map.md`.
- Style: `codestyle.md`. Diagnostics: `debug-tools.md`.
- Accepted gaps: `known-debt.md`. Chronology: `log/recent.md`.

## Open Threads

- Analyze wait chain, processor-group-aware affinity (>64 CPUs), packaged/
  MSIX startup tasks, live kernel dump, AccessKit accessibility pass,
  production code signing, and disposable-VM service ACL/recovery validation
  — see `known-debt.md` and `core-service.md`.
