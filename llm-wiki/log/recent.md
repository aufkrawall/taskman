- **Autoruns "Jump to entry…" (Windows):** Added `PlatformActions::jump_to_autorun_entry`, `autoruns_switch::jump_to_entry` / `jump_target`, and `process_ops::open_regedit` / `open_task_scheduler`. Writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Applets\Regedit\LastKey` (preserving any localized root prefix, defaulting to `Computer`) and launches `regedit.exe -m` for registry entries (resolving `AutorunsDisabled`, `Wow6432Node\...\Run`, `AppModel\SystemAppData`, services, IFEO, KnownDLLs, PendingFileRenameOperations, Winsock namespaces), reveals Startup folder / PowerShell profile files in Explorer, and launches `taskschd.msc` for scheduled tasks. Wired to toolbar, row context menu, and `Ctrl+J`. Runs in the GUI session (never LocalSystem). Unit-tested target resolution and localized `LastKey` formatting; live `regedit.exe -m` launch not executed headlessly.
- **Autoruns permanent delete (Windows, broker protocol v21):** Added `PlatformActions::delete_autorun`, `autoruns_switch::delete` (covering Run keys + Startup folders + `StartupApproved`, SCM `DeleteService`, `ITaskFolder::DeleteTask`, registry values/subkeys including `AutorunsDisabled` copies, IFEO keys, service `FailureCommand`, PowerShell profiles, list values, and `PendingFileRenameOperations`), and `BrokerRequest::DeleteAutorun` (`Reach::Machine`, protocol v21). Refuses `Required`/`WindowsOwned`/`Unswitchable`, packaged Store tasks (`logon:package:*`), and Winsock catalog entries (`winsock:*`). UI adds toolbar **Delete** button (`Icon::Trash`), row context menu item, `Delete` key shortcut, and mandatory confirmation dialog (`delete_confirm_dialog`, Cancel focused by default). Tested: HKCU scratch-key deletion of live + disabled values/subkeys/lists/pending renames, broker refusal/reach, and keyboard cancel + confirm flow in `app_keyboard_tests`. Not tested live: deleting a real SCM service or elevated scheduled task on the dev host.
- **Autoruns "Everything" category spacing:** Added a non-selectable `DisplayRow::Spacer` row between adjacent categories in `build_display_model` under `CategoryFilter::All` (`autoruns.rs`), rendered as a blank `row_h` band without guides or hover highlight and skipped transparently by keyboard navigation (`moved_selectable_row`), type-ahead, and selection.

## 2027-01-02 - Autoruns: Hide Microsoft / Hide Windows leak audit & resolution fixes

- Audited real host autoruns output with `hide_microsoft = true && hide_windows = true`: visible entries dropped from 212 (190 suspects) to 86 (third-party apps + a handful of orphaned/missing-file entries).
- Fixed seven root causes in `autoruns.rs`, `startup.rs`, and `drivers.rs`:
  1. `resolve_image_path` / `image_of`: switched `.exists()` to `.is_file()`, added progressive whitespace-boundary prefix resolution for unquoted commands with spaces (fixing Defender `MpCmdRun.exe` and Office `OfficeC2RClient.exe` truncating to directory paths), added `SysWOW64\` and extensionless `.exe` fallbacks, and expanded relative `system32\`/`syswow64\` paths.
  2. `scan_services`: required an explicit `Type` DWORD and skipped all driver/adapter/recognizer types (`service_type & 0xF != 0`), removing ~65 non-service config/perf-counter subkeys and `Fs_Rec`.
  3. `scan_ifeo`: restricted IFEO autoruns to `Debugger`, `VerifierDlls`, and non-zero `GlobalFlag` (dropping pure `MitigationOptions` Exploit Protection flags and bare `UseFilter`).
  4. Packaged/Store apps (`startup.rs::resolve_package_executable` + `autoruns.rs`): resolve `PackageRootFolder` from `HKCU\...\AppModel\Repository\Packages` + `AppxManifest.xml` executable, and fall back to verifying `<root>\AppxSignature.p7x` when an MSIX inner `.exe` (such as `Photos.exe`) has no embedded signature.
  5. `resolve_clsid_path`: fall back to `AppID -> LocalService -> ServiceDll/ImagePath` for service-hosted Windows COM tasks (`StartComponentCleanup`, `ReconcileLanguageResources`, `ReFsDedupSvc`, `SharedPC`).
  6. `drivers.rs`: fall back to `%SystemRoot%\System32\drivers\<service_name>.sys` for registered drivers with empty `ImagePath` (`exfat`, `ReFS`, `ReFSv1`).
  7. `strip_nt_prefix`: strip leading `smss.exe` `*<digits>` flags before `\??\` in `PendingFileRenameOperations`.

## 2027-01-02 - Autoruns: PendingFileRenameOperations / PendingFileRenameOperations2

- Added `PendingFileRenameOperations` and `PendingFileRenameOperations2` (`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager`) to `BootExecute` in `autoruns.rs` and `autoruns_switch.rs`.
- Raw `REG_MULTI_SZ` UTF-16LE buffers are parsed as `(src, dst)` pairs directly without dropping empty strings before pairing (deletions use an empty `dst` string `src\0\0`; only an empty `src` ends the list; leading `!` on `dst` denotes `MOVEFILE_REPLACE_EXISTING`).
- Entries are switchable (`AutorunSwitch::Risky`, machine-wide through the existing `SetAutorunEnabled` broker request — no protocol bump) using `Session Manager\AutorunsDisabled\<value>` + `TaskManOrder.<value>` to preserve pair order, and removing the active value cleanly when the last pending entry is switched off.
- Tested: pure pair round-trip with embedded empty delete targets, allowlist/validation in `Target::parse`, formatting of delete/rename/replace/UNC paths, and a live HKCU scratch-key disable/restore round trip including order preservation and empty-value cleanup.
- **Mica defaults & Fluent search bar:** `mica_titlebar`, `mica_sidebar`, and `mica_header` now default to `true`; only `mica_content` defaults to `false`. Raised `TITLEBAR_H` from 42 px to 48 px, reskinned `top_search_panel`'s search box to match Windows 11 Task Manager (4 px corner radius, translucent fill over Mica darkening on focus, bottom hairline when idle, 2 px `pal.accent` bottom bar when focused), and enabled press-dragging the window from the search box via `ViewportCommand::StartDrag` past a 4 px travel threshold. Unfocused presses defer focus until mouse release so dragging never flashes the accent underline, and the cursor stays on the default arrow until the field is clicked to focus (pinned by `search_cursor_is_text_only_when_focused_and_not_dragging_window`).
- **Toast lifetimes:** Added `ToastKind::{Info, Alert}` (`TOAST_INFO_TTL = 4s`, `TOAST_TTL = 30s`). Routine info/success toasts (`toast`/`toast_from`) disappear after 4 s; warnings and errors (`toast_alert`/`toast_alert_from`) keep 30 s. Pinned by `info_toasts_expire_before_alert_toasts`.
- **Live kernel memory dumps (Windows):** Added `LiveKernelDumpOptions` (persisted in `Settings`, exposed under Settings → Advanced) and `PlatformActions::create_live_kernel_dump` backed by `ntdll.dll::NtSystemDebugControl(SysDbgGetLiveKernelDump)` (`SYSDBG_LIVEDUMP_CONTROL` v1, `LIVE_SYSTEM_DUMP = 0x161`, compressed pages, manual-reset cancel event, live file-size progress watcher, `SeDebugPrivilege` under the GUI token so user-chosen paths never become SYSTEM writes). Wired to `System` (PID 4) context menus in Details and Processes. Not tested live: actually triggering a kernel dump on the dev machine (requires elevation and captures gigabytes of RAM); ABI layout, flag mapping, and pre-cancel cleanup are pinned by unit tests.
- **Mica theme-switch polarity fix (Windows 11):** Switching Dark → Light → Dark with Mica active could leave DWM compositing the previous light Mica backdrop until minimize/restore. Fixed in two layers: (1) disabled egui's `sync_window_theme` on Windows (`main.rs`) so `egui-winit` stops racing `window_chrome::apply` with `SetWindowTheme` + undocumented `SetWindowCompositionAttribute(WCA_USEDARKMODECOLORS)` + synthetic `WM_NCACTIVATE`, and (2) in `window_chrome::apply`, bounce `DWMWA_SYSTEMBACKDROP_TYPE` (`DWMSBT_NONE` → `DWMSBT_MAINWINDOW`) and call `invalidate_client_area` whenever dark/light polarity flips while Mica is active. Pinned DWM attribute transitions in `apply_keeps_dark_mode_and_mica_in_sync_across_theme_switches`; live visual confirmation on the user's desktop still needed.

## 2027-01-02 - Mica areas below title bar, Windows/custom accent color + heat map, stuck scrollbar drag fix

- **Mica areas:** Replaced `mica_topbar` (which only made the search pill transparent inside the title bar) with `mica_header` (per-tab command header row) and `mica_content` (main content area below the header) alongside `mica_titlebar` and `mica_sidebar`. `CentralPanel` paints transparent when either `mica_header` or `mica_content` is on; `app_ui::tab_header` paints the opaque `window_bg` band for whichever half is off, and `autoruns::group_header_row` uses `TmTable::row_without_guides` instead of overpainting `window_bg`.
- **Accent color & heat map:** `tm_platform::system_accent_color` reads `HKCU\Software\Microsoft\Windows\DWM\AccentColor` (fallback `ColorizationColor`) and `Explorer\Accent\AccentPalette` (validating slot 3 matches base before using slot 1 `AccentLight2`); `titlebar.rs` bumps `SYSTEM_ACCENT_GENERATION` and wakes the UI on `WM_DWMCOLORIZATIONCOLORCHANGED` / `WM_SETTINGCHANGE`. `Settings::accent_color_mode` defaults to `System` (mirroring Windows 11 Task Manager), with `Custom` + `accent_custom_color` (default `#0078D4`). `tm_ui::theme::palettes_for_accent` derives dark/light `accent`, `accent_text`, `heat_base`, `heat_high`, `heat_sep`, and light hover fills via WCAG relative-luminance targeting so text stays >= 4.5:1 across all hues while returning `DARK`/`LIGHT` verbatim for `#0078D4`.
- **Stuck scrollbar drag over title bar:** Root cause in `win/titlebar.rs`: `WM_LBUTTONUP` checked `if btn != 0 || pressed != 0` and returned `0`. When dragging the right-edge scrollbar up over Close/Maximize/Minimize, winit holds `SetCapture` so Windows delivers `WM_LBUTTONUP` with `btn != 0` and `pressed == 0`; swallowing it left winit's capture and egui's drag stuck. Fixed to `if pressed != 0`; pinned by `client_drag_released_over_caption_button_reaches_underlying_proc`.
- **Intermittent core-service timeouts under high CPU load:** Live logs (`taskman.log.2027-01-02`) confirmed `core-service telemetry response timed out` during 100% CPU builds. `verify_pipe_server` failed `OpenProcess` on LocalSystem for every unelevated call and fell back to 4 synchronous SCM RPCs to `services.exe` per pipe call; `tm-broker-telemetry` and `run_broker`'s accept thread ran at normal priority (unlike the broker workers and sampler); and `TELEMETRY_BROKER_TIMEOUT` was 250 ms. Now `verify_pipe_server` uses handle-free `image_path::of_pid` (`NtQuerySystemInformation(SystemProcessIdInformation)`) first (SCM fallback only if no DOS path), raises `TELEMETRY_BROKER_TIMEOUT` to 750 ms, and calls `prioritize_current_thread()` on `tm-broker-telemetry`, `run_broker`'s accept thread, and `tm-taskbar-uia`.
- Not checked headlessly: live Mica look of header/content areas, live Windows accent color visual appearance, and interactive scrollbar drag in the GUI.

## 2027-01-02 - Influences: the process is examined only on a click

- Decision of the user, because of games with anti-cheat. The timer refreshes only registry, overlay windows and parent;
  the examined facts stay as they were at the click. Not tested against any anti-cheat software.

## 2027-01-02 - Influences checks through the core service (protocol v20)

- Cause: the page called the probes directly, so an unelevated GUI never used the running service. They now go through
  `PlatformActions::process_influence`.
- Tested: the combination of both answers, identity binding, caller reach, frame size. Not tested: the probes running
  as LocalSystem in an installed service, which needs the new setup on a real machine.

## 2027-01-02 - Mica with D3D12, Influences loading state

- wgpu's default `Dx12SwapchainKind::DxgiFromHwnd` offers only `CompositeAlphaMode::Opaque`, so
  `frame.info().transparent_surface` was false and the Mica gate stayed shut. `main.rs::dx12_presentation` picks
  `DxgiFromVisual` where Mica exists; eframe then also creates the window without a redirection bitmap.
- Checked with a probe window on an RTX 5070: hwnd = opaque, visual = premultiplied and DWM accepts the backdrop. Not
  checked: the look on screen, frame latency and Independent Flip with the visual.
- Influences: `pending` draws the verdict card and every check by name; the page does not shrink to its content.
  `authenticode::warm_signature_cache` is the parallel loop that autoruns had.

## 2027-01-02 - Influences tab: findings instead of raw sections

- Audit result: `trf` only knows `{}`, and four strings used `{:#x}`; a test now rejects format specs in any key.
- Measured unelevated in a debug build on explorer, pwsh and Chromium processes: module list 1-7 ms, memory walk
  2-15 ms, code compare 1-10 ms, handle audit 95-130 ms. First signature check of 354 modules: about 3 s, cached later.
- Zero code patches, unlisted images or hidden PE headers on those processes, so these findings are not noisy there.
- Not tested: a process with a real overlay hook, an elevated run, and the look of the new layout.

## 2027-01-02 - Every autorun entry switchable, more start locations

- `autoruns_places.rs` is the one table for the scanner and the switch. A new registry place is one line there;
  entries with a form of their own (services, tasks, IFEO, Winsock, WMI, profiles, policy scripts) have a `Target`.
- Off state as Sysinternals Autoruns keeps it, checked against what it left on the development PC: values and subkeys
  in `<key>\AutorunsDisabled`, IFEO moves the whole image key, services keep the old start type in the DWORD
  `AutorunsDisabled`. That it stores list items in a value of the same name there is from memory, not checked.
  `TaskManOrder.<value>` beside it is ours: it puts list items back in their place.
- Credential providers and time providers use the flag Windows itself reads (`Disabled`, `Enabled`).
- Tasks come from `ITaskService` (213 tasks in 0.15 s). The files below `System32\Tasks` are not readable without
  elevation, which was the empty Tasks category. Through the service the list has every user's tasks.
- Left out: WMI consumers and policy scripts are listed but have no switch; browser extensions, `exefile`/`htmlfile`
  handlers and service triggers are not listed.
- Tested: round trips on scratch keys below HKCU and a real scheduled task. Not tested: a real service, driver, LSA or
  namespace entry through the installed broker.

## 2027-01-02 - Mica window frame measured on screen; advanced autoruns default and staged

- Measured with a small probe window (same styles, `WS_EX_NOREDIRECTIONBITMAP`, Mica, 150 % DPI) and real
  screen pixels. Off-screen capture (`PrintWindow`) does not clip the frame and cannot show the defect, and
  `DWMWA_EXTENDED_FRAME_BOUNDS` reports the right bounds either way.

  | `WM_NCPAINT` | visible frame | native buttons behind the strip |
  | --- | --- | --- |
  | `return 0`, a clipped or an empty region | whole window rectangle (thick) | no |
  | forwarded unmodified | client area | yes |
  | forwarded unmodified, no `WS_SYSMENU` | client area | no |

  The DWM margins (`-1`, `0`, 1 px, pixel-exact), the `WTA_NONCLIENT` flags, the `WM_NCACTIVATE` lParam and
  `DwmEnableBlurBehindWindow` change neither column.
- So `win/titlebar.rs` forwards `WM_NCPAINT` untouched and keeps `WS_SYSMENU` off while Mica is on
  (`WM_STYLECHANGING`, because winit rewrites the whole style). Minimize, maximize, restore, close and Alt+F4
  work without the style; the system menu does not, so the subclass shows it. Clearing the style only around
  the forwarded message does not help. Not checked: the Snap Layouts flyout without `WS_SYSMENU`.
- Advanced autoruns: `list_autoruns` hands out a preview before any image is read, then warms the signature and
  version caches on up to 8 threads, then builds the complete list. `Poll::start_staged` carries the preview;
  only an empty page shows it. Debug build, 1153 entries, 640 images: 4.8 s -> 0.24 s to the first rows, 1.4 s
  to the complete list.
- The advanced view now answers to the table id `startup` (the tab key), which is what routes keyboard focus;
  its column widths stay under `autoruns`.
- Resolved later that day (entry above): unelevated, the Tasks category showed 0.

## 2027-01-02 - Doubled caption buttons with Mica: three root causes

- Superseded for `WM_NCPAINT` by the entry above: the clipped region caused the thick frame.

- Root causes of native Min/Max/Close buttons doubling behind the egui-painted strip
  (`win/titlebar.rs`, `win/win32/window.rs`):
  - `suppress_nonclient_caption_drawing` passed a 4-byte `u32` to
    `SetWindowThemeAttribute(WTA_NONCLIENT)`, which reads an 8-byte `WTA_OPTIONS`
    (`dwFlags` + `dwMask`) — `E_INVALIDARG` on every window, so the legacy GDI caption
    was never suppressed. Now passes the struct and returns whether it was accepted;
    pinned by `nonclient_caption_suppression_is_accepted` (verified failing with the
    old ABI, passing with the struct).
  - `WM_NCACTIVATE` was forwarded with its original lParam: DefWindowProc then repaints
    the native caption synchronously WITHOUT going through `WM_NCPAINT` (dragging a
    window fires it). Now forwarded with `lParam = -1` — the Chromium/Electron/Qt/WPF
    pattern: updates the internal active flag, no synchronous caption repaint.
  - `WM_NCPAINT` now clips the top caption strip out of the update region before
    `DefSubclassProc` (`paint_nonclient_without_caption`): works on its own copies of
    the region, never deletes the wParam HRGN, NULLREGION → return 0, every failure
    forwards the message unchanged. DWM still maintains borders/shadow/rounded corners.
- `WTNCA_NODRAWCAPTION` hides title text/icon only, NOT the Min/Max/Close buttons —
  those stay off via the HTCLIENT hit codes plus the clipped paint.
- `Region::subtract` (`win/win32/gdi.rs`) now returns the `GDI_REGION_TYPE` instead of
  bool; its one caller (`taskbar_monitor/visibility.rs`) compares against `RGN_ERROR`,
  same semantics as before. `Region` gained `copy_of` (copy a region the caller does
  not own) and `raw`.
- Not covered headlessly: the actual paint behavior. GUI check: move the window with
  Mica on — no doubled buttons, corners rounded, frame clean, Snap Layouts on Maximize
  hover. Fallback if this ever regresses: with DWMWCP_ROUND + pixel-exact margins kept,
  `WM_NCPAINT => return 0` outright was never tested in that combination.

## 2026-12-29 - Bumped `egui-clearcpu` to `0.38.1-clearcpu.14`, tearing measured

- `.13` still tore in two cases: windows below 1.5 million pixels (`BitBlt`, 0.3 to 0.9 % of scrolled
  pictures), and large ones once nearly each time they were shown again after being hidden or covered.
  `.14` (`26f34587`) fixes both. See `render-pipeline.md`.
- To measure next to a running TaskMan: `--instance-unresponsive` with `TASKMAN_CONFIG_DIR` and
  `TASKMAN_DATA_DIR` starts a second one that leaves the first alone. `TASKMAN_FPS_PROBE=1` and
  `TASKMAN_SCROLL_PROBE=2` scroll it.

## 2026-12-28 - Bumped `egui-clearcpu` to `0.38.1-clearcpu.13`

- From `.10` to `.13` (`65c52b1f`); no API change, only pins and lockfile here. Brings display-paced frames,
  even wheel scrolling, threaded painting of large changes, and tear-free presentation through a
  WARP swap chain for large windows. See `render-pipeline.md`.

## 2026-12-27 - `zbus` 5 patched for RUSTSEC-2026-0724, graph lines at the limits

- AccessKit and `atspi` have no release for `zbus` 6 (AccessKit #881, atspi #391 in review), and the
  `zbus-5` branch upstream has no fix. `vendor/zbus` adds it to 5.19.0.
- Decoding an unknown header field and dropping it is not enough: 32 nested structures or a missing
  file descriptor, which a bus passes on, still end the connection. The fields are skipped by bytes.
- Chart lines and marker dots are moved inside the clip rect by half their width
  (`chart::keep_inside`). `ChartGeometry::y` stays exact because fills use it.

## 2026-12-27 - Compact rows and the Details tree by default

- `Settings::row_density(table)` covers all seven list pages; `app_ui::row_spacing_menu` is the
  menu entry. Lists in dialogs stay at 20 px (the file list at 24 px) without a switch.
- Defaults were written into every `config.ini`, so a changed default has to tell them from
  choices. Old `processes_row_density=normal` is ignored, `details_row_density=normal` was a choice
  and is kept. The tree is on unless `[sort]` has a `details` entry, which every choice leaves.

## 2026-12-27 - Core service: privilege-escalation audit and fixes

- Read-only audit of the GUI/service split on both systems. No request ran a caller's own
  code as SYSTEM or root; the gaps below are closed. Details: `core-service.md`,
  `linux-core-service.md` (section Approval).
- Linux: polkit decides about units, foreign processes and dumps; dumps are bounded; unenrolled
  uids are refused first.
- Windows: `%ProgramData%\TaskMan` has to come from an administrator; the caller's token decides,
  not only the image path; standard users reach only their own processes; pipe I/O has a deadline;
  only the installed GUI can become the Task Manager replacement.
- Setup handles shortcuts as the desktop user (`InstallUser::act`). App and service link with
  `/DEPENDENTLOADFLAG:0x800`, so static imports come from System32.
- The first pipe deadline used `CancelSynchronousIo` from a watchdog thread. The gate hung on
  it: a debugger showed the read and the cancel both stuck in the kernel. `ServerPipe` uses
  overlapped I/O instead (360 repeated runs under load).
- The Linux broker ran end to end in WSL with a stand-in for `pkcheck`; the exit codes of
  the real one (polkit 128) match. Building the Arch package now needs `polkit` installed.
- Checked and not a problem: `GetFileType` on a pipe with a pending read returns at once
  (`a_target_waiting_on_a_pipe_does_not_block_the_walk`).
- Not tested live: a real polkit dialog, an elevated install over a planted folder, and a
  standard user as the enrolled account. These need a VM.
- Dialogs: `resize_corner_size = 0`, the grip covered the button in the corner.
- `egui-clearcpu` `0.38.1-clearcpu.10`: `.9` without a build I/O change that was published by
  mistake. Same library code.

## 2026-12-27 - `unsafe` audit and reduction, `egui-clearcpu` `0.38.1-clearcpu.9`

- Production `unsafe` blocks went from 993 to 374, all with a `SAFETY:` comment (before: about
  160). Windows 767 -> 292, Linux 165 -> 66, installer 38 -> 4, app 13 -> 2, macOS 10. About half of
  the Windows ones are in the `win32` layer. The rules are in `codestyle.md`.
- New layers: `win/win32/` (safe Win32, shared with installer and app) and `linux/sys.rs` (what
  `rustix` lacks). The registry goes through `windows-registry`.
- The fork's one gap was a missing `GdiFlush` before the CPU painter touches the DIB again; `.9` adds it.
- What stays unsafe: ETW, PDH, UI Automation and window procedures, `CreateRemoteThread` (module
  unload), GDI presentation, NVML, `bpf`/`perf_event_open`, `ptrace`.
- Defects found on the way: the installer and the CPU topology read OS buffers as structures they
  were not aligned or long enough for; perf and BPF rings were read through references into
  memory the kernel writes; `readdir` entries were taken as whole structures; an activation view
  could be read while its handle was closed; an ETW context was freed by hand; the version reader
  trusted lengths from the file; an icon bitmap was read while selected into a DC.
- `rustix`'s `SO_PEERCRED` is not usable: it stores the pid as a non-zero type, and the kernel reports
  0 for a peer in a PID namespace it cannot see. `sys::peer` keeps libc for that.
- RUSTSEC-2026-0724 is fixed for the direct `zbus` 6 dependency (6.9.0). The `zbus` 5.19.0 that
  AccessKit brings in for Linux has no fixed 5.x release. (Patched later that day.)
- `a_live_trace_counts_and_names_every_closed_file` (ignored, needs root) runs the real eBPF tracer.
  It works in WSL, where process snapshots do not: the kernel counts under PIDs of the outer
  namespace. As root, `elevated_run_is_rejected...` and `failed_first_write_does_not...` fail; both
  assume an ordinary user.

## 2026-12-25 - Bumped `egui-clearcpu` to `0.38.1-clearcpu.8`

- Bumped all egui fork patches and `egui_software` to `0.38.1-clearcpu.8` (`8bb2f4e5f`), picking up
  all review fixes across `eframe` (consume-on-present `FrameBuffer` fixing macOS CoreGraphics black
  frames, Frame 1 error guards, `wasm32` feature cfg, `handle_platform_output_with_event_loop`,
  `RepaintNext` on reveal from `App::logic`, `Occluded` wakeups), `egui_software` (dirty
  `forget_last_frame` invalidation, additive uniform fills, `paint_text` curve-cache invalidation,
  wide-feathering/overflow/NaN guards), `egui` & `egui-winit` (desktop mouse-button bitmask,
  viewport-scoped hover/stable-rect/`hit_test_last_pass_for`, pointer-frame pacing, finalized
  modal focus clamping + Shift+Tab wrap, AccessKit ancestor resolution), `egui-wgpu` (lockstep
  `TextureSnapshots` drain sync, topmost `prepare` fallback, `Suboptimal` reconfigure), and
  `epaint` (in-place blend-only `TextOptions` updates, `NaN` guards, bounded glyph scratch).

## 2026-12-25 - Review follow-up fixes and `egui-clearcpu` `0.38.1-clearcpu.7`

- Bumped all egui fork patches and `egui_software` to `0.38.1-clearcpu.7` (`52a2cbbfc`): fixes
  `DamageTracker::plan` evicting the oldest history entry before ORing `MAX_BUFFER_AGE - 1`
  frames, preserves additive premultiplied blending (`a == 0`, non-zero RGB) across span/raster
  paths, caps `coalesce_dirty_rects` pairwise merging at 64 strips, adds coordinate/UV/stroke
  bounds guards, and updates `Context` AccessKit atomic mirrors under the write lock.
- `tm-platform/src/linux/mod.rs`: `ProcMetaEntry` now stores `comm` and `sampled_at` so `execve()`
  (`comm` change with unchanged `(pid, start_ticks)`) invalidates cached `exe_path`, `uid`,
  `cmdlines`, and `elf_classes` immediately, and a staggered 5 s foreground TTL piggybacks on the
  `/proc/<pid>/status` cadence to pick up `setuid()` privilege drops; first-sight PIDs failing the
  post-read `still_same` check are skipped instead of emitting mixed-generation rows.
- `tm-app/src/tabs/details.rs`: gate `Cache` staleness and `cells` reuse on `Arc::ptr_eq(&c.snap, &snap)`
  so `proc_idx`-keyed formatted cell strings can never cross distinct snapshots sharing a timestamp.

## 2026-12-25 - UI, table, and platform sampler performance pass

Measured with `frame_cost` (busy 300-process snapshot, 2241×1680 px @ 150% DPI, release)
both against the prior `0.38.1-clearcpu.5` pin and against `0.38.1-clearcpu.6`
(`ed57774e9`, now pinned in `Cargo.toml` and `crates/tm-app/Cargo.toml`):

- **`tm-app` UI/table optimizations:**
  - `tabs/details.rs`: replaced 39 eager `String` fields per `Row` with lightweight
    `(pid, start_epoch_s, proc_idx, depth, children)` + `Arc<Snapshot>` and lazy per-snapshot
    cell memoization (`cached_field` + `format_field`) for visible rows/columns only.
    `details tick` dropped from 2.01 ms / 21,252 allocs to 0.73 ms / 1,995 allocs (pinned)
    and 0.69 ms / 0.25 ms paint / 1,410 allocs (+ fork), while `details idle` held flat at
    1,377 allocs (pinned) and dropped to 785 allocs (+ fork).
  - `widgets/tablekit.rs`: cached `is_accesskit_enabled()` per table instance (`TmTable`),
    added `with_heat_from(usize)` so `row()` omits dividers overwritten by heat bands, and
    batched `heat_cells` into fills -> separators -> selection overlay -> texts.
  - `tabs/processes.rs` + `value_columns.rs` + `icon_cache.rs` + `app.rs`: reused
    `children_all` across category filters (eliminating 4 duplicate `display_children_map`
    passes), replaced `termination_targets: Vec` with inline `TerminationTargets`, switched
    `value_text` / `RowData.cells` / `Roll::texts` to `Cow<'static, str>`, guarded selection
    pruning on `!selection.is_empty()`, avoided unchanged `process_history_cache` clones,
    and added zero-alloc borrowed `IconCache::prefetch_paths` / `prefetch_keys`.
  - `tabs/performance.rs`: cached resource card list and sparkline series per snapshot/history
    generation (`performance::Cache`), replaced double-layout `ellipsize` with single-pass
    `layout_ellipsized` / `paint_ellipsized` reusing `Arc<Galley>`, and gated AccessKit
    builders on `is_accesskit_enabled()`. `performance idle`: 671 -> 420 allocs (359 + fork);
    `performance tick`: 0.45 -> 0.36 ms pass, 997 -> 748 allocs (0.32 ms / 1.35 ms paint / 685 + fork).
  - Secondary tabs (`users.rs`, `app_history.rs`, `drivers.rs`, `services.rs`, `startup.rs`)
    + `tm-core::AppHistoryDb::revision()`: added per-tab view caches (and zero-alloc
    case-insensitive driver sorting via `tablekit::cmp_ignore_case`). `users idle`: 0.11 ->
    0.06 ms, 572 -> 248 allocs (204 + fork); `apphistory idle`: 442 -> 329 allocs (271 + fork).
- **Platform samplers (`tm-platform`):**
  - `win/version.rs` + `win/sampler.rs`: switched global PE version cache to
    `OnceLock<RwLock<HashMap<String, Arc<[String; 2]>>>>` (`query_arc`) and cached resolved
    `Arc<[String; 2]>` per `(pid, start_epoch_s, exe_path)` on `Sampler`.
  - `win/gpu.rs`: refactored `process_gpu_view` from O(pids × records) scans to one-pass
    HashMap bucketing (removed resolved item from `known-debt.md`).
  - `linux_telemetry.rs` + `linux/mod.rs`: replaced `before_refresh` + `sysinfo` process
    refresh with a direct `/proc` walk and single-pass `parse_proc_stat_summary` +
    `parse_proc_status_summary`, per-generation `proc_meta` (`uid`, `exe_path`), and O(1)
    `uid_names` lookup; skips `readlink("/proc/<pid>/exe")` on kernel threads and
    `PR_SET_DUMPABLE=0` processes. Verified natively in WSL (`cargo test -p tm-platform`:
    530 + 9 passed) and via cross-`cargo check` for Linux gnu and musl.
- **Combined `tmproject + egui-clearcpu` highlights (with `damage_tests` & `render_snapshot`
  bit-identical):** `details scroll` paint 3.17 -> 0.62 ms (5.1×), `processes tick` paint
  2.32 -> 0.82 ms (2.8×), `processes scroll` paint 3.56 -> 1.81 ms (2.0×), `processes resize`
  paint 5.13 -> 3.70 ms, `details settings` first pass 5.29 -> 3.91 ms.

## 2026-12-25 - 7-day code review fixes and Sharp default restored

- Reverted the default `TextSmoothing` profile back to `Sharp` (`tm-core/src/settings.rs`,
  `tm-ui/src/theme.rs`), keeping the 2026-12-24 quarter-pixel placement and native blend work.
- `win/drivers.rs`: catalog verification now probes SHA-256 (`CryptCATAdminAcquireContext2` /
  `CryptCATAdminCalcHashFromFileHandle2`) before legacy SHA-1, iterates all matching catalogs from
  `CryptCATAdminEnumCatalogFromHash`, passes the uppercase hex hash as `pcwsz_member_tag`, uses
  `offset_of!(RtlProcessModules, modules)` for bounds checking, and keys `META_CACHE`
  case-insensitively.
- `win/titlebar.rs`: `resolve_hover` now checks `WindowFromPoint` + `GetAncestor(..., GA_ROOT)` to
  avoid ghost caption hover through overlapping windows, and excludes the top resize strip on
  restored windows to stay in sync with `WM_NCHITTEST`.
- `tabs/drivers.rs`: routes Start through `services::dispatch_control`, gates Start/Stop/Restart on
  `service_control_busy()`, uses high-contrast theme-aware colors (and red for Unsigned), fixes the
  context menu label (`K::CopyPath`), and adds `table.describe_row`.
- `win/mapped_file.rs` + `tm-ui/src/fonts.rs`: validates font candidates before leaking mappings or
  allocations (`map_for_process_lifetime_if`).
- `linux/drm.rs` + `linux/mod.rs`: guards `process_gpu`'s NVML check behind `drm::has_nvidia_card()`.

## 2026-12-24 - text matches native text

- See render-pipeline.md, "Text profiles". Three causes, by size: glyphs rounded to whole pixels, a
  blend fitted by eye, and coarse curves in `vello_cpu`. The first is TaskMan's option, the others are
  fixed in egui-clearcpu 0.38.1-clearcpu.5.
- `Standard` is the new default. `Sharp` stays, at about 0.9 of native weight.
- The open question of the Linux weight is settled: plain blending, like cairo.
- A ClearType contrast above 1 from `cttune.exe` was rejected as malformed and turned ClearType off.
- Rejected: `Sharp` with quarter pixels off. Its hinting moves no stem sideways in the four Windows
  fonts tested, so whole pixels gain nothing.
- The user compared the installed build (CPU renderer, 150 %, dark) with Windows' Task Manager and
  found TaskMan's strokes thicker. Measured: see render-pipeline.md, "Windows' own text comes in two
  weights". Decision: `Standard` stays as it is.
- OpenGL's grayscale text is within 3 of 255 of the CPU renderer (fork test `grayscale_text`).
- Not checked: a real Linux desktop, and AMD or Intel GPUs.

## 2026-12-24 - faster opening from the tray and the taskbar display

- See render-pipeline.md, "What was left past the grace". Uses `Frame::prepare_to_show` of egui-clearcpu
  0.38.1-clearcpu.4.
- The user checked it by hand with the installed program. The time from the click to the picture was only
  measured in a test program.

## 2026-12-24 - 100 % disk activity at the start

- All drives showed 100 % active time in the first reading. The faster warm-up ticks (0.3 s) queued
  requests while the PDH worker was still opening its counters (about 450 ms, once per process), and
  the worker then collected twice in a row. PDH gives a *valid* 0 % idle for two readings within one
  tick of the system clock; 2 ms apart it was still wrong (75 %), from 20 ms on it was right.
- `next_request` in `win/perfcounters.rs` keeps `MIN_RATE_WINDOW` (100 ms) between two collections and
  merges the requests that arrive meanwhile. The counters are opened in parallel with the first tick.
- `read_pairs` drops values whose status is not valid: a new instance comes as 0 with
  `PDH_CSTATUS_INVALID_DATA`, so a drive that was just plugged in also showed 100 %.

## 2026-12-24 - snappier GUI, faster first data

Measured with `frame_cost.rs` (busy 300-process snapshot, 2241 x 1680 px, 144 Hz, Ryzen 7 5700X) and
with timers in the sampler.

- egui's default `animation_time` (0.2 s) and scroll animation cost about 30 repaints per menu, dialog,
  page switch and sort click. Both are off (`theme::install_visuals`). Settings: 208 ms and 412 ms CPU
  until settled before, 21 ms and 7 ms now.
- `Ui::disable` fades each text by copying its galley. The CPU renderer recognizes text by the galley's
  address, so the page behind a dialog was repainted on every frame (11.3 ms, now 0.1 ms).
  `block_page_behind_dialog` and `dim_page_behind_dialog` draw one shade instead; the pictures differ
  by at most 1 of 255 for 94 % of the pixels. The fork's #24 removes the cause for every other disabled
  text, such as greyed menu entries.
- Sampler: first tick 548 to 142 ms (DXGI probe on its own thread), regular tick 7.4-8.1 to 5.2-5.9 ms
  (sysinfo called `GetIfTable2` twice). Linux in WSL: first tick 116 to 18 ms (NVML).
- Fonts are mapped instead of read (`mapped_file.rs`). The file stays open without write sharing,
  because a mapped file that shrinks would crash the reader.
- Tried and dropped: `HeapOptimizeResources` after the start. The memory it seemed to free goes away by
  itself about 6 s later, when the graphics driver unloads; the call itself frees at most 1 MB.
- Left alone after measuring: the PDH groups (0.7 ms per tick), the DirectWrite query per resize step
  (0.1 ms), wheel smoothing, the tooltip delay.

## 2026-12-23 - fixes from a review of the brokers, sampler and installer

- Linux dump: the owner/dumpable check ran before the target was stopped, and PID and start time survive
  the `exec` of a setuid program. `write_core_dump(required_uid)` repeats it once every thread is
  stopped; `PtraceGuard::seize_all` lists threads until no new one shows up.
- Realtime priority: `SetPriorityClass` succeeds with High when `SeIncreaseBasePriorityPrivilege` is
  missing, and the service's privilege list left it out. Needs a service reinstall to take effect.
- `AdjustTokenPrivileges` returns an empty previous state when nothing changed; that was read as "was
  disabled", so dropping the last guard could disable a privilege that had been on.
- A trailing `$` is no proof of SYSTEM (managed service accounts); the SID decides
  (`canonicalize_machine_account`).
- Per-process network rates divide by the time since the last reading, not by one tick. App history keeps
  the last total across such a gap, so the traffic of the missed tick is still counted.
- A parent that started after its child holds a recycled PID (`parent_start_is_plausible`).
- musl stubs `sched_setscheduler` with `ENOSYS`; efficiency mode uses the raw system call now. Running
  the musl build of the `tm-platform` tests in WSL showed it; the gnu build never did.
- Flaky tests, found by running every suite repeatedly in overlapping processes (Windows, and the musl
  build in WSL), each fixed at its cause:
  - `HWND_TOP` does not order a background program's windows; the z-order test inserts each window behind
    the previous one instead.
  - `cat` still loads libraries when `spawn` returns, so its descriptor count moved; the test waits for an
    echoed byte.
  - A child forked by a parallel test keeps a copy of a lock file until its exec, so closing did not release
    the lock; the test unlocks explicitly.
  - Process-wide state shared between parallel tests (`BROKER_STOPPING`, the changed-attributes list), a
    2 ms head start for a dump cancel, a fixed 50 ms wait for "paused", a 100 ms
    silence read as "never started", and two samples in one millisecond.
  - Killing `cmd /C ping` left the `ping` running for 30 s, and its inherited output kept `cargo test`
    waiting. Tests start `ping` directly.
- Not covered by a test: the second maintenance thread of a file trace and a driver list that keeps
  growing, because neither can be produced without a real kernel session or SCM.

## 2026-12-23 - review of the changes since 2026-12-19

- Title bar: `WM_NCHITTEST` knew nothing of egui's dialogs and menus. `app_ui::titlebar_overlays`
  publishes those that reach into the bar at the end of each frame; they are `HTCLIENT` there.
- Auto-hide taskbar: a maximized window without a native caption that covers the monitor counts as
  full screen, and the taskbar stays behind it. Firefox (bug 1950441) and Zed (#16806) had the same.
  `maximized_client` leaves 2 px at that edge; `WM_DISPLAYCHANGE` and `SPI_SETWORKAREA` recalculate.
  Open: not yet confirmed on a desktop with auto-hide turned on.
- `WTD_CACHE_ONLY_URL_RETRIEVAL` was typed in as `0x4` (`WTD_NO_POLICY_USAGE_FLAG`). The WinTrust
  constants come from the `windows` crate now. All 431 driver files here verify as before.
- Several drivers can share one module (`wudfrd.sys`, `vmswitch.sys`, `tcpip.sys`): matching a row
  must not use the module up.
- Checked, no change needed: `CryptCATAdminAcquireContext` finds catalogs by SHA-1 only. All 171
  catalog-signed drivers here are found; a catalog with only SHA-256 would read as "Unsigned".

## 2026-12-22 - renamed to TRusty Task Man, About section

- Only the visible name changed (`tm_core::APP_NAME`). Install folder, `taskman.exe`, service
  `TaskmanCore`, pipe, registry keys, trace sessions, app id and package names stay: setup, the
  broker's path check, autostart and the settings folder depend on them.
- Setup replaces "Task Manager.lnk" with the new name, but only if it points to our `taskman.exe`.
- `crates/build_support/version_resource.rs` gives the three Windows binaries a version resource.
- The settings end with an About section (`about_section` in `app_ui/original.rs`).
- The README's screenshots still show the old title.

## 2026-12-22 - all dependencies and build tools updated

- Every crate is at its newest release, except what others hold back: egui's text crates (held by
  upstream egui), and second copies of `windows` 0.62 (wgpu-hal, gpu-allocator, accesskit) and `zbus` 5
  (accesskit_unix, atspi). The "unmaintained" notes for zvariant 5 and zbus_names stay until those move.
- `sysinfo` 0.40 returns errors where it used to return zeros, so `SystemMisc::uptime_s` and
  `boot_epoch_s` are `Option`s now, and an unknown uptime opens no startup-impact window.
- `zbus` 6 has no blocking API. The tray thread wraps each bus round trip in `zbus::block_on`; between
  them zbus's helper thread serves the panel's calls. Never wait synchronously inside such a future.
  Standard D-Bus errors arrive as `zbus::Error::FDO`, no longer as `MethodError`.
- `the_icon_answers_while_its_thread_waits` runs the tray against a fake panel on a real session bus;
  CI's Linux job runs it with `dbus-run-session`.
- Zig pin 0.17.1; an older release below `.zig` is no longer picked up. CI uses the v7 actions and
  Python 3.15. Minimum Rust version 1.95.

## 2026-12-22 - I/O page: resizable file columns

- Asked: resize the columns of Process Properties -> I/O like in the other tables. The list was an
  `egui::Grid` with fixed widths; it is a `TmTable` now. Kept: selectable cell text, Copy per cell,
  the row tooltip, stripes and the row height.
- Found on the way: the dialog consumed Left/Right, so the headers of every table in Process
  Properties were stuck on the first column; and the sort arrow covered the label of number columns
  in one-line headers. Both are fixed for all tables.
- Checked with the keyboard harness and with headless pictures in both themes.

## 2026-12-22 - smaller egui patches (fork tag 0.38.1-clearcpu.2)

- Every fork patch was reviewed. Upstream's own files get 3,539 added lines instead of 8,446; what
  changed is in the fork's `FORK-CHANGELOG.md`.
- The GPU memory limits moved from the fork to `small_gpu_footprint` in `tm-app/src/main.rs`, because
  egui lets an app set them. The shrinking of vertex and index buffers is gone; it saved a few MB.
- `RenderState::supports_subpixel_text` is now `Renderer::supports_subpixel_text(&device)`.
- Log lines: `Created the wgpu device in ...` and `Compiled the egui pipelines in ...` replace the wgpu
  start-up summary, `wgpu device re-created in ...` and `Revealing the window ...`.
- Checked: scrolling is the same in 72,000 simulated frames, and a D3D12 test window came back
  pixel-identical after its device was released.

## 2026-12-22 - egui 0.36.1 -> 0.38.1 (fork tag 0.38.1-clearcpu.1)

- The fork was rebased onto upstream `main` of 2026-12-17 (`74e4dac7a`). Its `FORK-CHANGELOG.md` and
  `llm-wiki/log/recent.md` say which patches became redundant.
- API renames here: `Id::new` -> `Id::unique`, `WidgetType` -> `Role`, `Key::ContextMenu` ->
  `Key::Menu`, `scroll_area::State::offset` -> `clamped_offset()`, `font_image_size` ->
  `font_image_resolution`, `Ui::id` -> `scope_id`, `Event::MouseWheel` has a `source`.
- Three changes that no compiler error or test showed: the `clipboard` feature is opt-in now, the
  symbol fonts are no longer bundled (`○`, `ℹ`), and the default style is rounder and taller. Handled in
  the manifests and in `theme.rs`; the checklist is in `build.md`, "The egui fork".
- Compared headless renderings from before and after: tables and charts are pixel-identical, also
  with sub-pixel text. Standard controls move by at most a pixel.
- egui-winit now cloaks a window briefly while it maximizes it hidden. That happens before the
  presentation gate is installed, so the two do not interfere.
- The user tested the installed Windows build of `3f5bbd07` and found no regressions. Not checked: the
  running GUI on Linux.

## 2026-12-22 - egui fork moved to its own repository

- `vendor/egui` is gone. egui now comes from https://github.com/aufkrawall/egui-clearcpu
  (branch `clearcpu`, one commit per topic), pinned by tag in the root `Cargo.toml` and for
  `egui_software` in `crates/tm-app/Cargo.toml`. How to update or use a local checkout:
  `build.md`, "The egui fork".
- Same code as before at tag `0.36.1-clearcpu.1`: the tree was compared file by file with
  `vendor/egui` at `7cfcaa52`. Only comments, the test variables of the manual GPU suite
  (`TASKMAN_*` became `CLEARCPU_*`) and one author field differ.
- `tools/check-fork.ps1` and the PowerShell probing in `build.py` are gone. The egui gate runs in
  the fork's repository; `build.py --check` still gates `vendor/winit`.
- Older entries below that name `vendor/egui/...` mean the same paths in the fork, and
  `vendor/egui/TASKMAN-FORK.md` is now its `FORK.md`.

## 2026-12-22 - CPU renderer: blank window areas after reveal cycles (painter exonerated, present path fixed)

- Reported (screenshot, Drivers tab): after scrolling/sorting, whole regions — the title strip and
  the sidebar — stayed blank in the app's background colour, recovering only where the cursor
  hovered. CPU renderer, Windows.
- **The tile-damage painter was exonerated first.** New headless gate `crates/tm-app/src/damage_tests.rs`
  drives the real `TaskManApp` frame by frame (wheel scroll, sort clicks, a hover sweep over the
  whole window, page switches, selection) and after EVERY frame asserts the incrementally painted
  buffer is bit-identical to a from-scratch full repaint of the same shapes — mirroring
  `software_integration.rs` (texture deltas before paint, freed after; live shape context; DIB age
  1). Runs at ppp 1.0 and 1.5 (the field machine is 150 %). Both pass, so the DIB always holds the
  correct frame; the loss is screen-side.
- **Screenshot forensics:** the missing regions align exactly to the 64 px tile grid (tile rows 0-2
  full width; tile column 4 painted while columns 0-3 are blank) and are coloured exactly
  (25,25,25) — `palette.window_bg`, which is the presentation gate's WM_ERASEBKGND brush colour.
  No app paint produces that colour in the sidebar area (sidebar fill is (32,32,32), the eframe
  clear colour is (12,12,12)), so the screen was erased/invalidated and never re-blitted; the
  painted fragments are the tiles that did get re-blitted (presents blit tile-aligned dirty rects).
- **Root cause class:** a reveal cycle can cost the window its composed content (hide/show drops
  it; a cloak suspends composition; a cloaked window still gets WM_PAINT, whose BeginPaint erases
  update regions with the gate brush). The software renderer cannot see a cloak — `IsWindowVisible`
  stays true — so `presented_while_visible` stays set and every present afterwards is damage-only;
  on an event-driven idle window nothing re-blits the lost regions until a hover damages them.
  `present_gate_release` uncloaked without forcing any re-blit, and the app-side "painted" signal
  is the `ui` pass, not a successful present (known-debt acknowledged this).
- **Field evidence:** today's log shows 6 cold starts, 3 "show request from another launch"
  restores, and 4× "present gate: uncovered the window without a painted frame ticks=8
  waited_ms=513" timeouts on a loaded machine (slow sampling ticks of 1-2 s); window 2563x1754 px
  at ppp 1.5, sub-pixel text Rgb, system fonts applied after the first frame.
- **Fix:** `window_chrome::invalidate_client_area` (new; `InvalidateRect(..., bErase=FALSE)` —
  non-destructive, a bailing frame leaves the region invalid instead of erasing it).
  `present_gate_release` invalidates the whole client area BEFORE uncloaking, so the queued
  WM_PAINT forces a frame that merges the full update rect and re-blits everything from the
  retained DIB. `NativeApp::release_present_gate` also invalidates when clearing a third-party
  cloak, and `finish_reveal` now watches DWM's cloak bit every logic pass and invalidates on any
  uncloak nobody here performed (virtual-desktop switch, shell) — closing the documented
  third-party-cloak residual. GPU backends were never affected (full-swapchain presents).
- **Residual / unverified end to end:** the exact trigger sequence was not reproduced live (the
  user's instance was in the tray); the fix restores the invariant "after every reveal the screen
  equals the retained buffer" for the whole class. GUI confirmation is manual: restart and
  scroll/sort/restore. If it recurs, instrument `present_rects` (log dirty rects vs OS update rect)
  and check whether a WM_PAINT arrived whose frame bailed.

## 2026-12-22 - Driver base addresses over broker protocol v16

- Reported: the Drivers tab's **Base address** column was empty for every row while the elevation
  service was running. Probes on the dev box (Windows 11 build 26300, unelevated) showed
  `NtQuerySystemInformation(SystemModuleInformation)` returning all 214 modules with
  `ImageBase = MappedBase = 0` and `EnumDeviceDrivers` equally zeroed, while `ImageSize` and the
  paths came through intact: since 24H2 both APIs withhold kernel image bases from callers without
  administrator rights. The tab enumerated drivers in-process (`BrokeredActions::list_kernel_drivers`
  -> `self.local`), so the service was never asked — the column could only fill for an elevated GUI,
  which the changelog had scoped as "when elevated" since the tab landed.
- Fix: protocol v16 `KernelModuleBases`, a target-less read-only request answered from the service's
  own `SystemModuleInformation` read (1024-entry cap plus an encoded-size check under the 512 KiB
  frame). `LoadedKernelModule` is the wire and local shape; `loaded_kernel_modules()` dedupes by
  module name and both paths feed the same merge, so an elevated GUI and the brokered GUI produce
  identical rows. `KernelDriverList { drivers, base_addresses_known }` carries the one fact a row
  cannot: whether a zero base means "not mapped" or "not disclosed". The merge key rules moved into
  `driver_module_keys` (image file name, then `<service>.sys`, now splitting on `/` as well, which
  the old inline code missed).
- Deliberate trade-off, worth remembering next time this is questioned: this is the only endpoint
  whose payload is disclosure rather than capability. It is gated like every other read (protected
  DACL, kernel-reported client PID, protected install path, SHA-256 manifest pins), and the broker
  already lets that client stop a running kernel driver — more powerful than reading the address it
  was loaded at. Recorded in `core-service.md` so a future audit sees the reasoning.
- Coverage: `a_capped_kernel_module_response_fits_the_frame_limit`,
  `the_kernel_module_read_is_a_tagged_targetless_request`,
  `the_kernel_module_read_answers_the_mapped_module_list`,
  `a_supplied_module_map_fills_the_base_addresses`, `loaded_kernel_modules_are_named_and_unique`,
  `module_keys_match_the_image_path_then_the_service_name`. The last one caught that the old merge
  missed forward-slash `ImagePath` values, and the merge test caught that SCM state and mapping are
  independent (`MsRpc` is mapped while the SCM reports it stopped) — a stopped row is not proof of
  "not loaded", which is why the page reports availability separately.
- GUI-only, unverified end to end here: the hint row, the two hover texts, and the populated column.
  Confirm from `target/release/taskman.exe` after updating the service; against the installed v15
  service the column must stay "—" with the hint shown.
- **Correction after the first report ("still empty, also elevated"):** elevation was never the
  gate. 24H2 zeroes `ImageBase` unless `SeDebugPrivilege` is *enabled* in the calling token; an
  administrator token only holds it disabled, and the service keeps it disabled while idle. So the
  v16 endpoint answered a complete module list full of zeros, and the elevated GUI read zeros
  locally. `loaded_kernel_modules()` now takes `process_ops::acquire_debug_privilege()` itself, the
  local path routes through it, and "addresses known" is derived from the map (a running kernel is
  never mapped at 0) instead of from `is_elevated()` — the elevated shortcut in
  `BrokeredActions::list_kernel_drivers` now only skips the round trip when its own read produced
  addresses. `an_undisclosed_module_map_leaves_the_addresses_unknown` pins the withheld map, and
  the enumeration logs a debug line when Windows withholds the bases.
- Environment note from the same report: the 11:57 install left no `TaskmanCore` service at all
  (the setup's service option was off), so "with the elevation service" could not have worked
  either. Both halves must be in place to see a filled column.

## 2026-12-21 - App-wide keyboard-only audit

- Method: a headless harness over the real `TaskManApp` (`_new_kittest`, fake
  `PlatformActions`) replaced guessing; most gaps were invisible to the
  widget-level tests (`app_keyboard_tests.rs`, contracts in `current.md`).
- Root causes worth remembering: frame-start `remove_temp` of data the sidebar
  reads; `register_toolbar_item` checking `Response::enabled()` (the Ui's, not
  the button's); table Tab routing applied inside dialogs; Enter/Space left in
  input after the click that opens a dialog; `request_focus` on a widget not
  drawn; dialog key consumption ahead of popups and text fields.
- Fork: modal clamp accepts popup layers; window close button outlines focus.
- GUI-only, unverified: outline looks, Alt+Space on the integrated title bar,
  native file pickers, the tray menu.

## 2026-12-21 - Drivers keyboard gaps, Tab order past page controls, tall confirm dialogs

- **Drivers had no keyboard layer** (added after the 2026-09-25 pass): no type-ahead, arrows, search
  commit or row menu key, and `TABLE_ID = "kernel_drivers"` never matched the tab key, so body/header
  focus was invisible to F6 and the list gates. Renaming it to `drivers` resets saved column widths.
  A first type-ahead test passed against the broken id because it set focus under `TABLE_ID`;
  tests must set the active content from `Tab::key()`.
- **Tab skipped page controls:** header commands jumped to `tm-header-focus`. New
  `app_ui::finish_page_controls` (Drivers chips, App history link, Details filter clear).
- **Tall dialogs:** `dialog_button_row` takes all remaining height; see `current.md` keyboard rules.
- Coverage: `tab_walks_from_the_header_commands_through_page_controls_to_the_table`,
  `a_pinned_confirmation_is_compact_and_long_text_stays_above_its_buttons`,
  `drivers::tests::{typing_selects_and_cycles_..., arrow_keys_..., committing_a_search_...,
  the_table_takes_focus_under_the_tab_key}`. GUI-only: dialog looks and the focus outline.

## 2026-12-21 - Drivers tab: Stop refused with ERROR_INVALID_SERVICE_CONTROL (WireGuard)

- **Symptom:** WireGuard driver started from the Drivers tab; **Stop** was clickable and failed with
  `ControlService(stop) ... 0x8007041C`. Afterwards SCM reports it `NOT_STOPPABLE`.
- **Cause (inferred, not reproduced on Windows):** SCM sets `SERVICE_ACCEPT_STOP` on a driver it
  starts and clears it only when `NtUnloadDriver` refuses with `STATUS_INVALID_DEVICE_REQUEST`
  (ReactOS `base/system/services/driver.c` does exactly this). So `KernelDriver::can_stop` cannot
  predict the refusal, and the app cannot unload such a driver.
- **Handling:** `actions::is_stop_refused` matches the HRESULT (the broker relays errors as text,
  in the service's locale) and the confirmed Stop/Restart toast explains it; control failures are
  now logged. Coverage:
  `win::services::tests::a_refused_stop_stays_recognizable_after_the_broker_relays_it_as_text`.

## 2026-12-21 - Integrated title bar: dimmed title while the window is inactive

- The title text (`app_ui/original.rs`, `top_search_panel`) uses `Palette::text_dim` instead of
  `text` while the frame is inactive (dark `#9d9d9d` / light `#5f5f5f`, close to the native inactive
  caption on both themes). Caption glyphs and the icon are unchanged.
- **Signal:** `WM_NCACTIVATE` in the `win/titlebar.rs` subclass (`State::active`, default `true`,
  seeded from `GetForegroundWindow` at install), exposed as `tm_platform::titlebar_window_active()`,
  with a `wake` on every real change. Not egui's `i.focused`: it is the flag
  `sync_foreground_focus` has to repair (and the app force-sets it in several places), and
  `WM_NCACTIVATE` is what a native caption keys on (it also keeps the frame active while an owned
  popup has the activation).
- Coverage: `titlebar::tests::activation_reports_only_real_changes` and
  `deactivating_the_frame_is_recorded_and_wakes_the_app_once` (real subclassed window, sends
  `WM_NCACTIVATE`). The painted colour is GUI-only — verify from the installed build by clicking
  another window and back.

## 2026-12-20 - Taskbar tooltip: first placement used a stale size; rounded corners

- **Symptom:** the drive tooltip sometimes showed over the stats widget, then jumped above the
  taskbar. **Root cause:** `Tooltip::show` called `position()` *before* `TTM_TRACKACTIVATE`, and
  `position()` measures the tooltip with `GetWindowRect`. That window is 1x1 right after creation
  (the tooltip is created lazily on first hover) and keeps the size of its last text while hidden,
  so any hover whose text size differs from the previous one placed it from a wrong height
  (`owner.top - 1 - 8` overlaps the widget); the post-activation `position()` then corrected it.
- **Fix:** activate parked at `PARKED_POSITION` (-32000,-32000; `TTF_ABSOLUTE` does no monitor
  clamping), let comctl32 size it for the current text, then place it once from the real rect.
  Regression: `tooltip::tests::first_show_places_tooltip_once_outside_owner` (records every
  `TTM_TRACKPOSITION` in a `#[cfg(test)]` list; failed before with first placement (259,91) vs final
  (191,58)).
- **Rejected:** `TTM_GETBUBBLESIZE` to measure before activation — it access-violates inside
  comctl32 v5.82 `TTGetTipSize` (the app has no v6 manifest), with either the full or a minimal
  `TTTOOLINFOW`.
- **Rounded corners:** `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUNDSMALL` (4 px, what Windows 11
  tooltips use; `DWMWCP_ROUND` = 8 px looked too round) on the tooltip window at
  creation; readback asserted in `tracking_tooltip_shows_and_hides_a_native_window`. The attribute
  is accepted on this Windows 11 build, but how it renders (border/shadow with the unthemed
  tooltip) is GUI-only — verify visually from `target/release/taskman.exe`.
- **Padding:** the control's default text margin is 0 (text touched the border). `TTM_SETMARGIN`
  of 6x3 px at 96 DPI (`margin_for_dpi`, scaled by `GetDpiForWindow(owner)`) is re-applied on every
  hidden->visible `show()` so a DPI change is followed; measured +12x+6 px on the bubble. The
  placement logic needs no change since it measures the real window rect.

## 2026-12-20 - Code review of v0.1.43..HEAD: Drivers refresh race, title-bar mouse-leave

- Review of the unreleased commits found two real defects (both fixed here); the rest was nits.
- **Drivers refresh raced the action.** `control_service` blocks until the target state (Stop: up to
  15 s), but the Drivers tab requested its refresh right after *spawning* the job, so the list was
  sampled from before the action and stayed stale for a whole poll interval — forever with updates
  paused. Same class as the `run_action_refreshing` note in `app.rs`. Fix: workers raise
  `drivers::State::action_done` when `control_service` returns (`dispatch_control` for the confirmed
  Stop/Restart, `start_driver` for Start); `show()` folds it into one `Poll::request`. The flag
  survives until the tab is next shown. `dispatch_control` now takes the service name explicitly —
  it read `services_selected_name`, so confirming a driver Stop overwrote the Services tab's
  selection; the confirmation dialog also falls back to the driver's display name.
- **Title bar never got `WM_NCMOUSELEAVE`.** The message is only sent after
  `TrackMouseEvent(TME_LEAVE | TME_NONCLIENT)`; winit registers `TME_LEAVE` for the client area only
  and `WM_NCMOUSEMOVE` is swallowed, so `DefWindowProc` never registers either. The close button
  sits in the top-right corner, so the usual way out of the window starts on it: the red highlight
  stayed until an unrelated repaint, and `pressed` stayed armed. Fix: `track_nonclient_leave` on
  every `WM_NCMOUSEMOVE` (one outstanding registration, renewed per visit; `State::leave_tracked`).
- Coverage: `drivers::tests::a_finished_control_action_requests_exactly_one_refresh`,
  `display_name_of_resolves_only_service_backed_drivers`, and two `titlebar::tests` for the
  registration/press state. The wndproc path and the Stop-then-refresh timing are GUI-only — verify
  from `target/release/taskman.exe`: Stop a driver and watch the row flip without F5; move the cursor
  off the window straight from Close and confirm the red clears.
- Open (not fixed, minor): hard-coded English strings in the Drivers tab (filter labels, stop
  tooltip, KASLR tooltip); drivers with no `ImagePath` that are not loaded get an empty path
  (SCM default `System32\drivers\<name>.sys` is not applied); `META_CACHE` is never invalidated;
  "Disabled (Trigger Start)" shows for disabled services with triggers.

## 2026-12-20 - Integrated title bar caption hover: live from the cursor, woken on change

- Reported: Minimize/Maximize/Close reacted only after a delay (the X turned red a moment after the
  cursor arrived), and reopening the window from the taskbar widget briefly painted the close button
  red with the cursor over the taskbar.
- Two root causes, both in `win/titlebar.rs`:
  - The hover was a *cache of the last `WM_NCMOUSEMOVE`*, and `HOVERED_BTN` survived a hide (the X
    button hides to the tray with the cursor still on it) and a minimize. The first frame after the
    next show then painted the stale button; nothing corrected it until a fresh move message.
  - A caption button is a **non-client** area, so none of its mouse messages reach egui/winit, and
    nothing requested a repaint on a hover change. The hover appeared on the first frame that some
    other event (a sampler publication, a toast, a client-area move) happened to paint — up to a
    second later.
- Fix: `hovered_button()` resolves the hover from `GetCursorPos` + the same geometry
  `WM_NCHITTEST` answers (`caption_button_at`, pure and unit-tested), and refuses to report anything
  for a point outside the client area or for a window that is not shown (`IsWindowVisible`,
  `IsIconic`); `refresh_hover` re-resolves on `WM_NCHITTEST`/`WM_NCMOUSEMOVE`/`WM_NCMOUSELEAVE`/
  `WM_SHOWWINDOW`/`WM_ACTIVATE`/`WM_SIZE` and calls the `wake` installed with the title bar
  (`egui::Context::request_repaint`) only when the answer changed. A hide drops the hover outright
  (`forget_hover`) because `IsWindowVisible` is still true while `WM_SHOWWINDOW` runs.
- Coverage: four pure tests in `win/titlebar.rs` pin the button mapping and the two stale cases
  (cursor outside the client area, layout one frame behind a shrink). The wake path itself is
  GUI-only (no headless harness for a window procedure); verify visually from
  `target/release/taskman.exe`.

## 2026-12-14 - v0.1.43 released (per-file I/O tracking became a setting)

- Release: `e80e8c1f` (bump), tag `v0.1.43`, 22 assets. One `python build.py --check --audit` run on
  the bump commit covered the audit (`cargo audit` exits 0 with the 10 recorded warnings,
  `gitleaks detect` scanned 1136 commits with no leaks), the format check, workspace clippy
  `-D warnings`, 78 green test suites and the complete artifact set; the reshaped loops and matches
  also got the required stable pass
  (`cargo +stable clippy --workspace --all-targets --all-features --target-dir target/clippy-stable
  -- -D warnings`), which was clean.
- Published copies re-downloaded: 11/11 `sha256sum -c` green. Windows `taskman.exe --selfcheck --mock`
  ok and `taskman-service.exe --selfcheck` ok (`protocol_version` 15); the glibc tarball's
  `--selfcheck` ran the real `platform` backend under WSL, `"ok":true` (57 processes); Arch
  `taskman 0.1.43-1`, deb `0.1.43-1` (amd64), rpm `0.1.43` (x86_64).
- An unpacked Linux tarball's `taskman-service --selfcheck` reports `"ok":false` on purpose: the
  install-root check wants the image under `/usr/lib/taskman`, and the manifest wants
  `/etc/taskman/core-service.json` with `/run/taskman` present. Verify the packaged service through
  `install-linux.sh` or a distro package instead; the tarball's `bin/taskman --selfcheck` is the
  check that works from an unpacked tree.

## 2026-12-11 - Configurable per-file I/O tracking modes (Windows protocol v15, Linux protocol v8)

- Restored retrospective per-file I/O accounting without giving up v0.1.41's anti-cheat / idle-footprint gains by adding `Settings.file_io_tracking: FileIoTrackingMode` (`OnDemand`, `WhileRunning` [default], `Always`) in `tm-core/src/settings.rs` and the Settings UI (`app_ui/original.rs`):
  - **GUI lease worker (`tm-app/src/app.rs`):** `FileIoTrackingWorker` runs off the UI thread, syncs on startup, setting change, and core-service online transition, renews the `WhileRunning` lease every 25 s regardless of window/tray visibility, parks with zero wakeups in `OnDemand`/`Always`, and sends `ReleaseLease` on clean shutdown (bounded timeout) so the kernel tracer tears down immediately.
  - **Windows (`win/file_etw.rs`, `win/core_service.rs`, protocol v15):** added `FileEtw::try_start_private` (private `SystemFile` only — background `WhileRunning`/`Always` never fall back to exclusive `NT Kernel Logger`), `BrokerRequest::SyncFileIoTracking`, and protected `%ProgramData%\TaskMan\service-policy.json` (`SERVICE_DATA_SDDL`) for boot-time `Always` startup. Elevated GUIs without the service fall back to a local private `FileTraceHost::App` lease.
  - **Linux (`linux_core_service.rs`, `linux/core_service/server.rs`, `taskman-core.service`, protocol v8):** added `Request::SyncFileIoTracking`, `StateDirectory=taskman`, and root-owned `/var/lib/taskman/service-policy.json` (`O_NOFOLLOW`, atomic rename) for boot-time `Always` attachment on `tm-file-trace` without delaying socket readiness.

## 2026-12-11 - v0.1.42 released (serde_json advisories fixed, `--audit` passes again)

- `python build.py --audit` had failed on the three `serde_json 1.0.151` advisories since v0.1.39
  recorded them. `serde_json` 1.0.157 is the first release carrying all three fixes
  (RUSTSEC-2026-0649 and RUSTSEC-2026-0650 need >= 1.0.157, RUSTSEC-2026-0659 >= 1.0.156); every
  workspace crate takes `serde_json` from the workspace dependency, so only `Cargo.lock` moved.
  `cargo audit` now exits 0 and reports the 10 pre-existing warnings (yanked transitive crates and
  the `rustix` unsound advisory) without failing; the secrets scan stays clean.
- Release: `11d70d28` (bump), tag `v0.1.42`, 22 assets. One `python build.py --check --audit` run
  on the bump commit covers the audit, the whole gate and the complete artifact set. Published
  copies re-downloaded: 11/11 `sha256sum -c` green, Windows `taskman.exe --selfcheck --mock` and
  `taskman-service.exe --selfcheck` ok (`protocol_version` 14), the glibc tarball's `--selfcheck`
  ok (`version="0.1.42"`, real backend under WSL), deb `0.1.42-1`.
- Two `gh` traps hit while publishing, both now in the publish docs: `gh release create` needs
  `-R aufkrawall/taskman` (or `gh repo set-default`, which this checkout records) because the
  `egui-upstream` remote leaves no default, and `--target` must be the FULL commit SHA - a short
  one fails with `HTTP 422 ... Release.target_commitish is invalid`.
- `--audit` does not stop after the audit: `build.py` continues into the full release build when it
  passes, so wrapping it in a `timeout` kills a build in progress (the interrupted run left a
  `taskman-v0.1.42-windows-x86_64-setup.exe` in `dist/`, overwritten by the next run).

## 2026-12-11 - v0.1.41 released (anti-cheat false-positive hardening)

- Release: `e6c699a6` (version bump), tag `v0.1.41`, 22 assets (Windows x86_64/arm64 zip+setup,
  Linux x86_64/arm64 tarballs, Arch package + 2 deb + 2 rpm, each with a `.sha256` sidecar),
  published with `gh release create -R aufkrawall/taskman` (the `egui-upstream` remote leaves
  the repository without a default, so `-R` is required or gh stops with
  "No default remote repository has been set").
- The two anti-cheat fixes were still unpushed when the previous `dist/` was built, so the bump
  commit is the first state ever gated with them: `python build.py --check` green on `e6c699a6`
  (fmt, clippy `-D warnings`, workspace tests incl. the Windows integration suite, the fork gate,
  then the complete release set and the completeness check).
- Published binaries re-downloaded from the release: all 11 `sha256sum -c` green, Windows
  `taskman.exe --selfcheck --mock` ok, `taskman-service.exe --selfcheck` ok (`protocol_version`
  14), the glibc tarball's `--selfcheck` ok with the real backend under WSL, the deb reports
  `0.1.41-1`/`amd64`.
- Still open, unchanged by this release: `python build.py --audit` fails on the three
  `serde_json 1.0.151` advisories (RUSTSEC-2026-0649/0650/0659) plus the 10 allowed warnings;
  the secrets scan in the same run is clean, and `gitleaks` found nothing in the outgoing range.

## 2026-12-11 - Anti-cheat false-positive hardening (Windows + Linux)

- Eliminated the highest-signal background anti-cheat triggers across both platforms with minimal UX trade-offs:
  - **Windows process enumeration:** `win/sampler.rs` now enumerates live processes from `CpuLoadAccountant::live_processes()` (`NtQuerySystemInformation(SystemProcessInformation)`) + `image_path::ImagePaths` (`SystemProcessIdInformation`) + `process_ops::token_identity` (`PROCESS_QUERY_LIMITED_INFORMATION`), completely dropping `sysinfo::System::refresh_processes_specifics(...)` and its persistent `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ` handles.
  - **Windows scoped privileges & PPL guards:** removed global `enable_debug_privilege()` from `Sampler::lazy_init()` and `tm-service` startup; added thread-safe ref-counted RAII guards (`acquire_debug_privilege` / `acquire_system_profile_privilege`); added minimal-access PPL fail-fast checks before `CreateRemoteThread` module unload, `MiniDumpWriteDump`, `DuplicateHandle` file I/O, and broker identity lookups; stopped 60 s broker identity retries against permanently refused/PPL targets.
  - **Windows hotkey hook & file ETW:** `hotkey_hook.rs` now rate-limits `WH_KEYBOARD_LL` head-of-chain moves within the same foreground window (`SAME_FOREGROUND_MOVE_COOLDOWN_MS = 5s`, immediate on window change) instead of reinstalling on every `Ctrl+Shift` press during gameplay, while still recovering if a game reinstalls its hook mid-session or on Alt+Tab; Windows `FileTrace` now starts lazily on demand and idle-reaps after 60 s.
  - **Linux `PR_SET_DUMPABLE=0` & lazy eBPF:** `linux/mod.rs` and `linux/core_service/server.rs` detect unprivileged same-UID non-dumpable processes (e.g. EAC v2 on Linux, credential agents) via `stat` metadata + world-readable `/proc/<pid>/status` (`status_is_unprivileged_same_uid`, avoiding `ptrace_may_access`), skipping `/proc/<pid>/{smaps_rollup,io,environ,fd}` reads and root `CAP_SYS_PTRACE` broker telemetry while continuing to serve ordinary user processes, root services, and setuid/setgid/file-capability binaries (`sudo`, `kwin_wayland`, `gamescope`, `ping`). `LinuxFileTrace` (`vfs_read`/`vfs_write`/`vfs_readv`/`vfs_writev` eBPF `fexit` trampolines) now starts lazily on first `ProcessFileIo`, notifies its maintenance thread under `wake.0` (preventing lost wakeups), and detaches after 60 s idle.
  - **Review follow-up fixes:** separated transient Windows broker `"core service work queue is full"` refusals (`BrokeredIdentity::Busy`) from permanent rejections, restored scoped `SeDebugPrivilege` fallback for elevated Windows GUIs without the core service (non-PPL token identity + command line), failed the Windows sampling tick with a warning if `SystemProcessInformation` fails instead of serving a stale process list, and resolved Windows executable paths from `ImagePaths` (`SystemProcessIdInformation`) before SCM fallback (with filename verification) so a recycled PID cannot briefly show a stopped service's path.

## 2026-12-10 - v0.1.40 released (Linux polling and frame pacing); the red CI job fixed first

- `main` was red on `35d50beb`: the Linux CI job's `Python build tests` step failed
  `test_build_arch.py::test_the_path_goes_in_with_forward_slashes` (`C:\repo` vs `C:/repo`)
  while the Windows `build.py --check` job passed. Cause: `wsl_path()` used `Path.as_posix()`,
  which rewrites separators only for a Windows-flavoured path, so the Windows literal the test
  builds from keeps its backslashes when a POSIX host parses it. The test was right and is
  unchanged; `b6f880ef` rewrites the separators explicitly, which is byte-identical on Windows.
  Verified in the Arch WSL distro (all five `tools/tests/test_*.py` modules green) and by the
  following CI run.
- Release: `2b73250a` (version bump), tag `v0.1.40`, 22 assets (Windows x86_64/arm64 zip+setup,
  Linux x86_64/arm64 tarballs, Arch + 2 deb + 2 rpm, each with a `.sha256` sidecar).
  `python build.py --check` green locally and left the complete set, CI green on `main`.
- Published binaries re-downloaded from the release: all 11 `sha256sum -c` green, Windows
  `--selfcheck --mock` ok, glibc tarball `--selfcheck` ok (real backend, logs `version="0.1.40"`).
- Still open, unchanged by this release: `python build.py --audit` fails on the three
  `serde_json 1.0.151` advisories (RUSTSEC-2026-0649/0650/0659) and the 10 allowed warnings
  recorded for v0.1.39; the secrets scan in the same run is clean.

## 2026-12-10 - `python build.py` now always builds the whole release

- Contract change, requested by the user: a bare `python build.py` must produce every Windows
  and Linux artifact from native Windows, a WSL2 distro or native Linux, and a successful run
  must leave a complete `dist/`. Previously the default built the host plus Linux x86_64 only,
  ARM64 needed `--all-targets`, a missing toolchain was a silent skip, and the pacman/deb/rpm
  half was a separate hand-run command.
- What changed in `build.py`: ARM64 is always built (Windows ARM64 natively on an x86_64
  Windows host, both Windows targets through `cargo-xwin` elsewhere, `XWIN_ARCH` per
  architecture); `build_distro_packages()` delegates the deb/rpm staging to
  `tools/linux_packages.py` in a WSL distro on Windows (`linux_package_host()`, bash+python3
  probe); `completeness_required()` makes the release set mandatory, ending every complete run
  with the sidecars and `missing_release_artifacts()`; `--allow-missing` and the narrowing
  switches opt out; `arch_package_host()` now also reaches a sibling Arch WSL distro from
  inside a non-Arch WSL distro.
- Root cause found on the way: `wsl_path()` passed the checkout to `wslpath` with Windows
  backslashes, which `wsl.exe` re-parses on the Linux side and strips (`C:Users...`), so the
  WSL `makepkg` route silently reported the checkout as missing on every
  checkout under `C:/`.
  The path is now sent with its separators rewritten explicitly
  (`str(path).replace("\\", "/")`, see `build.md`); `Path.as_posix()` was used first and only
  converted them on a Windows host, which broke CI (v0.1.40). This was why no pacman package
  ever appeared from a local `build.py` run; v0.1.39 had it built by `tools/linux_packages.py`
  instead.
- Verified on this machine (Git Bash, Arch WSL `rusty-route-arch`, zig in `.zig`): one
  `python build.py` exited 0 and left 11 artifacts + 11 `.sha256` in `dist/` (Windows x86_64
  and arm64 zip + setup, Linux x86_64 and arm64 tarballs, pacman package, deb and rpm for both
  architectures), `sha256sum -c` green on all of them, `--finalize-dist` reports the release
  complete. `--host-only` still exits 0 without the completeness check. All
  `tools/tests/test_*.py` modules pass, including the new `test_build_distro_packages.py`.
- WSL2 start probed directly in the Arch distro: `host_kind()` reports `wsl`, `makepkg` and
  the deb/rpm staging are native there, and `windows_cross_toolchain()` names
  `tools/setup-windows-cross.py --accept-microsoft-license`. That distro has neither
  `cargo-zigbuild` nor `cargo-xwin`, so a bare `python build.py` inside it fails naming both
  instead of shipping a partial release; install those two once for the same complete `dist/`
  from WSL. The driver does not install tools outside the checkout (the private `.cross`
  toolchain is the script's job, not its own).
- Not run: the full `--check` gate (no Rust source changed, and its artifact phase is the run
  above). CI keeps `--allow-missing` because a GitHub runner has no WSL distro.
- Open: a non-Arch Linux host with no `wsl.exe` still cannot build the pacman package (no
  container route); it now fails the release run with the remedy instead of skipping.

## 2026-12-10 - Linux CPU spikes: external audit verified and fixed

- Input: another agent's list of Linux-only CPU hotspots. Confirmed and fixed: uncached
  `capabilities()` probes (46 us per call, several per frame), Wayland raw motion and the
  late X11 filter, uncapped X11 software frames, swapchain rebuild per resize event, the
  full UI pass of a tray start on Wayland, icon listing wipe and per-file `stat`,
  `systemctl show` for all units every 5 s, one `loginctl` per session, the owner walk for
  unowned sockets, `/proc/stat` for `btime` each second, endless sensor polling, and the
  tracer's shared counter, per-key map walks and permanently full map.
- Overstated or deliberate, not changed: see `known-debt.md` (CPU costs left alone). The
  sampler's "12,800 interrupts/s" needs 64 threads running at once: the perf clock counts
  scheduled time only. `SensorSnapshot`'s poll was real but cheap next to the rest.
- Measured in the Arch WSL distro (debug build): service list 337 ms -> 5 ms on the second
  refresh, capability probes 46 us -> 91 ns, 60,000-entry map read 114 ms -> 10 ms.
- Verification: full Linux `tm-platform` suite in WSL; as root also the new live tracer and
  batched-read tests (verifier accepts the programs on 6.18). Two unrelated tests assume an
  unprivileged user and fail as root (`failed_first_write_does_not_leave_a_placeholder_entry`,
  `elevated_run_is_rejected_before_spawning_anything`).
- Open: GUI behaviour on a real X11/Wayland session is for the user to confirm.

## 2026-12-09 - v0.1.39 released (CPU spike fix); two long-red CI failures fixed first

- `main` had been red since 2026-11-29 (`81ba6fb3`) in both CI jobs, so the release was cut only after fixing them:
  1. `libc::sched_param { sched_priority: 0 }` fails with E0063 on musl (deprecated sporadic-server fields survive there), which broke the static Linux fallback and CI's Linux artifact step. Fixed by zeroing the struct and setting the field; `cargo check -p tm-platform --target x86_64-unknown-linux-musl --all-targets` is the check to run (`CROSS_CHECK_TARGETS` does not cover musl — noted in `build.md`).
  2. `linux::tests::efficiency_mode_toggles_sched_idle_on_child` asserted a full unprivileged round trip. The kernel allows lowering a task to `SCHED_IDLE` but refuses to raise it back without `CAP_SYS_NICE` (verified with a ctypes probe as uid 1000 in WSL: enable rc 0, disable EPERM), and that denial is what `may_escalate` forwards to the root broker. The test now accepts the denial only when `polkit::is_permission_denied` holds and the task is still idle, and still requires `SCHED_OTHER` when the privilege is present. Full Linux `tm-platform` lib suite green in WSL (504 passed).
- Release: `ccbafeea` (version bump), tag `v0.1.39`, 22 assets (Windows x86_64/arm64 zip+setup, Linux x86_64/arm64 tarballs, Arch + 2 deb + 2 rpm, each with a `.sha256`). `python build.py --check` green, distro half via `tools/linux_packages.py` in the Arch WSL distro, `--finalize-dist` complete; published binaries re-downloaded and `--selfcheck`-verified (Windows `--mock`, glibc tarball under WSL).
- Still open: `python build.py --audit` fails on three `serde_json 1.0.151` advisories (RUSTSEC-2026-0649/0650/0659; `cargo update -p serde_json` resolves 1.0.157 and was deliberately reverted to keep this release's scope). The 10 auditor warnings (unmaintained `zbus_names`/`zvariant` chain, `rustix` unsoundness) are unchanged.

## 2026-12-09 - High CPU in `taskman-service.exe` on weak 2-core CPU after cold boot / updates (Windows)

- Symptom: on a 2-core Gemini Lake notebook (Intel Celeron N4000), `taskman-service.exe` showed high CPU after cold boot; stopping and later resuming/restarting it cleared the issue temporarily before it eventually recurred (correlating with Windows / Office background updates).
- Root causes verified in code:
  1. `file_etw::State::charge_path` / `evict` death spiral: `evict(pid)` scanned all 65,536 entries of `state.open`, cloned `Arc<str>`s into a `HashSet`, and scanned `pid.files`. When `pid` hit `MAX_TRACKED_FILES_PER_PID` (8,192) or `tracked_paths` hit `MAX_TRACKED_FILES` (65,536) with all tracked paths still in `open` (including leaked entries from dropped `Close` events under boot/update load), `evict` freed 0 entries — and at the session cap `charge_path` only ever retried the single `largest` PID — repeating the full O(65,536 + 8,192) scan on every new-path completion across the machine until restart.
  2. `file_etw::State::forget_pid` / `keep_pids` scanned every bucket of `open`, `pending`, and `unresolved` (twice) on every `Process/End` and PID-reusing `Process/Start`, and cleared maps never shrank their 131,072-bucket arrays.
  3. High hot-path overhead in `file_etw.rs`: `other_request` (50–70% of `FileIo` events) and unmatched `OpEnd` (~85–90% of `OpEnd`) locked `Mutex<State>` and hashed `irp` even when `pending` was empty; `FILE_DIRECTORY_FILE` creates decoded/allocated/inserted directory paths; `resolve_name` did 4 heap allocations per `Create` and triggered 26× `QueryDosDeviceW` rescans every 5 s on non-volume opens (`\Device\NamedPipe\`, `\Device\Afd`, `\SystemRoot\`, etc.); integer kernel maps used SipHash-1-3.
  4. Priority & lifecycle bugs: `tm-service` raised the whole process to `ABOVE_NORMAL_PRIORITY_CLASS`, so `tm-file-etw` (and other ETW threads) inherited priority 10 and preempted normal boot/update/desktop threads; `tm-file-start`/`tm-file-maint` could race `run_broker` shutdown; Windows `tm-service` panic hook skipped `stop_live_etw_sessions()` and exit skipped `logging::shutdown()`; `profile_etw`/`module_etw` ignored idle-watchdog spawn failure; `disk_etw::take_window` held the callback mutex across `threads_map::thread_owners()`; `run_broker` canonicalized `manifest.gui_path` on every IPC accept.
- Fixes: per-PID reverse indices (`open_by_pid`, `pending_counts`, `unresolved_by_pid`), bucket shrinking, multi-PID candidate eviction + close-gated cooldown, lock-free `pending_len == 0` fast path for `other_request`/`OpEnd`, `FILE_DIRECTORY_FILE` skip, scratch-buffer `resolve_name` + pseudo-device filter + stack-buffered `volume_devices()`, SplitMix64 `IntHasher`, `set_background_telemetry_thread_priority()` (`THREAD_PRIORITY_LOWEST` = base priority 8), `BROKER_STOPPING` shutdown guard, panic-hook ETW teardown, watchdog spawn checks, out-of-lock `disk_etw` reseed, and cached normalized GUI path.
- Verification: 7 new regression tests in `file_etw.rs` and `core_service.rs`, `cargo +stable clippy --workspace --all-targets --all-features -- -D warnings`, full `python build.py --check --host-only` (all unit/integration/fork tests + fresh release binaries + setup package), and `target/release/taskman-service.exe --selfcheck`.

## 2026-12-03 - Processes findability vs native Task Manager (Windows)

- Trigger: side-by-side capture — ours "Background processes [130]" vs native
  "Hintergrundprozesse (72)", no "Notepad++" row, search "notepad" found nothing.
- Findings (verified live): native counts rows, not processes (its W-M rows
  alone held >= 64 processes); native groups by package identity (Suche (7) =
  SearchHost + 6 WebView2 with the same package, 83.7 MB = 23.5 + 60.2);
  native's "Notepad++" is a `dllhost.exe` with the `NotepadPlusPlus` sparse
  package; explorer/sihost/ShellExperienceHost/vmmemWSL were absent from
  native's Background and Apps lists (inferred Windows processes; none is
  critical). Native's Windows-processes section itself was not captured
  (stale-risk: confirm with a capture).
- Follow-up round (same day): package logos (`pick_logo_variant`; WhatsApp,
  Calculator, Terminal ship `targetsize-N_altform-unplated` sets, the CBS
  system package only `scale-200` and one `targetsize-24_altform-unplated`,
  Notepad++'s sparse package one plain `Square44x44Logo.png`), Switch to for
  minimized Store apps, the Processes optional columns, Details header drag,
  and a Process Properties default width derived from the I/O file grid.
- `taskbar_monitor` window tests failed once and passed on rerun and on HEAD:
  they read live desktop visibility state (pre-existing flakiness, not caused
  here).

## 2026-11-29 - Linux Processes: TaskMan and terminal-launched GUIs as own App rows

- Symptom: TaskMan started from a Konsole tab did not show as an app; its row
  was nested in the collapsed "Konsole" group (only search found it).
- Root cause (verified live): TaskMan sat in
  `app-org.kde.konsole-<pid>.scope/tab(<shell>).scope`, reparented to
  `systemd --user`; native Wayland gave it no window evidence, so it carried
  Konsole's app family as a non-root member. With a window fact alone it would
  instead have become the head of the Konsole family (windowed members win).
- Fix: GUI publishes its own window state (`linux::publish_own_window`);
  `split_launched_windows` splits windowed members launched from another
  sub-cgroup or a non-primary interactive shell. Verified with a scratch
  collector dump on this host (own process split into
  `#launched:shell-<pid>:<image>`, root, shell kept in the host family).
- Not changed (open question for the user): XDG autostart units
  (`app-*@autostart.service`: dropbox, geoclue agent, DiscoverNotifier) are
  Apps on Wayland though most are tray agents.

## 2026-11-29 - Linux I/O page: file rows no longer sum short of the written total

- Symptom: on `taskman` itself the title read "Written: 1,9 MB" over a share
  line saying 3,0 MB went to files, 1,1 MB of it "without a name", with
  "File information unavailable" above a populated table.
- Root cause: `build_measured_snapshot` capped rows at
  `MAX_TRACKED_FILES_PER_PID` (2048) WHILE iterating the kernel map, so the
  rows kept were whichever paths the map yielded first. The GUI reads several
  /proc files of every process it ever sampled, so it passes the cap within
  minutes and its biggest writers (`app-history.json` temp saves) fell into the
  omitted remainder. The page's `MAX_RETAINED_IO_ROWS` trim had the same
  arrival-order bias, and the note's remainder (the answer's unnamed + omitted)
  did not describe the page's retained rows, so title + remainder never met.
- Fix: aggregate every closed entry first, then keep open rows plus the largest
  closed rows; the page trim keeps the largest closed rows; the note's remainder
  is the file total minus the title's row sums. Regression tests in
  `linux/file_trace.rs` and `tabs/process_io.rs` fail on the old code.
- Follow-up (same day): ext4 recycles inode numbers (verified: an atomic save
  alternates two inode numbers), and the tracer names a key only on its first
  insert, so a reused inode inherited the earlier name (`app-history.json`
  "written" 740 KB; every temp save on one temp row). `IoKey` now carries
  `inode.i_generation` (+ explicit pad, 32 bytes, stack moved to
  `STACK_KEY`/`STACK_VAL` = -40/-80), `PathEvent` carries it too (parts at 40),
  and `live_generations` picks the incarnation an open handle holds; a dead
  incarnation named like an open handle joins that row. Verified live by the
  user: the installed service started the tracer without a fallback warning
  (Linux 7.3) and the I/O page's written values no longer contradict.
- Diagnosis note: the agent sandbox has its own PID namespace, so `ps`/`/proc`
  show neither the GUI nor the service; the service log is
  `/var/log/taskman/taskman-service.log.*`.

## 2026-11-29 - Linux per-file path capture, parity suite & ELF64 core dumps (protocol 7)

- Fixed Linux 6.14+/7.x `unnamed_creates` gap (`filp_close` -> `filp_close_sync`)
  by walking `dentry` + `vfsmount` inline in `vfs_*` `fexit` eBPF programs
  (`linux/btf.rs`, `linux/file_trace.rs`), updated `PropIoFileShareUnnamed`
  wording, and throttled `app-history.json` background saves (60 s visible /
  300 s hidden).
- Added Linux Process Properties `Security` tab (`linux/process_evidence.rs`),
  native Efficiency Mode (`SCHED_IDLE` + `IOPRIO_CLASS_IDLE`), `FileManager1`
  D-Bus (`ShowItems` / `ShowItemProperties`) + `Go to services`, thread `comm`
  names + `wchan` wait channels, shared `smbios.rs` RAM hardware details, XDG
  `.desktop` friendly descriptions, and pure-Rust ELF64 `ET_CORE` process dumps
  (`linux/process_dump.rs` + same-UID `SCM_RIGHTS` broker path in protocol v7).

## 2026-11-29 - Per-file "Last I/O" reaches Linux (core-service protocol 6)

- Symptom: the I/O page's per-file "Last I/O" column read "—" on every Linux
  row with `taskman-core.service` running and the file table fully populated.
- Root cause: the eBPF tracer's `IoVal` carried byte and operation counters and
  nothing else, so `linux/process_io.rs`, `linux/file_trace.rs` and the bridge
  all set `ProcessFileIo::idle_ms: None` — the column had no source at all, and
  `WireFileIoEntry` had no field to carry one even if it had.
- Fix: `IoVal` grew a fifth `u64`, `last_ns` (offset 32; the scratch value moved
  from `r10-64` to `r10-72` so the key at `-32..-8` stays put). The four
  `vfs_*` `fexit` programs call `bpf_ktime_get_boot_ns` once after the key is
  populated, keep it in `r9` (callee-saved across the map helpers) and store it
  on the hit, insert and concurrent-retry paths; `build_measured_snapshot` turns
  it into `idle_ms` against one CLOCK_BOOTTIME read per answer, keeps the
  smallest idle when entries aggregate, and leaves `None` for a zero stamp.
  `start` attaches the stamped set first and, on refusal, warns once and
  reattaches without the stamp (Linux < 5.8), so the fallback costs the column
  and not per-file accounting. `WireFileIoEntry::idle_ms` carries it over
  protocol v6 (`packaging/linux/install-linux.sh` follows).
- Rejected: deriving idle time from `/proc/<pid>/fdinfo` or `stat` mtime (neither
  reports per-process transfers), and stamping at consumption time as Windows
  does (a userspace reader would have to age every entry, and the kernel already
  has an exact clock).
- Also: the "Other (IPC)" cells now explain that the counter does not exist on
  every kernel instead of just reading "—" (`i18n::PropIoOtherUnavailable`),
  and the "Last I/O" header explains what its age is measured from.
- Not verified by execution: the emitted instruction arrays and the widened map
  value are pinned by unit tests that read the builder's output and by the
  snapshot tests, but no live verifier or elevated tracer run was possible here.
  The first run on an older kernel should show the fallback warning if the
  helper is missing.

## 2026-11-28 - Persistence write volume: app history, settings, temp sweeps

- Question: can the GUI and the elevation service cut disk reads/writes without
  changing behaviour? Measured on the live install: `app-history.json` was
  343 184 B and its mtime advanced every 30 s; two generations 31 s apart
  differed in 13 of 701 entries while `names`/`icon_paths` were byte-identical.
  That is ~41 MB/h and ~120 forced flushes/h from a 30 s timer. The service
  turned out to be I/O-free at runtime (manifest read plus two binary hashes at
  start, rate-limited log lines, real-time-only ETW), so nothing changed there.
- Change (`tm-core`): `history_writer_loop` encodes the `DbFile` once with
  `serde_json::to_vec` and skips the save when the bytes equal the last ones
  that reached the disk (`last_written` advances only on `Ok`); the serializer
  drops an `icon_paths` value that repeats its key modulo ASCII case, which the
  loader re-seeds from absolute keys. 54 % of the old file was the same identity
  string carried in three maps. `SettingsWriter` compares the rendered
  `config.ini` text with the last text it wrote; `persist::replace_file` sweeps
  stale temps once per `(destination, tmp_ext)` per process, not per save.
- Rejected: dropping `sync_all` (a power loss would leave a zero-length file and
  the loader would start fresh, losing the whole history), a record-array
  payload (−45 % but a migration), slowing the 30 s cadence (a product trade
  that widens the crash-loss window), and de-duplicating `window-state.ini`
  (an 86 B read to save an 86 B write).
- Known cost: after a reload an App History row uses the lowercased key as its
  icon key while Processes/Details use `row_icon_key(exe_path)`, so on Windows
  each app whose path has an uppercase letter costs one extra shell extraction
  per session (off-thread, prefetch-budgeted). Linux resolves through
  `icon_name_for`, which never opens the path, so only a themeless mixed-case
  glyph is at risk.

## 2026-11-27 - I/O page: Last I/O column and Hide closed toggle

- Question: the per-file list keeps every file a process ever read or wrote,
  including deleted ones. Kept on purpose (rows + unnamed + omitted = the
  process's traced file I/O; closed rows fixed the "0 B on every row" bug), so
  the change is presentation, not retention.
- Added `ProcessFileIo::idle_ms` (broker protocol v14), stamped per path in
  `file_etw.rs` at consumption time (see `current.md`), a sortable "Last I/O"
  age column and a "Hide closed" view filter in `tabs/process_io.rs`. Linux
  reports `None` (known-debt). Rejected: evicting closed rows by age (throws
  away measured bytes) and a "(deleted)" marker (not requested; would need
  existence checks).

## 2026-11-27 - Hardening refresh reliability under heavy RAM/CPU testers (Windows, Linux, D3D12/Vulkan/CPU)

- Symptom: when a RAM tester heavily saturated memory and CPU while the desktop stayed partially usable, both TaskMan's GUI and Windows taskbar monitor stopped refreshing until the tester closed.
- Root causes verified in code:
  1. `surface_visibility_transition` (`crates/tm-app/src/app.rs`) set `background = !main` ignoring `taskbar`, dropping `tm-engine` into `THREAD_MODE_BACKGROUND_BEGIN` (priority 4 + `MEMORY_PRIORITY_VERY_LOW` + `IoPriorityVeryLow`) whenever the main window was hidden/occluded while the taskbar monitor remained visible, trapping in-flight ticks under memory pressure; Windows 11 EcoQoS was also never disabled for the process or `tm-engine`/`tm-taskbar`/`tm-broker` threads.
  2. Synchronous blocking work on `tm-engine` (Windows): uncached `pe_is_wow64` disk reads on every tick for ~100+ elevated/SYSTEM processes (disastrous when standby file cache is evicted); synchronous `PdhCollectQueryData` wildcard queries; synchronous `service_catalog()` SCM RPCs with a 60 s full-cache wipe; synchronous cross-process COM `SHGetPropertyStoreForWindow` (no timeout) and up to 600 ms/tick `SendMessageTimeoutW` probes in `windows_enum.rs`; redundant `sysinfo` per-process `GetProcessMemoryInfo`/`GetProcessIoCounters`, per-tick `disks.refresh(true)`, and Registry OS-version reads; synchronized 10 s `attrs_for` expirations and 2 s telemetry broker waits.
  3. Synchronous blocking work on `tm-engine` (Linux): `/proc/<pid>/smaps_rollup` full-PTE walks triggered every tick on a 64 KiB RSS delta even for multi-GB `memtester` processes (locally and inside `taskman-service` with a 3 s `CLIENT_DEADLINE_MS`), uncached `cached_elf_32bit` misses, per-tick `statvfs` via `disks.refresh`, and per-tick `/etc/os-release` reads.
  4. `egui-wgpu` (`vendor/egui/crates/egui-wgpu/src/winit.rs`) dropped `CurrentSurfaceTexture::Timeout` frames via `SurfaceErrorAction::SkipFrame` without scheduling a retry repaint, and `UIA_STALE_LAYOUT_MAX_FAILURES = 3` hid the taskbar monitor after ~3.5 s of Explorer UIA timeouts.
- Fixes:
  - Scheduling/visibility: `background = !(main || taskbar)`, process + thread EcoQoS opt-out, `THREAD_PRIORITY_ABOVE_NORMAL` on UI/`tm-engine`/`tm-taskbar`/broker workers, `THREAD_PRIORITY_LOWEST` (normal memory priority) when hidden + out-of-band `wake_sampler_priority` on reveal, and best-effort Linux `setpriority(PRIO_PROCESS, 0, -5)`.
  - Windows sampler: cached `pe_is_wow64` (2048-entry cap, incl. misses), `AsyncPdhCollector` (`PDH_STALE_AFTER = 15 s`), `service_catalog_cached` (staggered 60–89 s config TTLs, 500 ms shared one-time startup grace), async `"tm-win-probe"` thread for UWP AUMIDs + hung-window probes, stripped redundant `sysinfo` `.with_memory()`/`.with_disk_usage()`, 5 s `DISK_REFRESH_TTL`, cached OS strings, staggered 10–15 s `attr_refresh_ttl`, cached `cmd_queried` misses, 250 ms telemetry broker timeout + 8-call/40 ms per-tick identity budget, and `UIA_STALE_LAYOUT_MAX_FAILURES = 8`.
  - Linux sampler/broker: 5 % RSS delta scaling above 256 MiB, 25 ms/tick local `smaps_rollup` budget, 60–69 s slow-PID backoff (>= 15 ms read), 120 ms server-side `smaps_rollup` budget in `collect_process_telemetry`, `TELEMETRY_DEADLINE_MS = 400 ms`, negative-cached `cached_elf_32bit`, cached OS strings, and `DISK_TOPOLOGY_TTL`-gated `disks.refresh`.
  - Engine & renderers: rate-limited slow-tick warnings (10 s window) in `tm-core/src/engine.rs`; 50 ms retry repaint on `CurrentSurfaceTexture::Timeout` in `egui-wgpu` (never on `Occluded`).
- Verification: `cargo test -p tm-platform --test integration` (20/20), `python build.py --check` (all tests, fmt, nightly clippy, Linux/ARM64 cross-checks, egui/winit fork gates, Windows + Linux glibc release builds), `cargo +stable clippy --workspace --all-targets --all-features --target-dir target/clippy-stable -- -D warnings`, and `target/release/taskman.exe --selfcheck` (`ok: true`, `sample_duration_ms: 12` across 284 processes).

## 2026-11-27 - Linux CPU and memory optimization round

- Diagnosis (host Ryzen 7 5700X, RTX 5070, 133-140 non-kthread processes, headless sway `1557x1016` and `/proc/<pid>/smaps_rollup` microbenchmarks):
  - `tm-engine` burned 12.4-13.0 % of a core idle (`--selfcheck` `sample_duration_ms = 125`): `676e4c4` added unconditional per-tick `/proc/<pid>/smaps_rollup` reads for all non-kthread processes (`108.65 ms` across 103 user PIDs alone even though only ~2 PIDs changed RSS by >= 64 KiB/s), plus per-PID heap-allocated `stat`/`status`/`io`/`cmdline`/`fd` paths, `descriptors_listable` `access()` calls even without `PROCESS_NET`, kthread re-reads of `cmdline`/`elf`, per-tick `Disks::refresh(true)`, and unconditional `sensors::nvml_gpus()` before DRM card checks.
  - Vulkan inherited `MANGOHUD=1` from desktop env (`~4.5 %` core in `mangohud-nvidia`), glibc held 5 arenas + 20 MB `AnonHugePages` (largely NVIDIA NVML `.bss` 20.1 MB + `libcuda.so` + arenas), `xdg_icons` kept decoded RGBA cache indefinitely, and `eframe`'s `software_integration` never released `softbuffer::Surface` (`7.9-28 MB` `/memfd:softbuffer`) when hidden.
- Fixes:
  - `crates/tm-platform/src/linux/mod.rs`: implemented `set_background(&mut self, bool)`; cached `PrivateWsEntry` (`>= 64 KiB` RSS delta or staggered `8-12 s` TTL, paused in background while clamped to live RSS, and negative-cached `PermissionDenied` between refreshes/broker updates) and `PeakMemEntry` (`VmHWM`, `rss > peak` or `5-9 s` TTL); added `ProcPath` stack formatting + reusable `stat_buf`/`text_buf`; stored pre-parsed faults in `deferred_io`; gated `descriptors_listable` on `PROCESS_NET`; negative-cached `cmdline` misses for `5 s`; skipped kthreads on `cmdline`/`io`/ELF; matched `Disks::refresh` to `DISK_TOPOLOGY_TTL`; skipped NVML warm-up in `drm.rs` when no DRM card is NVIDIA; removed `Vec` alloc in `process_cpu::parse_pid_cpu_stat`.
  - `crates/tm-platform/src/{lib.rs, xdg_icons.rs}` + `crates/tm-app/src/{main.rs, app.rs}`: added `tune_process_allocator()` (`mallopt` `M_ARENA_MAX=2`, `64 KiB` mmap/trim thresholds, `PR_SET_THP_DISABLE`), `trim_process_memory()` (`malloc_trim(0)` at idle post-startup/icon-burst + on hide + 16 s post-residency-grace), `DISABLE_MANGOHUD=1` default opt-out (override with `TASKMAN_ALLOW_MANGOHUD`), and `xdg_icons::shrink_transient_caches()` (clearing decoded RGBA buffers + cached directory `listings`).
  - `vendor/egui/crates/epaint/src/text/fonts.rs` & `vendor/egui/crates/eframe/src/native/software_integration.rs`: capped `FontsImpl` atlas width at `2048` (`software_integration` `max_texture_side` `Some(2048)` instead of `16 * 1024`), avoiding multi-megabyte initial font atlas rows, and added `ResidencyTimer` to `software_integration` so non-Windows targets release `softbuffer` `SurfaceState` after the 15 s hidden grace.
- Measured after release build (headless sway `1557x1016`): `--selfcheck` `sample_duration_ms` 125 -> 23 ms; `tm-engine` visible CPU 12.4-13.0 % -> 3.2-3.6 %; `AnonHugePages` 20,480 -> 0 kB; `MangoHud=False` under Vulkan with `MANGOHUD=1`; visible Software RSS/PSS 89.6/69.9 MB -> 78.5/58.7 MB (of which 23.9 MB is NVIDIA NVML `.bss` + `libcuda.so` and ~17.7 MB is binary text/rodata); visible Vulkan RSS/PSS 231.4/125.1 MB -> 223.1/116.8 MB (of which 54.1 MB PSS is NVIDIA Vulkan ICD libs + `/dev/nvidiactl` + `libcuda` and 20.1 MB is NVML `.bss`); after 17 s `--minimized-to-tray` `softbuf=False` (`Rss=77.8 MB` software, Vulkan `Rss=219.8 MB` / `Pss=104.5 MB`).

## 2026-11-27 - Overlapping chart fills after backward clock step

- Diagnosis: a notebook screenshot (`Intel Celeron N4000`, `0:00:04:11` uptime) showed "stacked transparent layers" on the big CPU chart (`1 Min.`) while the card sparkline did not overlap: pixel inspection showed Run 1 (`100%` from `x=435..551`) and Run 2 (`100%->60%->...` from `x=460..1008`) overlapping across `9.3 s` with double-blended `area_fill` (`rgb(60,117,146)` vs `rgb(53,86,103)`). Cause: `Snapshot::timestamp_ms` used `SystemTime::now()` (NTP stepped backward ~9.3 s shortly after boot), `visible_slice`/`visible_io_slice` retained pre-jump samples alongside post-jump samples, and `ChartGeometry::runs` painted both runs on the shared x-range.
- Fixes: `tm_core::monotonic_epoch_ms` (process-lifetime `SystemTime` anchor + `Instant`, with `CLOCK_BOOTTIME` in `tm-platform/src/linux/mod.rs` so Linux suspend gaps remain real) keeps snapshot timestamps monotonic; `chart::visible_window` (shared by `performance::visible_slice` and `process_io::visible_io_slice`) stops at backward/duplicate steps without pulling a pre-jump lead-in; `ChartGeometry::runs` trims/splits earlier runs overlapping newer multi-point runs (`trim_overlapped_runs`); `nearest_at` falls back to linear scan when unsorted. Pinned by unit tests in `model`, `chart`, `performance`, `process_io` and a software-rasterizer pixel test in `render_snapshot`.

## 2026-11-27 - Font rendering review fixes

- Review of 2f191f6b/ca991bb9 found: a theme-keyed grayscale curve that thinned the Light
  theme's white toast text (~17 % below raw coverage); the GPU LCD blend solving
  opposite-polarity text against pure black (up to ~16 LSB heavy); `SmoothMode::Lcd` also
  disabling horizontal hinting for autohinted fonts; `hintmedium` mapped to light hinting; a
  harness that did not mirror the app; parity docs quoting ~1-2 LSB against an 8 LSB test;
  and an untested "matches Windows 11" claim.
- Fixes: `FontColorTransferFunction::PolarityGamma` applied at render time in all four
  renderers, `polarity_split`, `text_inverse_background_luma`, `lcd_aware_hinting_target`,
  `theme::configure_text_options` shared with `text_compare`, a hardware parity suite with
  measured bounds, and a DirectWrite reference (`tm-app/src/dwrite_reference.rs`).
- The DirectWrite measurement overturned the Light calibration: `Sharp` Light was ~0.83 of
  native ink (Dark ~0.91), and native dark-on-light text is heavier than raw sRGB coverage.
  Retuned: Light gamma scale 1.10 -> 0.88, grayscale dark-text exponents 1.50/1.30 ->
  1.15/0.95. Needs a visual check by the user on the installed build.
- Debug trap: in WGSL `select(a < b, c > d, x)` parses as a template list; parenthesize.
- Linux/WSL follow-up: FreeType+cairo reference via `pango-view` (env-gated diagnostic in
  `text_compare`); Light subpixel text is 0.80-0.87 of cairo and Standard < Sharp there
  (Linux `contrast = 0`). Dozen in WSL has no dual-source blending, so no GPU LCD testing in
  WSL. A WSL target dir in `$HOME` (`CARGO_TARGET_DIR=$HOME/tm-target`) keeps builds off
  `/mnt/c` and away from the Windows target dir.
- Decision (user, 2026-11-27): no Linux calibration yet; run the bare-metal NVIDIA/Wayland
  runbook in `render-pipeline.md` (Still open) first.
- Parity diagnosis: isolated 10 LSB pixels on upright text (7 after the Light retune) were overlapping glyph margins
  (second glyph solved against the surface, pixel already inked), not calibration drift;
  `TASKMAN_PARITY_DUMP=<dir>` writes the frames.

## 2026-11-26 - Linux sampling-engine cost

- After the renderer work, an idle window's main cost was `tm-engine`: 2.7 % of
  a core (4 ‰ user, 22 ‰ kernel) with ~140 processes. Kernel time dominated, so
  callgrind (userspace only) undercounts it; `valgrind --tool=none
  --trace-syscalls=yes` counts syscalls per thread when strace is absent (it was
  ~8,300 per tick).
- Causes and fixes: sysinfo's default `tasks` walked and parsed every thread
  (`without_tasks()`, thread count from stat field 20); `System::new_all()` read
  every process' environ/cwd/threads at startup (narrow `new_with_specifics`,
  still filling the process list for the first tick's bracket); the per-process
  DRM descriptor walk ran on an NVIDIA-only box where fdinfo has no
  `drm-driver` key (render-node probe gates it); `fd_count` listed every
  descriptor (directory `st_size`, Linux 6.2+); the desktop-evidence cache
  re-read stat for a generation the caller had just validated.
- Trap: `stat` reports the fd count of other users' processes whose fd
  directory cannot be listed, and `apply_process_net` had used
  `handles.is_some()` as "sockets attributable", so root daemons would have shown
  a fabricated 0 B/s. It now asks `descriptors_listable` (`access(R_OK|X_OK)`).
  `--selfcheck` `process_net_readings` is the cross-check (it must match the
  previous build).
- Result: engine 2.7 % → 1.3 %, `sample_duration_ms` 24 → 10. Remaining: sysinfo
  still retries `exe`/`status` every tick for processes where they stay unset
  (kernel threads, other users), plus per-process `status` (VmHWM) and `io`
  reads. Replacing sysinfo's process walk with the collector's own reader would
  be the next step.
- MangoHud: `MANGOHUD=1` in the session environment loads the overlay into the
  Vulkan renderer (4.5 % of a core by itself). Measure with `MANGOHUD=0`.

## 2026-11-26 - Icon wake-up and CPU-renderer scroll cost

- The user's follow-up report ("scroll CPU still high, icons now delayed") came
  from a pacman package built at 10:23, before that day's Linux fixes. Check
  `LANG=C pacman -Qi taskman` (Build Date) before trusting a bare-metal retest.
- Icons delayed (real at HEAD as well): `icon_worker` published results without
  waking the UI, so they were painted on the next unrelated repaint, typically the
  1 s telemetry tick. Timed `grim` captures confirmed it (icons appeared ~1 s
  after the rows). Fix: `IconCache::set_repaint_context` plus one
  `request_repaint` per batch from the worker, and `prefetch_snapshot_icons`
  (all executables plus the default icon) on every new snapshot. Afterwards icons
  were on screen at 0.36 s together with the rows.
- Scroll CPU: the icon path was idle during scrolling (no `tm-icons-*` thread
  time). The cost is rendering. At 1650×1080 the CPU renderer spent 8.8 ms/frame
  in paint; the egui fork §19 fixes cut that to 7.0 ms. Vulkan in a GPU-backed
  headless sway scrolled at ~164 fps for 14 % main thread / 21 % process. A
  full-window software repaint at 4K/144 Hz cannot be cheap; Vulkan is the right
  renderer there.
- Follow-up the same day (egui fork §20): Wayland's software surface always
  reported buffer age 2, which forced a full repaint per frame. A per-present
  damage record now repaints exactly what the older buffer lacks. Idle UI thread
  1.4 % → 0.3 %, scroll probe 45 % → 29 %. Two traps found while measuring:
  (1) skipping the present of an unchanged frame removed the only frame-callback
  pacing on Wayland, and the loop spun at ~3,500 fps; now an unchanged frame is
  committed with a 1×1 damage rect. (2) A ragged damage union painted as many
  strips cost more than a full repaint (Services 7.5 → 17 ms), since the painter
  walks every shape per rect; `coalesce_dirty_rects` paints such a set as its
  bounding box.
- Vulkan per-frame CPU could not be profiled here: callgrind under the NVIDIA
  driver never warms up, and ptrace/perf are restricted. callgrind on the CPU path
  puts the egui pass at about 1.4 M instructions per frame (~0.35 ms), so the
  remaining Vulkan cost is mostly wgpu/driver submission.
- Open: integer/SIMD blending in `egui_software` (the remaining per-pixel float
  pipeline), and a texture dedupe for executables that share one icon file.

## 2026-11-26 - Linux process-icon loading (resolver caches, prefetch, headless icon check)

- Symptom, reported on bare metal (Plasma Wayland, NVIDIA): process icons on
  Processes, Details and App history loaded very slowly, one core stayed busy until
  they finished, and some icons re-loaded in bursts while scrolling.
- Measured with a Python mirror of `xdg_icons::find_icon_file` against this box's real
  theme tree (Adwaita + AdwaitaLegacy + hicolor + default): ONE icon name no theme
  ships cost ~12,300 `stat`/`open` probes and ~1,400 `read_dir`s; 400 distinct missing
  executables ≈ 4.9 M probes and 554 k directory reads. `hicolor`'s `index.theme`
  declares ~700 directories of which ~28 exist, and every lookup walked all 700. The
  miss was never cached, so the GUI's 30 s `FAILURE_RETRY_TTL` re-walked the chain for
  every icon-less row for the life of the process — the intermittent burst.
- Fix, in three independent parts. (1) `xdg_icons.rs` answers the walk from a
  `LISTING_TTL` (60 s) directory-listing cache, so a warm lookup performs no
  filesystem calls at all; declared-but-uninstalled size directories are pruned once
  per theme; a name miss is remembered for `MISS_RETRY_TTL` (30 s) unless the walk met
  a directory it could not read (`Resolution::Unsettled`), which keeps transient
  `EACCES`/`EMFILE` failures immediately retryable. (2) `icon_cache.rs` gained
  `prefetch` (a page's key set handed over on its model rebuild, never from the paint
  path), batched LRU eviction (1024 high / 768 low water) instead of a full-map sort
  per insert, a 30 s → 30 min per-key failure ladder, a 32-texture per-pass upload
  budget and `stats()` for the `TASKMAN_INPUT_STATS=1` summary. (3) The pages prefetch
  from their rebuild (`IconPrefetch` gates the three pages that rebuild every frame),
  and `taskman --selfcheck-icons` prints one JSON line with cold/warm per-key
  timings — the only way to measure icon cost without a GUI.
- Verification: the suite is green on Windows, and the same suite runs green inside
  WSL against the Linux backend. The decisive number is the ignored
  `bench_host_theme_icon_lookup`, run in release **inside WSL against the host's real
  theme tree** (`default → Adwaita → AdwaitaLegacy → hicolor`): 26 names cost 761
  directory reads and 165 ms on the cold pass — one read per directory and no `stat`
  probes at all — then **0 directory reads, 0 walks, 0.0 ms** on the warm pass.
  Residency was 757 listings (2,713 file names) against the raised 4,096 cap, which is
  exactly why the original 1,024 would have thrashed to a zero hit rate. Baseline for
  comparison, the same walk before the fix: ~12,300 probes and ~1,400 `read_dir`s for
  ONE name, i.e. ~4.9 M probes and 554 k directory reads for 400 distinct missing
  executables. `a_warm_lookup_rereads_no_directory` pins the zero-read warm path.
- Rejected: caching a name miss for the process lifetime (it cancels the "an icon or
  theme installed later must appear" recovery), and re-reading XSettings or walking
  `index.theme` per lookup to soften the process-lifetime theme snapshot.
- Two review rounds on the three branches found two things worth remembering.
  1. The pruned size-dir layout cannot be a process-lifetime cache: the prune is an
  observation, so a layout computed while a package was absent would hide the size
  dir that package installs until restart, and the miss it produced would keep being
  remembered. It now carries the same `LISTING_TTL` as the listing it is derived
  from, and an *empty* layout is cached under that bound instead of being recomputed
  per lookup (the exemption it replaced cost two `read_dir`s and an `index.theme`
  parse per walk for any theme whose tree was half-installed).
  2. `prefetch` and `lookup` must not share one in-flight ceiling: a page's rebuild
  could fill the queue with speculative keys and leave a visible row refused, then
  queued behind them. Speculative work has its own, smaller ceiling.

## 2026-11-26 - Linux bare-metal audit (KDE Plasma Wayland, NVIDIA, Arch)

- First test on real Linux hardware; 13 user reports plus findings of our own.
  Root causes worth remembering:
  - Scroll/drag CPU: eframe set `ControlFlow::Poll` after `request_redraw`,
    and Wayland defers the redraw to the frame callback → busy loop on both
    renderers. Now `Wait` off Windows (egui fork §18); the CPU renderer also
    calls `pre_present_notify`. Measured in a headless sway: 102 % → 21 % of a
    core at the same 62 fps. perf is unavailable in the agent sandbox
    (`perf_event_paranoid=2`); the FPS overlay plus `/proc/<pid>/stat` was the
    instrument.
  - Missing icons: Breeze is SVG-only; `resvg` now renders SVG/SVGZ.
  - Wayland close-to-tray/autostart: winit's `set_visible` was a no-op; fork
    §5 unmaps with a null-buffer commit and remaps with a fresh initial commit.
  - Disks at "100 %"/duplicated: one row per mount, each partition repeating
    its parent's counters. Now physical drives (`linux_disks.rs`). The literal
    constant 100 % was not reproduced (kernel counters were sane); the
    duplication is the confirmed defect.
  - Users duplicated: systemd ≥ 256 registers `user@UID.service` as a session
    of class `manager`; and `loginctl show-session --property=A,B` prints
    NOTHING on current systemd (comma lists unsupported), so session
    state/logon time had never been read.
  - Truncated names: `/proc/<pid>/stat` comm is 15 bytes.
  - Settings "without privileges" with the broker running: the Linux UI only
    showed the GUI token's state.
- New per-process providers: `sock_diag` TCP accountant
  (`linux_net_accounting.rs` + `linux/process_net.rs`), NVML per-process
  queries + DRM fdinfo (`linux_gpu_clients.rs` + `linux/process_gpu.rs`),
  `/proc/<pid>/io` activity and disk-time attribution (`linux_telemetry.rs`).
  Limits in `known-debt.md` § 2026-11-26.
- Verification harness used (not committed): headless sway with
  `WLR_BACKENDS=headless`, a private `XDG_RUNTIME_DIR` (so the activation
  coordinator does not hand launches to the user's running instance), isolated
  `TASKMAN_CONFIG_DIR`/`TASKMAN_DATA_DIR`, `grim` screenshots. Synthetic
  pointer input does not reach clients there (no pointer device), so scroll
  cost was proxied by `TASKMAN_FPS_PROBE=1`. Vulkan cannot start on the pixman
  headless compositor.

## 2026-11-26 - Processes: retire busy-helper promotion into Background

- User compared the Processes tree with the Details tree: under an editor,
  idle `cargo.exe` stayed in the app tree while its busy `rustc.exe` children
  were missing. Cause: `promote_busy_external_tasks` (2026-08-27) lifted any
  windowless, different-image App member with >= 1 % CPU (plus its own
  subtree, never its ancestors) into Background. It was written when app
  helpers were folded and invisible; with nested app trees it only split
  families and flipped rows at the threshold. Removed together with
  `is_external_family_member`; the 1 % threshold survives as
  `BUSY_HELPER_CPU_PCT` for Background `Name (N)` folding (`joins_family`).
- Tests: `busy_grandchild_stays_nested_under_its_idle_parent` pins the
  reported chain; `busy_external_helper_stays_in_its_app_tree` replaces the
  promotion test.
- Deliberately unchanged: `conhost.exe` stays a core OS image in Windows
  processes (native Task Manager folds Console Window Host under its console
  app; adopting that touches the sampler's System classification and app
  totals — open question, not done).

## 2026-11-26 - Taskbar stats hit area: fill the bar's cross axis exactly

- The taskbar widget's clickable box was the content plus at most 4 DIP of its own
  padding, capped at `avail_dip_h()` (the bar minus another 4 DIP) and centred in
  the bar, so the bar always kept at least 2 DIP of itself per side — 2 px at
  100 %, 2.5 px at 125 %, 5 px at 250 % — and more whenever the content was
  shorter than the bar. Two workers fixed it in parallel worktrees and four reviewers read the
  merged tree over two rounds. No behavioural P0 was found in the geometry, but
  round 2 caught a P0 the earlier rounds could not: the round-1 rename of
  `measure_and_render`'s parameter left two `48.0` call sites behind, i.e. a
  compile error. Nothing in this record was compiled at the time of writing; the
  gate ran after the final merge, and a "reviewed clean" claim before a compile is
  exactly how that class of defect survives.
- The durable rule lives in `current.md` § Windows taskbar monitor.
- Root cause worth remembering: `LayoutBounds` carried DIP sizes only, so the
  box's pixel extent and its DIP extent were rounded independently and neither was
  the bar. `cross_px` (device pixels, taken straight from `taskbar_rect`) is the
  source of truth now, with `dip = px / scale`.
- The review rounds changed behaviour, not just style. Round 1: the solver still
  *centred* a short box, with three tests pinning that centring — after the render
  fix that was the only remaining way to reproduce the reported dead band — and
  the window gate merely logged a short box once per 30 s from a path that always
  runs. Both now refuse it (the gate hides and diagnoses). Round 2 added the
  assertion that actually distinguishes the implementations: `cross - 1` must
  hide. The 784-case matrix alone cannot fail for this defect, because it fed
  `widget == cross`, where the old centring arithmetic produces the same answer as
  the new rule.
- Open: nothing is compiled yet; the gate runs once after the final merge. Needs
  one human pass on a real bar at 150 % and 250 % (the bottom edge especially) and
  on a 30 px Win10 small bar, where `fit_rows_into_box` can compress rows below
  glyph height by design.

## 2026-11-25 - Review pass: ETW session plumbing and the per-file trace

- Reviewed the 314-commit burst's platform side (`win/etw.rs`, `file_etw.rs`,
  `process_file_io.rs`, `disk_etw.rs`, `perfcounters.rs`, `process_threads.rs`,
  `process_ops.rs`, `sampler.rs`) by reading the current code, not the patches.
  **No P0/P1 found**; the session lifecycle, the FileIo decoder and the
  per-file attribution held up line by line, so do not re-derive these:
  - `Session` ownership is a per-name COUNT: a restarted session replaces its
    predecessor under the same fixed name before the old one drops, and the
    crash teardown zeroes each name it stops. A panic hook DOES run under
    `panic = "abort"`, so the teardown covers a release panic; only a killed
    process leaks (per-role names are reclaimed on the next start).
  - `LoggerKind::KernelFile` never reclaims: `ERROR_ALREADY_EXISTS` there is
    `StartError::AlreadyExists` -> `FileIoAccountingState::KernelLoggerInUse`,
    and `start_session` reclaims only when `reclaims_a_stale_session()`.
    `Wnode.Guid = SystemTraceControlGuid`, no
    `EVENT_TRACE_SYSTEM_LOGGER_MODE` for it, and both file kinds subscribe
    through `FILE_SESSION_FLAGS` alone.
  - The FileIo layouts are pinned against a live dump
    (`the_layouts_match_the_records_the_kernel_wrote`) for Read, Write,
    Cleanup and `OpEnd`: `Irp` really is pointer-sized at offset 8 of a
    Read/Write record. The CREATE layout — `Irp`, `FileObject`, four `u32`s,
    then the `OpenPath` tail at `2P + 16` — is ASSUMED from the MOF, not
    pinned: the hex test carries no Create record, and `create_payload_on`
    encodes the same assumption `parse_event` reads, so the two would be wrong
    together without either test failing. `the_file_trace_measures_exact_bytes_per_file`
    cannot settle it either: a file opened under the trace is re-named from the
    handle table once its bytes stay unnamed for `SEED_INTERVAL`, so its row
    can be exact with the Create decode broken. Capture a real Create record
    (and the name it resolves to) before trusting a name only a Create can
    provide. Byte accounting is completion-only (`OpEnd.ExtraInfo`, success
    status, capped at the requested size), paging requests are skipped AFTER
    retiring their `Irp`, and another REQUEST on 69..=75 or 77..=86 retires the
    same `Irp` — 76 is the completion and is decoded, never retired.
  - `handle_payload` pins native pointer width for kernel-written payloads;
    `etw::pointer_bytes` stays for user-mode-written ones (it moved there from
    `disk_etw`).
  - `State`'s caps keep `tracked_paths`/`unresolved_count` consistent through
    `evict`/`prune_dead`/`bind_epoch`/`process_ended`, and `attributed()` is
    exactly rows + unnamed + omitted.
- Fixed: the crash teardown's per-name `Vec<u16>` (an allocation in the panic
  hook, against its own doc); the `## Bounds` bullet that still claimed a
  duplicated handle's bytes stay unnamed; the `known-debt` claim that an early
  `OpEnd` is counted in `orphaned_requests` (it charges nothing at all). Then,
  from review passes 1 and 2: the "other request" opcode set contained `OpEnd`
  (69..=86 against a decoder that lists 76), one arm reordering away from
  retiring every transfer it should charge; and a reused pid's bucket survived
  its predecessor. The first attempt at the second fix only made a mismatched
  `Process/End` ("this pid's older owner exited") stop dropping the bucket,
  which left the dead owner's paths, bytes and transfer count being published
  as the live process's — and when the bucket was epoch-bound, `bind_epoch`
  removed it at the next sample anyway, taking the successor's already-measured
  bytes with it. The reuse point is now the successor's `Process/Start`: a key
  that differs from the pid's recorded one drops the predecessor's bucket, names,
  pending requests and waiting bytes, so nothing of it is published and the
  fresh bucket has no epoch to disagree with. A mismatched exit stays ignored
  (its start record already dropped that state), the rundown only SEEDS a key
  (it is a snapshot a live start can overtake), and a pid with no recorded key
  keeps the old drop-on-exit behaviour. Accepted cost, stated in the code: a
  transfer charged between a reused pid's real start and its start record
  arriving goes with the predecessor's bucket and is unknown.
- Not fixed, recorded in `known-debt.md`: a killed run that owns the exclusive
  NT Kernel Logger leaves it taken until reboot.
- Left as-is on purpose, with the reasoning: `resolve_name`'s drive rescan runs
  in the ETW consumer (one scan per 5 s, only on a miss, and `QueryDosDeviceW`
  resolves in the object manager); `disk_etw` ignores a poisoned state mutex
  while `file_etw` recovers from one (a panic inside the callback aborts the
  process, so that branch is unreachable); the `Process` class VERSION is trusted
  as-is (only v4 has been probed live, and a guard would risk the verified path
  more than it protects) and only the PID offset at `P` is pinned by that probe —
  `UniqueProcessKey` at offset 0 is ASSUMED from the MOF, with the same "wrong
  together" risk as the Create tail: `process_payload` encodes the same
  assumption, so a wrong offset 0 fails no test. The Create layout is assumed
  rather than probed (above).

## 2026-11-25 - Per-file I/O for the host's whole life, and what the graphs hold beyond files

- Asked: per-file counts accumulated only while the I/O page was open (the
  trace idled out with it); they should cover TaskMan's runtime or, better, the
  process's whole life — without noteworthy overhead — and the page should say
  how much of the graphs' I/O went to files.
- Cost measured first, in CPU cycles of the involved threads (the user has
  background load; wall time and `GetThreadTimes` were too noisy): ~900
  consumer cycles per record, 0.2% of one core idle (~8.6k records/s), ~27k
  consumer cycles per file in a create/write/read/delete storm, no measurable
  change in the storm's own thread (untraced runs vary ±4%).
- Change: the service starts the trace at readiness and never idle-stops it;
  an elevated GUI without the service starts its own at start-up. 60 s
  maintenance (restart + prune). `EVENT_TRACE_FLAG_PROCESS` added; `Process/End`
  (opcode 2, v4, pid at offset `P`, probed live) drops a process's state.
  Coverage: creation after session start = whole life; otherwise counters
  snapshotted before the session start give `counter_window_*` (protocol v13).
  LRU eviction of closed paths at the budgets. Objects named for several
  processes (inherited handles) — found when a live test's child wrote to its
  inherited stdout file and the bytes stayed unnamed.
- Live elevated: a child started under the trace reports
  `traced_since_process_start`, its file row (19/19 B) and a counter window of
  38 B written (19 to the file, 19 to `NUL`).

## 2026-11-25 - The per-file trace, measured: wrong flag, wrong opcodes, now by completion

- Reported as "per process per file read/write attribution sucks and is broken with
  'a trace is running but has not delivered a file event yet'". Three attempts had
  guessed at the subscription; this time an elevated scratch probe started each
  candidate session, did its own file I/O and histogrammed what arrived.
- Findings (build 26300): `EVENT_TRACE_FLAG_FILE_IO` alone and SystemIo
  `SYSTEM_IO_KW_FILE` deliver only `OpEnd` (opcode 76, ~22k per 4 s, not one
  request). `EVENT_TRACE_FLAG_FILE_IO_INIT` delivers Create 64 / Cleanup 65 /
  Close 66 / Read 67 / Write 68 (+69..86) as `FileIoGuid` v3 — on a PRIVATE system
  logger as well as on the NT Kernel Logger. The decoder had filtered on 12..16
  (the manifest event ids), so it discarded every request anyway: two independent
  bugs, each sufficient for "undelivered".
- `DISK_FILE_IO` rundown (opcode 36) arrives only at session stop, so it cannot
  name handles opened before the session. The system handle table can:
  `SystemExtendedHandleInformation`'s object address equals the record's
  `FileObject` (verified on a pre-opened handle).
- Request records double-count: a cached write the filter manager refuses on the
  fast path logs a request with `IoFlags` 0 whose `OpEnd` has status `0xC01C0004`
  (`STATUS_FLT_DISALLOW_FAST_IO`), then the IRP retry (`IoFlags` 0x60a00) on the
  SAME `Irp`. `FlushFileBuffers` adds paging writes (`IoFlags` 0x60043) under the
  writer's pid. Counting completions (`OpEnd.ExtraInfo`, success status only) and
  skipping `IRP_PAGING_IO` gives exact numbers.
- Change: `LoggerKind::SystemFile`/`KernelFile` flags `FILE_IO_INIT | FILE_IO`,
  private session first; `file_etw` rewritten around pending-by-`Irp` requests,
  unresolved-by-object bytes and handle-table naming
  (`process_file_io::name_file_objects`, double table read to verify the
  duplicate); `Measured` once any completed transfer is decoded (an idle process
  is a measured zero; rows the trace knows read "0 B"); `--selfcheck` waits for its
  own bytes. Live elevated `the_file_trace_measures_exact_bytes_per_file`:
  early file (4096, 24576), late file (131072, 131072), unnamed 0.
- First user check of the installed build said "does not seem to be working":
  greencurve-service showed "0 B" on every row with read spikes on its graph. A
  targeted probe showed the trace attributed correctly — the process opens
  `config.ini`, reads 96167 bytes and closes it every ~3 s — but
  `attach_file_io` folded measured files without an open row into the unnamed
  remainder. Such files are now rows of their own with no open handle
  ("(closed)" on the page). Also seen: `Irp` values are reused across processes
  within milliseconds (sequential reuse; matching by `Irp` stays correct because
  every request on an `Irp` retires the previous one), and without
  `SeDebugPrivilege` the handle table reports every object address as 0.
- Second check: "greencurve writes its debug log every few seconds, not shown".
  The raw stream and the production trace agreed over the same 40 s: zero write
  requests by the process. Its `Win32_Process` counters showed 5 writes / 98 KB
  in 15 s — IPC to its GUI (pipe/device writes are in `IO_COUNTERS` but not in
  the `FileIo` stream) — and the log file itself had not changed for minutes
  (last appends ~45 s–2 min apart). When it does append, the trace attributes
  it (104 B on the log row in one window). The page cannot yet say that the
  graph's writes went to non-file objects; that needs a counter baseline per
  traced process.
- Rejected: dedup of fast-I/O retries by (thread, object, offset, size) — the
  completion status says it directly. Not done: completed sizes for memory-mapped
  I/O, and a Linux per-file source (needs eBPF).

## 2026-11-25 - `--selfcheck` waits for the per-file trace instead of sampling once

- The `file_io` verdict was worthless by construction: the check sampled the
  accounting 4 ms after the session started (`undelivered`, `since_ms` 4), when no
  event could have arrived. The collector was right; the check was not.
- `crates/tm-app/src/selfcheck.rs` now starts the session, issues file I/O of its
  own — create, write, flush (`sync_all`), read back and delete a temporary file in
  `taskman_data_dir()` — and then polls the sample against a deadline
  (`FILE_IO_DELIVERY_BUDGET` 3 s, `FILE_IO_POLL_INTERVAL` 50 ms) until the state
  leaves `undelivered`. Only `undelivered` is retried: no source, an undecodable
  layout, a measurement and a refused request are answers on the first sample.
- New summary fields: `waited_ms` (the measured wait — tells a 4 ms sample from a
  real one), `decoded_bytes` (read plus write the trace decoded for the process,
  `null` unless measured, never a fabricated zero) and `own_io_error` (non-null when
  the check's own I/O failed, which makes a silent trace the check's fault).
- A deadline that expires still reports `undelivered`, with `waited_ms` at or past
  the budget; nothing is upgraded on the way out. Unelevated live run afterwards:
  `state` `unavailable`, `waited_ms` 0, `decoded_bytes` null — the expected answer.
- Unit tests: a later sample that delivers yields `measured` with `waited_ms` > 0; a
  trace that never delivers yields `undelivered` with `waited_ms` >= its 40 ms
  deadline; unchangeable answers are not waited on; the own I/O is verified and
  cleans up; an unusable data directory is reported, not swallowed.

## 2026-11-25 - The per-file trace, second attempt: the SystemIo FILE keyword

- A live elevated `--selfcheck` after `c9acb05` still printed
  `{"state":"undelivered","since_ms":…,"events_lost":0}`: the `TaskMan-File-*`
  session started as a system logger carrying `EVENT_TRACE_FLAG_FILE_IO`, ran, lost
  nothing, and delivered no `FileIo` record.
- The enable is now the documented SystemIo provider call
  (`EnableTraceEx2(SystemIoProviderGuid, SYSTEM_IO_KW_FILE)`, `file_etw::PROVIDERS`)
  on the same `LoggerKind::SystemFile` session, whose `EnableFlags` are now empty. The
  enable names the GROUP; each record still carries the `FileIo` class GUID in
  `ProviderId` — the split `disk_etw` already uses live for `DiskIo`.
- Not yet proven on live events; the next elevated `--selfcheck` decides. If it still
  says `undelivered` with the session running, `SYSTEM_IO_KW_FILENAME` is the
  remaining keyword to try. See `known-debt.md`.
- A GUID worth not confusing again: `{3d6fa8d4-fe05-11d0-9dda-00c04fd7ba7c}` is the
  classic `DiskIo` CLASS GUID, not `SystemIoProviderGuid`
  (`{3d5c43e3-0f1c-4202-b817-174c0070dc79}` in evntrace.h and in the `windows`
  crate). Enabling a class GUID as if it were the group is not a documented
  subscription.

## 2026-11-25 - D3D12 restore after the 10 s grace: re-open the adapter

- Reported as "the window still opens delayed with d3d12, especially after sitting
  minimized or in the tray longer". Past `HIDDEN_RESIDENCY_GRACE` `suspend()` drops the
  device, and the restore re-ran `enumerate_adapters`, which on D3D12 opens a device per
  adapter (WARP included). User logs: device 240–430 ms, pipelines ~36 ms.
- Fix: keep only the selected adapter across `suspend()` and re-open it
  (`RenderState::create_on_adapter`); full path on failure. Rejected: keeping the wgpu
  device or lengthening the grace (raises hidden VRAM), DXC (binary size for ~36 ms).
- Open: the hidden GPU-memory counters with a held adapter, and the re-open time, are to
  be confirmed by the user's manual run (`wgpu device re-created ... from the retained
  adapter`). Follow-up candidate: `RenderState.available_adapters` keeps every probe
  device (WARP, other GPUs) open while visible.

## 2026-11-25 - Why the D3D12 window arrived after the CPU one

- Reported as "with d3d12, our window appears later after start / unminimize vs cpu rendering".
  Two verified causes, both in the vendored fork, both on the critical path to the reveal.
- **Startup:** `init_run_state` created the hidden window, then paid `Painter::new` +
  `set_window` -> `RenderState::create` (adapter probe, D3D12 device, every pipeline) before the
  app creator ran, the first frame painted and `post_rendering` revealed. The CPU renderer has no
  such init, which is exactly the observed asymmetry.
- **Un-minimize:** the Windows minimize signal (`WindowEvent::Resized(0x0)`) forced a repaint that
  called `Painter::suspend()` — device, renderer, managed textures and surfaces all dropped. A
  restore replayed device creation, pipeline compilation and the atlas replay before the present
  gate could see a frame.
- Fix, in the fork: device and surface only from `set_window`; `Painter::present_clear` presents a
  cleared frame with no pipeline; eframe reveals on that frame; `Renderer` is created lazily inside
  the first paint, with `RenderState.renderer` a clone-shared `Arc<OnceLock<..>>` so the
  `CreationContext` copy still sees it; `Painter::pause()` frees only the surfaces and the
  size-dependent targets, and eframe pauses on the first hidden frame with `suspend()` deferred
  past a 10 s `HIDDEN_RESIDENCY_GRACE`.
- The primer does not replace the present gate. `NativeApp::finish_reveal` still owns the uncloak,
  so the change moves when the gate gets its first frame, not how many ticks it asks for. Both
  halves meet on Windows: the gate cannot retire its hold until a frame is presentable, which is
  why the pause/residency half is the one that reads as instant on a restore.
- `supports_subpixel_text()` was split out because the app decides ClearType in the creator, where
  no pipeline exists yet. It fails closed: device `DUAL_SOURCE_BLENDING` **and** the LCD shader
  validating (cached, no device input), and `Painter::ensure_renderer` logs once when a device that
  advertised the feature still produces no LCD pipeline. The pipeline fact remains
  `Renderer::has_subpixel_pipeline()`; do not treat the capability as a substitute.
- Diagnostics: `StartupTrace` gained `first_logic_enter`, `first_ui_left`, `first_frame_painted`,
  `startup_work_done`, `restored_window_painted`, and eframe logs the reveal latency once per
  reveal. The app-side half also moved the startup-impact store read and the log-file attach +
  `engine.start()` off the path to the first paint (`StartupTask`/`StartupStep`).

## 2026-11-25 - What the Linux sampling tick actually cost

- Reported as "after starting TaskMan on Linux, CPU usage stays elevated for at least several
  seconds, maybe racy". The suspicion was right about the cost and wrong about the shape: no
  single loop burned a core for seconds, and the one loop that really spun (the `fc-match`
  wait) only spans stdout-EOF-to-reap, i.e. microseconds. What the code did confirm is a tick
  that re-derived static facts and re-read the same files, on Linux only, where Windows reads
  one kernel snapshot.
- Removed per tick: a third `/proc/<pid>/stat` read purely for the priority (the sample loop's
  bytes now feed it, and the byte parser also survives a non-UTF-8 `comm` that used to blank
  the whole priority), three of four `/proc/meminfo` reads, the `/sys` walks for CPU topology
  and base frequency, the DRM adapter identity including the NVIDIA model probe, and every
  network adapter's `device`/`kind` description. Command lines are remembered per
  `(pid, start ticks)`; a failed read is not remembered.
- The largest single item is the current-frequency probe: `CpuRefreshKind::with_frequency()`
  is a `scaling_cur_freq` read per CPU, and on a host without `cpufreq` (VM, container)
  sysinfo falls back to re-reading the whole `/proc/cpuinfo` **per CPU** — its own source
  calls that "very slow". `LinuxCollector` now implements `SystemCollector::set_demand`, so
  that probe follows `CPU_SPEED` (Performance CPU card only), `/proc/diskstats` follows
  `DISK_RATE` with a `forget()` so the resumed window reads "—" instead of a rate across the
  gap, and GPU counters follow `any_gpu` while the adapters stay listed.
- Deliberate non-parity, recorded rather than hidden: Windows never gates its sysinfo
  frequency refresh (it gates only the PDH counter and uses sysinfo when that counter cannot
  be opened), so with the same `CPU_SPEED` off Windows still publishes a sysinfo number while
  Linux publishes "—". Linux has no measured counter to fall back on, so gating the reading
  is the only way to skip it.
- Also fixed on the way: the DRM identity cache was keyed only by a wall clock, so a reused
  `/sys/class/drm/cardN` could pair card A's cached name and VRAM total with card B's live
  counters; it is now revalidated each tick against the card listing and the `device` symlink,
  and a failed listing keeps the previous adapters instead of caching "no GPU".
- Icons: `find_in_theme` re-parsed `index.theme` and re-listed its size dirs per lookup, and
  the same PNG was decoded once per executable path. Theme layouts, name-to-file answers and
  decoded pixels are cached (64/1024/128, FIFO), and **only successes are cached** — the GUI
  retries a failed key on `FAILURE_RETRY_TTL`, so a remembered miss would silently cancel that
  recovery. The same rule applies to the `fc-match` path memo and to an empty theme layout
  (what a failed `read_dir` or a half-written `index.theme` looks like).
- `fc-match` waits now park (pidfd + `poll`, capped backoff elsewhere) under one absolute
  deadline; a `poll` that fails or reports `POLLNVAL` falls back to the sleep instead of
  re-polling at full speed.
- Coverage: the wiring is pinned where the Windows gate can see it — a new
  `engine::tests::demand_sent_to_a_running_engine_reaches_the_collector` (the mid-run
  `SetDemand` hop had no test at all, on any platform), plus `linux_telemetry`'s
  `cpu_count`/`card_identities_hold`/`providers`, which live in a platform-neutral module on
  purpose. What cannot be pinned here: the Linux-only call sites themselves. CI runs only on
  `windows-latest`, `tests/integration.rs` is `#![cfg(target_os = "windows")]`, and the cross
  check is `cargo check` without `--all-targets`, so a `#[cfg(target_os = "linux")]` test is
  never executed; see `known-debt.md`.
- Verification: `cargo check -p tm-platform --all-targets --target x86_64-unknown-linux-gnu`,
  `cargo test -p tm-core -p tm-platform` (Windows, includes every new pin) and
  `python build.py --check`.

## 2026-11-25 - The white window flash: a presentation gate

- Reported as "occasionally" brief white flashing when the window opens, "not always", on cold
  start, from the tray and from minimized-in-taskbar. Occasional is the fingerprint: DWM composes
  the window at the moment Windows considers it shown, and the app's first frame lands one beat
  later, so the flash depends on the race between them.
- Four separate holes, all needed for a total fix. (1) Cold start: eframe creates the window
  hidden and reveals it with a plain `set_visible(true)` after the first *painted* (not
  presented) frame — and `run_gui` had asked for `with_visible(!initially_hidden)`, i.e. visible.
  (2) Tray: `restore_window` cloaked only `if was_hidden`, so a tray restore of a *minimized*
  window went out with no cloak at all. (3) Taskbar: Windows performs the restore before the
  app's next `update()`, so any cloak set from the app was always one frame too late; and the
  surface may have been dropped while hidden. (4) winit registers its window class with
  `hbrBackground: 0`, so there was no background colour behind an unpainted client area at all.
- Fix: `crates/tm-platform/src/win/present_gate.rs`. The window is cloaked (`DWMWA_CLOAK`) inside
  eframe's creation callback, and a `SetWindowSubclass` WndProc re-cloaks before returning from
  `WM_SHOWWINDOW`, `SWP_SHOWWINDOW`, `SC_RESTORE`/`SC_MAXIMIZE` while `IsIconic`, and the
  `WM_SIZE` restore (backstop, keyed on a remembered `WM_SIZE(SIZE_MINIMIZED)`). `WM_ERASEBKGND`
  and the class brush are filled with the app background, so a worst case is app-coloured.
  `present_gate_release` is the only uncloak in the toolkit; `set_window_cloaked(.., false)` and
  `ensure_presentable` refuse while the gate holds. The app's `finish_reveal` arms the hold on
  `present_gate_take_transition()` and releases on the pass after a painted frame
  (`REVEAL_MIN_TICKS = 2`), bounded by 8 passes / 2 s, and owns `acknowledge_show` as before.
  `apply_title_bar` now runs at creation, so a dark-theme app never composes a light caption.
- Deliberate non-goals: a third-party uncloak (virtual-desktop switch, shell) carries no window
  message and is not treated as a transition; the cloak is cleared on release if DWM still reports
  the window cloaked. The class-background brush is class-wide (one winit class today) and is
  restored to what it replaced before it is deleted.
- Process: two parallel workers in separate worktrees (platform half, app half) against a fixed
  API contract, then one reviewer per half in fresh worktrees. The reviews found the
  `static Mutex<Gate>` holding a `!Send` `HBRUSH` (would not compile), a `WM_NCDESTROY` that
  removed the subclass before chaining (would have swallowed winit's destruction), a test that
  passed for the wrong reason, and a `force_foreground` on release that could re-show a window
  the app had just put back in the tray. The first compile then found a missing `SIZE_MINIMIZED`
  import. Gate: `python build.py --check`.
- Still open: the visual result cannot be verified headlessly, and which of `SC_RESTORE` vs only
  `WM_SIZE` a real taskbar click delivers is reasoned, not observed. `TASKMAN_*` diagnostics
  unchanged; the gate logs one `tracing::debug!` per transition.

## 2026-11-25 - Performance graphs stopped drawing through missing data

- Reported as "garbage elements" in the CPU graph grid on Windows and Linux: thin strokes in
  the series colour that belonged to no data run. Screenshot forensics on the report (4x4 tiles,
  334x100 px each) found a tile painting a straight segment from frac 0.447 at full height to
  frac 0.952 at 10 % with NO area fill anywhere under it, plus a detached baseline segment, while
  every other tile painted only the last ~17 % of its window with its fill. Missing fill plus a
  present stroke in one tile is the fingerprint: `fill_area_to_baseline` and `Shape::line` were
  fed the SAME point list, so only geometry that poisons one and not the other can do that.
- Root cause was two-fold and both halves were in the UI's data path, not in a renderer.
  `core_chart_impl` mapped a raw `&[f64]` straight into `Pos2`, and `f64::clamp` returns NaN for
  NaN, so a tick without per-core data became a NaN vertex; epaint has no gap support
  (`PathShape::line` keeps every point, `tessellate_path` neither filters NaN nor clips) and a
  poisoned path is not even culled (`Rect::extend_with` ignores NaN). Second, `x_on_axis` clamped
  its fraction to [-1,1], pinning out-of-window / backwards-clock samples onto the plot edge and
  joining them to live data — the long diagonal. `performance.rs` fed that path sentinel series:
  NaN for an unmeasured tick, a fabricated 0 B/s for an absent mount or adapter, and a grid sized
  from the newest snapshot's core count (so one blind tick flipped the page to the aggregate chart).
- Fix: one `ChartGeometry`/`XSource`/`kernel_runs` builder in `widgets/chart.rs` is now the only
  place a chart position is born. Non-finite and absent samples are gaps; a stamp that does not
  advance starts a new run; a sample more than one window older than the axis opening is dropped
  rather than pinned (post-resume history is exactly that case); the kernel band is indexed
  against the value series it overlays and skipped on a length mismatch; `y()` asserts
  finiteness locally. `performance.rs` states gaps as `Option<f64>`, derives the tile count from
  the newest per-core measurement, and shows "-" instead of a fabricated `0,0 %`.
- Gate: `render_snapshot.rs` gained a headless chart-geometry gate (windowless `Context`,
  tessellation, real widgets) that fails on the parent commit in both ways the artifact showed.
  It asserts every vertex finite and inside the tile's bounded overhang, one stroke per measured
  run with no edge wider than one sample interval, and no fill triangle across a gap.
- Loop: three worker branches (chart geometry, performance data, gate) each reviewed on its own
  branch, then the merged tree re-reviewed. The reviews found a failing kernel test (its shared
  rule had the CPU-window check at only one call site), a too-weak out-of-window assertion, a
  clippy trap, and — from the first compile — a `match` whose arms returned different types. The
  gate then turned up one genuinely wrong test expectation (the disk transfer series is not
  optional for a mount that is listed) and two clippy lints. All closed; `build.py --check` green.

## 2026-11-24 - Linux CPU rendering, per-process CPU accounting and icons

- Four fixes landed together, each written on its own branch off the v0.1.33 tree: the
  Linux CPU renderer's damage path, per-process CPU accounting, icon resolution, and the
  Processes/Details repaint caches. They sit under `## Unreleased` in `CHANGELOG.md`;
  nothing was released with them.
- Renderer: the softbuffer surface faked `age()` from a "presented once" bool, while
  Wayland's two-`wl_shm`-buffer ring hands back a buffer that is 0 or 2 frames old — so
  the 64×64 tracker repainted only the changed tiles into zeroed or two-frame-old memory
  (black boxes, stale glyphs, left-over regions). `FrameBuffer::age()` is now
  `softbuffer::Buffer::age()`, and a resize no longer paints incrementally into a
  reallocated segment. The atlas generation now bumps when a patch rewrites a LIVE glyph
  slot (epaint reuses slots on overflow) and still not when it fills empty space; the
  damage frame key gained `bezier_tolerance`, `epsilon` and the remaining pixel-affecting
  tessellation options; `Shape::Circle` hashes the atlas because a filled disc can be
  prerasterized into it; `tools/check-fork.ps1` now lints and tests `eframe` with the
  shipped software feature set.
- CPU: `linux/process_cpu.rs` measures each process over the same `/proc/stat` window the
  header uses, `CpuSample` gained `window_total_ticks`, and `ProcessEntry::cpu_pct` became
  `Option<f32>`, so an unattributable share is a dash instead of a fabricated 0 % (or a
  fabricated 100 % for every row when `/proc/stat` was unreadable). Users rollups fold
  measured rows only; an unmeasured cell sorts below a measured zero. Windows keeps its
  own accountant and now dashes the first tick / sub-120 ms window too.
- Icons: full transitive theme chain from the configured theme or the spec `default`
  theme, `ScaledDirectories=`/`@N` scale, `Size × Scale` ranking with a native-size
  tie-break, `$HOME/.icons` plus per-data-dir `pixmaps`, correct
  Exec/TryExec/wrapper/Flatpak `--command=` matching, a sorted `applications/` walk, and
  an icon cache that releases a stranded `queued` key, backs off a failed worker spawn
  for 30 s and checks one atomic before draining results.
- Review loop: every branch was sent back at least once. The renderer branch for a frame
  key that still missed `bezier_tolerance`/`epsilon`, a `Circle` arm that relied on the
  atlas being keyed elsewhere, and a gate comment that overclaimed what it compiled; the
  CPU branch for a `CellValues::default()` row that would have painted a measured-looking
  0 B, for the sort rule, and for explaining the dash outside the CPU cell; the icon
  branch for `ScaledDirectories`, the native-size tie-break and a `TryExec`-without-`Exec`
  entry; the repaint branch for a scroll request the cached selectable index could not
  resolve and a memo hit that still allocated.
- Do not re-litigate: **Wayland full-paints on purpose.** Tile skipping behind a ring
  needs a damage cache per buffer slot; a status flag on the surface cannot stand in for
  the buffer's identity, and conflating the two is exactly what the corruption was.
  **`TryExec` is only a fallback** because the spec means "is this program installed",
  not "another name for the app" — using it eagerly would relabel every
  `python3`/`java`/`flatpak` process with the first entry that mentions it.

## 2026-11-24 - Released v0.1.33; README covers the D3D12 VRR exclusion

- Released v0.1.33 (`851af4d`, tag `v0.1.33`): Windows x86_64/arm64 zip and setup installers, Linux x86_64/arm64 glibc tarballs (zigbuild), each with a `.sha256`. The published Windows GUI and the published Linux x86_64 binary (real backend under WSL) both pass `--selfcheck`, both setup payloads verify, and `sha256sum -c` passes against the downloaded assets. `--check --audit --all-targets` was green on the tagged commit; the tag stays on the documented version-bump commit.
- The bump commit also merged the two `### Improved` blocks that had accumulated under `## Unreleased` into one, so the 51 entries render as a single New/Improved/Fixed/Changed/Security sequence. Entry text is unchanged (bullet sets diff clean).
- README gained a "Variable refresh rate on Windows" section: with D3D12, exclude `taskman.exe` from VRR (new profile + "Gsync - Application State" = "Force Off" in NVIDIA Profile Inspector, or an added `taskman.exe` application profile with VRR off in the Radeon panel). CPU rendering needs none of it because it never creates a DXGI swapchain.
- `dist/` still had the v0.1.32 archives from the previous release next to the new ones; they are removed before upload so a stale file cannot be attached by a glob.

## 2026-11-24 - Hidden WGPU VRAM lifecycle and memory probe

- eframe now avoids creating a WGPU surface/device for hidden viewports. When no viewport is
  visible, app logic still ticks, but the frame's render-state clone, surfaces, renderer
  textures, swapchain and `RenderState`/device are released. A visible repaint recreates them.
- The suspended renderer retains CPU snapshots of managed full/partial texture updates and
  replays them after recreation. This preserves the font atlas and icon textures; the
  snapshots are removed on egui texture free and do not keep GPU resources alive.
- Explicit `Visible(false)` now suppresses eframe's first-frame reveal and is authoritative
  over a native window that still reports visible for a frame. Wayland's xdg-shell
  `SUSPENDED` configure state is surfaced through winit as the hidden/minimized signal; a
  suspended-bit change also bypasses a pending frame-callback redraw throttle.
- Visible WGPU allocation now selects `MemoryHints::MemoryUsage`, caps D3D12's non-sampler
  descriptor heap at 8,192, and shrinks vertex/index buffers after sustained low use.
- Added `tools/gpu-memory-probe.ps1` to measure one isolated child's per-LUID dedicated/shared
  GPU-process memory. It isolates config/data, sanitizes inherited renderer controls, proves
  Tray readiness, verifies a visible main window does not appear in hidden mode, and keeps
  ETW-producing pages out of unattended runs.
- Parent-side validation on the rebuilt D3D12 release measured the pre-fix installed binary
  at 272.02 MB dedicated + 28.68 MB shared while hidden with the taskbar overlay. The new
  release held 0 B dedicated + 0 B shared through five samples and six exact-child window
  checks; visible mode peaked at 55.83 MB dedicated + 30.13 MB shared. A same-process
  minimize/restore cycle dropped to 0/0 while iconic and returned to 55.83 MB dedicated with
  no missing-texture warnings or log errors. The full host+Linux gate passed.

## 2026-11-23 - Wayland classification final review corrections

- The Linux collector now has one classifier mapper that passes
  `DesktopEvidence::role_marker()` into `ClassifyInput`, so an authoritative
  Unknown cannot fall back to the legacy Unix userspace-name rule. A collector
  mapper regression covers synthetic-WSL `systemd`/`dbus-daemon` and a low-PID
  user `systemd` Background role.
- `ClassifyInput` gained a required public
  `ProcessPlatform::{Windows,Unix}` discriminator. Windows PID <= 4/core-image/
  critical/ownership rules no longer apply to Unix, and Unix kernel-thread/
  userspace-name rules no longer apply to Windows. Tests cover Windows
  `migration.exe`/`kworker.exe`, Unix container PIDs 1-4, Unix kernel threads,
  user systemd/dbus roles, and the legacy Windows display tree preserving a
  Background category for core-looking names.
- User `app.slice` units now need a recognized launcher shape (`app-*` or
  `snap.*.*.service`/`.scope`) for cgroup app identity. Generic valid units
  such as `sleep.service`/`run-u42.scope` remain Unknown with inherited display
  variables and only become Apps with a validated Flatpak/Snap/GIO/BAMF
  launcher identity plus the graphical gate. Whitespace-only display variables
  no longer satisfy that gate.
- Hybrid cgroups now fall back from a root `0::/` to a useful non-root
  `name=systemd` path while still preferring a useful unified path.
- Cache hits revalidate the current `/proc/<pid>/stat` generation, remove stale
  entries and reinspect on mismatch. Deterministic expiry jitter spreads refresh
  over 4.5-5.5 seconds around the five-second nominal TTL to avoid one
  synchronized sweep. Tests pin generation-mismatch reinspection, staggered
  expiration and the bounded same-generation exec residual; environment and
  cgroup membership are explicitly not treated as immutable.
- Under the task restriction, no Cargo/rustc/test/Python/build command was run.
  `cargo fmt --all`, static searches, `git diff --check` and the required
  pre/post-commit secret scans are the available checks. Linux live-procfs and
  target-specific tests remain unexecuted on this Windows host.

## 2026-11-23 - Native-Wayland classification review corrections

- Corrected `desktop_session` role parsing: canonical user-scope keys have
  exactly one leading slash; nested session app scopes are parsed before any
  session Background role; generic `user@UID.service/...` membership is weak
  and never guessed Background.
- A validated user app.slice is an App only with a complete capped
  environment containing non-empty `WAYLAND_DISPLAY`, `WAYLAND_SOCKET` or
  `DISPLAY`. Complete headless environments become Background; unavailable,
  partial, oversized or conflicting environments stay Unknown. Flatpak, Snap,
  GIO and BAMF hints obey the same graphical gate, require weak user-session
  evidence, and cannot override explicit Background/System roles.
- Synthetic WSL `/init.scope` and `/system.slice` evidence is no longer
  authoritative System: top-level system cgroups require `/run/systemd/system`
  plus PID 1 named `systemd`. Hybrid cgroup files prefer a meaningful unified
  `0::` path, fall back to useful compatibility `name=systemd` evidence, and
  fail closed when meaningful paths from different authorities disagree.
- Split hard kernel/PID-1/Windows core-name rules from Unix userspace
  infrastructure fallback. Positive Linux Background/App evidence can refine
  user `systemd`/`dbus-daemon`/`dbus-broker` names; explicit collector Unknown
  is not re-promoted by name. The Processes presentation no longer applies the
  unconditional core-name category override and preserves authoritative
  Background/Unknown/native-family descendants during App descent.
- Added a serialized/defaulted `ProcessEntry::desktop_role` marker, a
  collector-owned five-second cache keyed by PID plus validated start ticks,
  immediate generation refresh, per-tick dead-PID pruning, cached session IDs,
  and windowed App-root preference. One final post-evidence identity check
  remains; the redundant pre-read check inside `inspect` was removed.
- Added pure regressions for synthetic/real systemd init.scope, hybrid
  cgroups, headless/GUI app.slice, nested sessions, generic user-manager
  membership, user systemd/dbus refinement, mixed XWayland explicit
  Background/Unknown children, authoritative Background versus environment
  hints, cache TTL/generation/pruning, serialization defaults and App-root
  preference. Under the task restriction, Cargo/rustc/tests/build were not run;
  only formatting, static checks and secret scans were available.
- Residual: App/Background remains launcher evidence, not compositor focus;
  cgroup movement may trail by the five-second cache TTL, and a no-window
  native family still uses deterministic creation/PID root selection.

## 2026-11-23 - Linux native-Wayland process classification (static implementation)

- Initial implementation of `linux/desktop_session.rs`, `DesktopRoleEvidence`,
  `ProcessEntry::app_group/app_root` and mixed XWayland/native presentation.
  Its initial app.slice-without-graphical-evidence, broad user-manager
  Background, synthetic WSL System and environment-hint precedence rules were
  superseded by the review-correction entry above; use that entry as the
  behavioral record.
- This first pass was source-reviewed and statically checked but not compiled
  or tested on the implementing host.

## 2026-11-23 - GPU LCD correction pass

- Independent review found no P0. Reviewed tip `edb9b8fc` was integrated from base
  `218e6a0b` as one cherry-pick, then corrected in a separate commit.
- Replaced the ambiguous alpha-min LCD encoding with an explicit zero-alpha tag:
  non-empty coverage is `(cov_r,cov_g,cov_b,0)` regardless of neutrality, tint or full
  coverage; `(0,0,0,0)` remains zero; premultiplied color glyphs retain non-zero alpha.
  Software direct blits now choose LCD vs ordinary blend per texel, transformed text and
  GPU fallback recover mean coverage from RGB, and regressions cover neutral contrast,
  tinted/full/zero and mixed-atlas color/grayscale texels.
- Windows now tracks a window placement/monitor/DPI key and refreshes DirectWrite policy
  on same-sized moves or topology changes without recreating the renderer. All intersecting
  monitors must agree; any failed/malformed query or conflict fails closed for that window,
  including one monitor. All agreement preserves LCD. Linux remains explicitly
  process-wide.
- Hardened WGPU: the uniform `Locals` struct is padded to 32 bytes; normal `egui-wgpu`
  tests parse/validate both LCD fragment paths with Naga; backend shader/pipeline creation
  runs in a 250 ms-bounded validation error scope and drops only `lcd_pipeline` on failure.
  All-`WHITE_UV` geometry stays ordinary, and atlas state short-circuits redundant partial
  rescans. Hardware `egui_kittest` tests are ignored/manual and require an opt-in plus a
  D3D12/Vulkan dual-source adapter; no missing-adapter test can pass as a skip.
- Unified Linux system-font lookup with the trusted absolute `fc-match` resolver. Both
  queries use one 750 ms absolute deadline, a 64 KiB stdout cap, kill/reap on timeout or
  overflow, and canonical executable/parent-directory policy; the user's fontconfig
  environment is inherited. Parser/path/limit/timeout tests use synthetic commands, not
  the live desktop configuration.
- The correction pass was forbidden from compiling, running tests, building or
  running Python. Follow-up parent-side validation then ran the Naga/unit suite and the
  manual D3D12/Vulkan hardware suite successfully; the final gate remains the release
  certification step.

## 2026-11-23 - GPU LCD text and Linux fontconfig audit

- Added an `egui-wgpu` dual-source font-atlas pipeline. Device creation requests
  `DUAL_SOURCE_BLENDING` only from the selected adapter's feature intersection; the
  renderer creates the LCD pipeline only if the resulting device has the feature. The
  pipeline is selected only for `TextureId::default()` while the active mode is non-off and
  the managed atlas contains LCD texels.
- Changed the epaint LCD atlas tag to alpha zero on every non-empty LCD texel. This makes
  neutral, tinted and full coverage identifiable while premultiplied color glyphs retain
  their ordinary alpha. Full atlas resets recompute the renderer state; partial additions
  retain it or turn it on.
- Added RGB/BGR order and text contrast to the padded 32-byte WGPU uniform path. The shader
  applies the contrast curve and falls back to mean-coverage grayscale when derivatives or
  texel-center checks show rotated, scaled or non-pixel-aligned glyphs. Fixed-function
  destination gamma is not claimed and is documented as a GPU limitation.
- Wired `tm-app` capability after window/device creation: software is capable, WGPU is
  capable only when its LCD pipeline exists, and Glow/unsupported WGPU fail closed.
- Replaced Linux's `PATH`-based fontconfig probe with a cached query through trusted
  absolute root-owned `fc-match` locations, still inheriting the user's environment.
  Parsing now rejects `antialias: False` and unknown/vertical/none/malformed `rgba`, and
  maps `lcdfilter` to FreeType default/light/legacy-classic/none.
- Added pure regression coverage for feature detection/request, atlas state transitions,
  pipeline selection, transform fallback, alpha tag, RGB/BGR/contrast fields and
  fontconfig parsing/trust policy. The manual headless `egui_kittest` WGPU suite ran
  successfully on D3D12 and Vulkan; the normal `egui-wgpu` suite validates both LCD WGSL
  entry points with Naga and covers the padded uniform layout.

## 2026-11-23 - Final Linux parity review corrections

- Removed two integration blockers: the duplicate `command_line` module and
  duplicate `StartWithSystem` i18n key.
- Wheel repainting now has one end-to-end cadence: egui wheel-only input and
  smoothing use a minimum-delay repaint request, expired trailing tokens
  recover, zero-delta Start/End/Cancel phases schedule delivery, and a
  Start+Move+End batch preserves its scroll distance. Mixed modified wheel
  events now separate scroll and zoom instead of applying the last modifier
  to the whole batch.
- Linux activation acknowledgement now requires a post-request UI pass plus
  observed `minimized=false` and `focused=true`. X11/Wayland is detected from
  the actual raw window handle; unsupported or unconfirmed focus rejects the
  handoff before the waiting launch's deadline so it opens independently
  rather than receiving a false success.
- Windows unavailable GPU memory is now represented by per-field availability
  flags, and engine history turns an unavailable PDH tick into a chart gap.
  Windows window classification also keeps absence Unknown when `EnumWindows`
  did not complete.
- Linux `loginctl` has one bounded deadline across list/property probes and a
  cooldown instead of a permanent disable latch. Services now require a
  trusted root-owned systemctl path, and session/service/startup query errors
  remain visible instead of becoming empty successful tables.
- X11 attribute errors downgrade coverage, IPv6 selection honors tentative,
  DAD-failed, optimistic, temporary and deprecated flags, and network
  inspection checks namespace stability even when the initial socket set is
  empty. File-I/O empty/filter states and retention-cap completeness now follow
  the handle-list evidence rather than per-file counter availability.
- Autostart first-write publication is atomic/no-replace and the autostart
  directory is owner/mode validated; failed first writes leave no placeholder.
  Settings elevation is tri-state, so a failed Windows token query renders
  Unknown instead of claiming unelevated.
- The final dependency audit upgraded `url` from 2.5.8 to 2.5.9 for
  RUSTSEC-2026-0592; the remaining audit output is limited to allowed
  unmaintained/yanked/unsound warnings.
- No compile, test, formatter gate or release build was run in the review
  passes. Subsequent gate runs and their remaining corrections are recorded by
  the final commit history.

## 2026-11-23 - Platform-aware GUI capabilities

- Expanded `tm-platform` `Capabilities` for native Services/account surfaces,
  elevated Run, start-with-system, elevation status, elevated relaunch, and
  always-start-elevated policy. `end_process_tree` remains the single existing
  process-tree capability used by both process tables.
- Settings now gates start-with-system and the coherent elevation block on
  those capabilities instead of a broad Windows `cfg`. Reset calls the
  dedicated `clear_self_autostart` action when the backend advertises
  start-with-system; the default implementation delegates to the same owned
  registration path as the toggle. Windows-only taskbar monitor, core service,
  and Task Manager replacement sections remain `cfg(target_os = "windows")`.
- Services and Users use capability-backed native shell actions. Linux marks
  those surfaces unavailable, so `services.msc` and `ms-settings:otherusers`
  are not offered there.
- Linux Run now uses shared shell-free argv tokenization and spawns the parsed
  program directly. Its elevated Run capability is false and the backend
  rejects elevated calls before spawning; macOS likewise marks elevated Run
  unavailable and rejects it. Windows retains its ShellExecute/runas paths.
- Added pure parser, capability, Settings visibility, and Run-dialog focus-order
  tests. The task explicitly prohibited compiling or running tests, so the
  test gate is unrun; verification is static source and Git review only.

## 2026-11-23 - Linux single-instance activation and XDG autostart

- Added `linux/activation.rs`: an owner-only runtime directory plus advisory
  lock owns a mode-0600 Unix socket; accepted peers are checked with
  `SO_PEERCRED`; activation messages and acknowledgements use a fixed,
  nonce-bound protocol; stale sockets are removed only after a refused
  connect; PID records are diagnostics only, never authority. A secondary
  waits within a 3 s deadline and otherwise starts independently.
- The primary listener is event-driven through `poll` plus an eventfd. Its
  activation inbox wakes egui, applies show/unminimize/focus/attention on the
  UI thread, and acknowledges after queuing those commands. Allocation and
  engine construction still happen only for the process that will display a
  window; a handed-off secondary exits before settings or renderer work.
- Added `linux/autostart.rs` and capability-driven Linux Settings exposure.
  The marked `$XDG_CONFIG_HOME/autostart/io.github.aufkrawall.Taskman.desktop`
  entry is idempotent, hard-link/symlink/owner checked, rewritten only when
  TaskMan-owned, and removed only when its marker still matches. `Exec` paths
  use Exec-layer quoting followed by key-file escaping, with `%` doubled.
  Hidden startup is omitted because Linux has no tray in this backend.
- Static coverage added for private runtime-directory ownership/mode,
  fallback creation, exact message parsing, stale live/refused sockets,
  advisory-lock release, PID-reuse rejection, desktop-entry quoting,
  idempotence, and foreign-file refusal. The task explicitly prohibited
  compiling or running tests, so the gate is unrun; static diff/Git checks
  and the documented secret-scan fallback are the only verification.
- No X11 display-string parsing was added: activation is display-server
  neutral, with focus handed to winit/egui only after the request crosses the
  Unix-socket boundary.

## 2026-11-23 - Linux file-I/O honesty and process-tree parity

- Split Linux procfs action handling into `linux/process_io.rs` and
  `linux/process_tree.rs`; `linux/mod.rs` keeps only module selection plus the
  existing shared signal and identity helpers.
- Removed fabricated per-file bytes from `/proc/<pid>/fdinfo` offsets. Linux
  rows keep read/write byte and operation counts `None`; `/proc/<pid>/io`
  supplies only the explicit process-wide counter fields while per-file
  accounting remains `Unavailable`. The handle walk is start-tick-bracketed,
  regular-file-only, uses the fd link for deleted-file size, and marks the
  handle snapshot incomplete when facts cannot be read.
- Linux `End process tree` now enumerates descendants from `/proc` PPID links
  plus start ticks, rejects recycled-parent links, signals child-first with
  `SIGTERM` through the existing pidfd/identity-checked helper, ignores
  descendants that exit mid-action, and never escalates to `SIGKILL`.
- Added static unit coverage for procfs I/O parsing, grouped handle shaping,
  deleted/non-regular descriptor handling, `/proc/<pid>/stat` parsing,
  descendant discovery, recycled PPIDs, and child-first order. The task
  explicitly prohibited compiling or running tests, so the gate is unrun;
  static diff/secret checks only.

## 2026-11-23 - Linux telemetry/session parity (static implementation)

- Linux CPU utilization and kernel share now come from `/proc/stat` jiffy
  deltas, not `sysinfo::Cpu::cpu_usage`; first samples and CPU-set changes are
  unavailable, and per-core values use the same window.
- Linux network metadata now adds preferred IPv4/IPv6 addresses and a sysfs
  driver/PCI/USB description. Wi-Fi SSID and signal stay unknown because no
  reliable, non-fragile source was added.
- Every `/sys/class/drm/cardN` adapter is reported with available PCI identity,
  driver name/version, VRAM/GTT and hwmon temperature. `gpu_busy_percent` is
  adapter-wide, so it fills `GpuInfo::util_pct` and never fabricates engine
  rows; `GpuInfo::util_pct_available` keeps missing utilization out of the 0 %
  rendering path.
- `loginctl` session enumeration is enabled only when systemd and the command
  are present. Process-to-session mapping uses exact `session-N.scope` cgroup
  membership; username fallback in the Users tab now requires one unambiguous
  session. Session logoff/disconnect remains disabled.
- Parser/delta and mapping tests were added, but this task's explicit no-build
  constraint meant they, the format gate and the release build were not run.

## 2026-11-23 - Linux privileged actions and shell integration (review-corrected)

- Linux service start/stop/restart keep the direct-first path and escalate only
  after a real permission/authentication failure. Polkit now runs a trusted
  `systemctl` executable, never the portable user-writable TaskMan image.
- Privileged per-process mutations and elevated GUI relaunch fail closed in a
  portable install because there is no protected helper image; direct
  same-user actions still use pidfd/start-tick identity checks. The earlier
  same-executable helper remains a root-only diagnostic path but is no longer
  invoked through `pkexec`.
- Linux Run remains shell-free with argv tokenization, process-group launch,
  asynchronous reaping, and a non-launching probe. `xdg-open` remains the
  non-shell file/location/link path.

## 2026-11-22 - Third-party review fixes (icons, identity, restore, diagnostics)

- Fixed a release-abort in Linux icon decoding: 16-bit theme PNGs now decode
  through `normalize_to_color8`, the decoder allocation is bounded, and the GUI
  validates the RGBA length before upload. XDG indexing now tracks depth per
  directory, skips shared interpreters (`python3`/`java`/`wine`/`flatpak`), and
  downscaling is alpha-weighted so transparent borders do not darken icons.
- Startup impact resets the previous baseline when the current creation
  identity is unknown; a recycled PID could otherwise subtract the old
  process's counters and then double-charge the new one.
- Start-in-tray always asserts `Visible(false)` while the tray is starting; the
  previous wait arm sent no command and eframe's first-frame reveal showed the
  window. Capture loss now sends `CursorLeft` before the synthetic releases, so
  an interrupted press cannot register as a click.
- `ensure_window_on_screen` enumerates monitors and moves a window in a
  non-rectangular layout hole onto the nearest work area; genuinely spanning
  windows keep their size. Restore re-fits after unminimize, and a failed
  reveal re-present uses the 50 ms backoff instead of an immediate redraw.
- Broker protocol v12 (`expected_start_epoch_s` is 100-ns ticks); module ETW
  accepts the mixed-precision token. The sampler's creation-time lookup refuses
  a stale kernel table.
- Details file actions and Linux group selection use `row_icon_key` /
  `creation_identity`. `--mock` uses in-memory app history and startup impact.
  Stored renderer choices are no longer rewritten.
- New tests cover 16-bit PNGs, XDG depth/wrappers, alpha downscaling, the
  startup-impact unknown identity, slow-tray visibility, monitor holes, the
  per-frame icon upload budget, and the fork-gate PowerShell failure.
  Gates: `python build.py --check` green (fmt, clippy `-D warnings`, workspace
  tests, vendored fork gate, Windows setup, Linux glibc cross-build), plus
  `cargo +stable clippy --workspace --all-targets --all-features` green.
- Still open (documented in `known-debt.md`): macOS icon source,
  restart-scoped icon/theme cache, restore-ack paint signal, startup
  derived/item lock pairing, directory-fsync/ACL durability, and persistent
  topmost games.

## 2026-11-21 - Released v0.1.32; fixed the CI-only ziglang path test

- Released v0.1.32 (`ff92443`, tag `v0.1.32`): Windows x86_64/arm64 zip and setup installers, Linux x86_64/arm64 glibc tarballs (zigbuild), each with a `.sha256`. The published Windows GUI (mock) and Linux x86_64 binary (glibc, real backend under WSL) both pass `--selfcheck`; the tag stays on the documented version-bump commit, and CI is green on `main` afterwards.
- CI had been red since `1fc00ed`: `tools/tests/test_build_linux.py::test_find_zig_uses_ziglang_package_when_not_on_path` compared `find_zig()`'s **resolved** package origin against the unresolved `tempfile` path. The hosted runner exposes `%TEMP%` through its 8.3 short name (`C:/Users/RUNNER~1/...`), so the two spellings never matched and `build.py --check` failed before any Rust build. Fixed by comparing `.resolve()` on both sides (`60f9bcb`). Reproduce locally by pointing `TMP`/`TEMP` at a junction: the old assertion fails, the canonical comparison passes.

## 2026-11-21 - Explicit desktop renderer choices and review fixes

- Packaged desktop builds default to native CPU rendering. Windows Settings offers D3D12 and Linux offers Vulkan. WGPU requires a surface-compatible hardware adapter. A failed GPU preference falls back to the native CPU renderer.
- Unix collectors corroborate process creation across sysinfo’s refresh. macOS also reads the native image for actionable rows because sysinfo’s cache only distinguishes starts at whole-second precision. Linux keeps boot-relative start ticks separate from the wall-clock timestamp.
- Startup uses its background-derived icon targets and preserves Linux executable basenames. Linux icon lookup checks the X11 XSettings owner before GTK fallback files. The icon cache bounds failed lookups independently and preserves concurrent worker results during upload.

## 2026-11-21 - App History showed Explorer folder icons: the shell answers a blank path with the CURRENT DIRECTORY

- Follow-up report after the OS-default-icon fix: on App history, the rows with `0:00:00` CPU time showed a yellow folder instead of an app icon (`clang-22.exe`, `cmd.exe`, `code-tunnel.exe`, …).
- Root cause found in the user's real `app-history.json` (read-only): 56 of 523 `icon_paths` values were the empty string. Blank "paths" reached `SHGetFileInfoW`, and the shell answers an empty name with the icon of the **current directory** — measured with the scratch probe: `extract_icon_rgba("")` and `extract_icon_rgba(".")` → 32x32 `mean=#fcd15f`, i.e. the folder glyph (a bare `C:\Windows` gives the same). `entry_key` already guarded blank paths for the *key*, but the icon store did not, so a process observed with `exe_path = Some("")` persisted `""`. (The Windows sampler can yield that: `SysInfo::Process::exe()` returns an empty path for processes it cannot query.)
- Fix, one rule at every layer — blank is not a path, a bare name is not a file: `win::icons::extract_icon_rgba` refuses inputs without a separator before it touches the shell; `tm-app::icon_cache::usable_icon_path` (used by `row_icon_key` and `icon_or_default`) keeps such strings from becoming a cache key, so the row paints the platform default application icon; `tm-core::app_history` never stores a blank icon path and drops blanks when loading an existing file (self-heals the junk); the App History page resolves the icon through the new `resolve_row_icon_path`, which treats a stored blank/bare value as "unknown" and still falls back to the live snapshot's process by name; and the Windows sampler no longer puts an empty path into `ProcessEntry::exe_path` at all (both the sysinfo/SCM source and the kernel fallback are filtered).
- Verified headlessly: the shell answer for `""`/`.`/a directory is the same folder icon (probe, removed), `extract_icon_rgba("")` is now `None` while a real image still resolves, and the new tests pin the store (`blank_icon_paths_are_never_stored_or_kept`), the cache (`blank_and_bare_icon_paths_are_not_asked_for`) and the page fallback (`blank_stored_icon_paths_fall_back_to_the_live_snapshot`).
- Not changed on purpose: name-keyed App History rows for apps first seen without an image path stay as their own rows (identity is the exe path), which is why an app can appear twice; merging those identities is a separate design decision.

## 2026-11-21 - The blue row icons were our own placeholder: paint the OS default application icon instead

- User report (screenshot, German UI): some rows show the Windows "no icon" window glyph (`lsass.exe`, `winlogon.exe`), others a blue rounded square (`Memory Compression`, `System Interrupts`, `smss.exe`). Asked for the OS icon theme on every page. The blue square was `icons::draw_app_window` painted with `pal.accent` (0x4c,0xc2,0xff) — our glyph, not an OS icon, and the earlier `bd57d86` "icon theme adherence" commit never touched it.
- Diagnosed headlessly with a scratch probe against `tm_platform::win::icons::extract_icon_rgba` (no GUI): `lsass.exe`/`winlogon.exe`/`smss.exe` (full path)/`ntoskrnl.exe` all resolve to the SAME shell answer — the generic application icon (light gray window, blue title bar) — while `memcompression`, `System Interrupts`, `Secure System` and any bare name return `None`, and `Registry` returned regedit.exe's colorful icon because `bd57d86` fabricated that mapping. So: real icons where the sampler knows a path, our accent glyph everywhere else.
- Fix, layer by layer: `PlatformActions::default_app_icon_rgba` (new, default `None`) — Windows answers the shell's generic `.exe` icon via `SHGetFileInfoW(SHGFI_ICON | SHGFI_USEFILEATTRIBUTES)` on a synthetic path (no file needed), Linux answers the theme's `application-x-executable` → `application-default-icon` → `image-missing`. `IconCache::icon_or_default(path: Option<&str>)` is now the only icon entry point: the row's own icon, else the platform default when the row has no path or the OS has none for that image, else nothing while extraction is in flight. `tablekit::icon_cell` lost its tint parameter and `icons::draw_app_window` is deleted — the UI no longer draws icons, period.
- Dropped the fabricated mappings (`row_icon_key(exe_path)` only): a bare process name is not a file. This also fixes a `bd57d86` regression where `icon_path` doubling as the pseudo key enabled "Open file location"/"Properties" for rows whose path was the string `System`/`MemCompression`.
- Two Windows shell defects found while testing: `SHGetFileInfoW` icon extraction returns no icon when two threads ask concurrently (reproducible with the icon tests in parallel, gone once serialized) and the calling thread needs a COM apartment. Both now handled inside `win/icons.rs` (process-wide `extract_lock`, per-thread `CoInitializeEx`), which also hardens the single GUI worker against the intermittent "this row lost its icon" case.
- Tests: `default_app_icon_extracts`, `icon_less_image_matches_the_default_app_icon` (byte-identical to the extracted `lsass.exe` icon — pins that path-less rows and icon-less images show the same OS glyph), `default_app_icon_is_the_themes_executable_icon` + `..._is_none_when_the_theme_has_none` (XDG), and `row_without_an_icon_paints_the_platform_default` / `row_without_a_path_still_gets_an_icon` / `no_platform_default_means_no_texture` (cache). Visual confirmation is the user's to give; nothing here is verifiable headlessly beyond the shell/theme answers.
- Supersedes the pseudo-name mapping and the "keeps the placeholder" claims in the earlier 2026-11-21 icon entry below.

## 2026-11-21 - OS icon-theme adherence on all pages (Windows shell icons + Linux XDG), icon-cache LRU fix

- User report: process rows randomly showed the blue placeholder instead of the real app icon; on Linux every row was placeholder (no `process_icon_rgba` impl).
- Verified with a scratch probe (since removed) that on Windows the sampler DOES give system processes a DOS exe path (kernel class 88) and `SHGetFileInfoW` extraction succeeds for `lsass.exe` etc.; real remaining defects were in the cache/UI layer, plus total absence on Linux.
- `crates/tm-app/src/icon_cache.rs`: eviction past the 512 cap was HashMap-order (random) — now true LRU via a `last_used` tick bumped on every hit (test `eviction_is_lru_not_random`); `drain_results` now requests a repaint whenever it uploaded anything (previously only when a backlog remained, so the final batch waited for an unrelated repaint); a dead worker channel resets `worker_started` so the next `get` respawns it. Added `row_icon_key(exe_path, name)`: exe path when known, else the bare name for kernel pseudo-processes only.
- `crates/tm-platform/src/win/icons.rs`: bare pseudo names map to real OS images — `System`/`[System Process]` → `%SystemRoot%\System32\ntoskrnl.exe`, `Registry` → `%SystemRoot%\regedit.exe`; `MemCompression`/`Secure System` have no image file and keep the placeholder. Tests pin the mapping + extraction.
- `crates/tm-platform/src/xdg_icons.rs` (new, platform-neutral so tests run on Windows): XDG icon-theme lookup — desktop-file index (Exec basename / desktop stem → `Icon=`), theme chain (GTK settings theme → `Inherits` → hicolor) over `$XDG_DATA_HOME/icons` + `$XDG_DATA_DIRS/icons`, pixmaps last, size closest to 32 preferred, PNG-only decode with box downscale to ≤64 px. Wired into `LinuxActions::process_icon_rgba`; `png 0.18` added to tm-platform deps (already in the lockfile via tm-app). 10 unit tests.
- Tabs: processes/details/users/app_history rows now build the icon key via `row_icon_key`; startup tab icon uses `resolve_startup_target` (expands `%VAR%`, resolves `.lnk` on Windows) instead of the raw first token.
- Services page intentionally keeps the gear glyph (matches native TM, which shows no app icons there; service hosts would all be svchost).

## 2026-11-21 - GUI-capable Linux glibc cross-build via `ziglang`, `build.py` hardening, and static-musl startup hint

- Provisioned `ziglang` (`0.17.1`, `zig.exe` in user site-packages) on the build host so `cargo-zigbuild` has an out-of-the-box `zig` compiler without requiring manual `PATH` edits.
- Hardened `build.py`: added `find_cargo_tool`, `find_zig` (`ZIG`, `PATH`, Python `ziglang` package, and Windows `WinGet`/`Scoop`/`Chocolatey`/Python fallback paths), `ZIG`/`PATH` env propagation into `cargo zigbuild` (keeping the `.2.17` glibc floor), `clean_stale_linux_artifacts` (removes opposite-flavor `linux-x86_64` archives and `.sha256` from `dist/`), and `find_powershell` (probes `pwsh`/`powershell` cleanly so inaccessible WindowsApps `pwsh.EXE` stubs fall back to `powershell` in `check_fork()`).
- Added unit tests in `tools/tests/test_build_linux.py` covering `find_zig()`, `linux_cross_command()`, `clean_stale_linux_artifacts()`, and `find_powershell()`.
- Updated `crates/tm-app/src/main.rs::format_renderer_startup_error` (+ unit test) to append an actionable static-musl hint whenever startup fails with `"Dynamic loading not supported"`.

## 2026-11-21 - Renderer fallback, `EventLoop can't be recreated` masking, and startup error clarity

- Investigated user report on `taskman-v0.1.31-linux-x86_64-musl.tar.gz` (Linux Mint 22.3 XFCE) failing with `taskman: no usable GPU renderer found: Some("winit EventLoopError: EventLoop can't be recreated")` and later starting normally:
  1. Static musl builds lack `dlopen` (`build.py` falls back to `x86_64-unknown-linux-musl` when `cross` and `zig` are absent; `zig` was not installed on the build host); under X11 (`x11-dl`) or any failed `platform_impl::EventLoop::new()` (e.g. stale `WAYLAND_DISPLAY` / X11 display/auth failure), `winit::EventLoopBuilder::build()` had already swapped `EVENT_LOOP_CREATED = true` before calling `platform_impl::EventLoop::new()`.
  2. `crates/tm-app/src/main.rs` treated that `WinitEventLoop` error as a per-renderer failure, looped into `Wgpu` and `Glow`, hit `EventLoopError::RecreationAttempt` on the poisoned flag, overwrote `last_err`, and printed the stale `"taskman: no usable GPU renderer found: Some(...)"` message.
  3. Additionally, `main.rs` filtered `preferred_renderers` down to a single `"software"` / `"glow"` entry for `RenderMode::Software` and `RenderMode::Compatibility`, making `select_software_adapter` unreachable in `Software` mode, removing fallback on OpenGL failure, and leaving single-feature builds (`--features glow`) empty under `Software` mode.
- Fixes:
  - `vendor/winit/src/event_loop.rs`: `EventLoopBuilder::build()` now resets `EVENT_LOOP_CREATED` to `false` when `platform_impl::EventLoop::new()` returns `Err`.
  - `crates/tm-app/src/main.rs`: extracted `preferred_renderers(mode, explicit_pref)`, `active_mode_for_renderer`, `should_abort_renderer_fallback`, and `format_renderer_startup_error`; aborted fallback immediately on `eframe::Error::WinitEventLoop(_)`; preserved fallback ordering for `Software` (`[Software, Wgpu, Glow]`) and `Compatibility` (`[Glow, Software, Wgpu]`) while pinning only explicit `TASKMAN_RENDERER` overrides; logged and flushed deferred startup logs to disk on fatal GUI init failure; added 5 unit tests in `tm-app`.

## 2026-11-21 - Safety, PID-reuse, persistence, and service-control hardening (7 P1/P2 fixes)

- Verified and fixed seven P1/P2 bugs across `tm-core`, `tm-platform`, `tm-installer`, and `tm-app`:
  1. **`MockActions` (`--mock` isolation):** added `MockActions` (`tm-platform::actions`, `create_mock_actions`) and `tm-app::create_app_actions(mock)` so `--mock` installs inert `PlatformActions` (`Capabilities::default()`, `Unsupported`) and skips `check_task_manager_replacement` and `explorer_restart_identity`.
  2. **Unique exclusive temp files (`tm-core::persist::replace_file`):** replaced fixed `path.with_extension(tmp_ext)` + `File::create` with sequence-tagged `OpenOptions::create_new(true)` temp files cleaned up on error so multi-thread / `Uncoordinated` writers cannot truncate each other's staging file.
  3. **Handle-pinned installer shutdown (`tm-installer::win::stop_running_gui`):** replaced `pids_for_image` -> close -> reopen `OpenProcess` with `OwnedHandle` opening `PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION` first and verifying `QueryFullProcessImageNameW` on that pinned kernel object before `WM_CLOSE`/`TerminateProcess`.
  4. **Session-scoped Explorer restart (`win/explorer_restart.rs`, `app_ui.rs`):** exported `shell_window_owner_pid` (`GetShellWindow` + `GetWindowThreadProcessId`), required a positive creation timestamp verified against `creation_timestamps_match`, and gated `explorer_restart_identity`/`restart_explorer` on `capabilities().end_process` plus matching `shell_window_owner_pid`.
  5. **Native-resolution creation identity & fail-closed `PlatformActions`:** introduced `HIGH_RES_EPOCH_THRESHOLD`, `HIGH_RES_TICKS_PER_SECOND`, `epoch_timestamp_to_unix_seconds`, and `creation_timestamps_match` in `tm-core::model` (and normalized `uptime_s`, `is_plausible_parent`, `startup_impact`, `details::process_properties_started`, `win/sampler::is_zombie`); flipped `actions.rs` defaults so `*_checked`/`kill_process` fail closed as `Unsupported`; promoted Windows `CreateTime`/`FILETIME` to exact 100-ns ticks (sampling `cpu_load` -> `process_ops` before `sysinfo`), Linux to `/proc/stat` `btime` + `/proc/<pid>/stat` `starttime` + `pidfd_open`/`pidfd_send_signal` (falling back on `ENOSYS|EPERM`) + `pid == 0` guard, and macOS to `proc_pidinfo(PROC_PIDTBSDINFO)` microsecond start time + `pid == 0` guard.
  6. **Plausible-parent checks in grouping (`processes.rs`, `details.rs`, `win/sampler.rs`):** applied `is_plausible_parent` in `display_children_map`, `sibling_run_key` (over `all_by_pid`), `details::build_rows` search ancestor walk, and `inherit_same_image_service_accounts`.
  7. **`ControlService` buffer & `Restart` stop error (`win/services.rs`):** extracted `execute_service_action`, supplied `&mut SERVICE_STATUS` to `ControlService`, and propagated non-`ERROR_SERVICE_NOT_ACTIVE` stop failures immediately in `Restart`.

## 2026-11-18 - False-positive NotResponding on background 30 FPS Fortnite (`windows_enum.rs`)

- User report (side-by-side screenshot): Fortnite (`FortniteClient-Win64-Shipping.exe`) running in the background at `30 FPS [ 30 | 30 ]` was intermittently marked `"Not responding"` in TaskMan while native Windows 11 Task Manager showed normal (Running) status.
- Static verification via `cdb -z` against OS binaries (`win32kfull.sys`, `user32.dll`, `Taskmgr.exe`, `TaskManagerDataLayer.dll`):
  1. `win32kfull!IsHungWindow` returns true when `IsThreadHung(pti)` **or** `!IsPumpingInputMsgs(pwnd)`. `IsPumpingInputMsgs` fails even while a thread calls `PeekMessage` at 30 FPS if window-filtered `PeekMessage` leaves `[pti+528h]` older than `HungAppTimeout` (5 s) and any sibling input-hang node on `[pti+518h]` ages past 5 s.
  2. Unlike `TaskManagerDataLayer!WindowDataUnit2::IsWindowUserInteractive` / `IsDesktopWindow` and `Taskmgr!WdcWindowMonitor::ShouldIncludeWindow`, `crates/tm-platform/src/win/windows_enum.rs` did not filter `WS_EX_NOACTIVATE` (without `WS_EX_APPWINDOW`), visible-owner `GW_OWNER` windows (without `WS_EX_APPWINDOW`), `Shell_TrayWnd`, DWM `"Ghost"` windows (`HungWindowFromGhostWindow` — previously risked blaming `dwm.exe`), or non-desktop window bands (`GetWindowBand`), and did not verify `IsHungAppWindow` hits with `WM_NULL`.
- Fix in `crates/tm-platform/src/win/windows_enum.rs` (sharing `window_band` from `tm-platform::win::taskbar_monitor`):
  - Enforced Task Manager's interactive style (`WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` skipped unless `WS_EX_APPWINDOW`), visible-owner exclusion, `Shell_TrayWnd`/`Ghost` filtering, `HungWindowFromGhostWindow` original-window attribution, `GetWindowBand` desktop/UIAccess/system-tools (+ `13` for UWP) gating, and direct `CoreWindow` probing for hosted UWP frames.
  - Added post-scan `resolve_hung_candidates` using non-aborting `SendMessageTimeoutW(hwnd, WM_NULL, ..., SMTO_BLOCK, 200 ms)` deduplicated per `(pid, tid)` with a 600 ms total scan budget (`ERROR_ACCESS_DENIED` UIPI fallback retains the filtered `IsHungAppWindow` verdict so elevated hung windows remain detectable).
- Tests (`cargo test -p tm-platform windows_enum`): 16/16 pass including real Win32 HWND eligibility checks and pumping-vs-blocked thread `WM_NULL` probe checks. Live visual check on Fortnite in background after release rebuild remains to be confirmed interactively by the user.

## 2026-11-18 - in-window cursor CPU root causes: tooltip loop, stable-rect skip, interval cache, tile damage, own-process hook

- Follow-up to `c2a9612` and `d4e07dd` after code audit showed four remaining CPU sinks on the live Windows software-rendered build:
  1. **Tooltip repaint loop:** `style.interaction.show_tooltips_only_when_still` defaulted to `true`, so `egui/src/containers/tooltip.rs:362` called `request_repaint()` every frame while the pointer moved over any tooltipped widget (uncapped `ControlFlow::Poll` on `software_integration.rs`). Fixed in `tm-ui/src/theme.rs::install_visuals` by setting `show_tooltips_only_when_still = false` for both themes so tooltips schedule one delayed repaint via `request_repaint_after_secs(time_til_tooltip)`.
  2. **Row-wide tracking veto + at-pointer tooltip chase:** `tablekit::TmTable::row` unconditionally set `POINTER_TRACKING_HINT` for every hovered row. Replaced `POINTER_TRACKING_HINT` with intersecting `POINTER_STABLE_RECT` (`set_pointer_stable_rect` / `clear_pointer_stable_rect` in `egui-winit` #10), narrowed rows in `processes`/`details`/`modules`/`threads`/`users` to the hovered column cell (and exact status glyph / disjoint strip via `rect_excluding_subrects_containing` in `processes.rs`), anchored `processes`/`details` row tooltips at open via `tablekit::hover_text_at_fixed_pointer`, and passed `Rect::NOTHING` in `chart::hover_pos`.
  3. **Slow `EnumDisplaySettingsExW`, `interact_radius` hover bug, hit-test cost, event pile-up (`egui-winit` #10):** added a 2 s `cached_min_interval` invalidated on `Moved`/`Resized`/`ScaleFactorChanged`/`Focused(true)`, short-circuited coalesced moves when `has_armed_trailing`, fixed `hover_target_changed` to compare `(contains_pointer, click, drag)` ids (caching the last pass's signature per `(pass_nr, last_pos)` with reusable `HoverSignature` buffers), and coalesced consecutive `Event::PointerMoved` tail entries when no pointer button is down.
  4. **Full-frame CPU clear/raster/BitBlt (`egui_software` + `eframe` #12):** added `egui_software::damage` (64×64 tile order-sensitive hashing, ABA-safe `Arc<Galley>` retention, content-hashed `Mesh`es, disjoint `merge_dirty_tiles`, per-texture `generation` in `TextureStore`, strict per-rect scissor clipping across fast rects, text + underlines, and tessellated batches) and wired `paint_shapes_damaged` + `softbuffer::Buffer::present_with_damage` (skipping `present` on 0 dirty tiles; forcing full on `!has_presented_once || restored || buffer.age() != 1`) in `software_integration.rs`.
  5. **Taskbar monitor own-process `LOCATIONCHANGE` hook + per-frame allocs + diagnostics:** `taskbar_monitor/hooks.rs::sync_foreground_hook` now skips own-process windows via `foreground_hook_target_tid` (`GetCurrentProcessId`), `app.rs` notifies `taskbar_monitor.request_refresh()` on own viewport move/resize, `Config::matches_settings` eliminates per-frame `String` allocations in `sync_taskbar_monitor`, and `TASKMAN_INPUT_STATS=1` logs 1/s `PointerMoveStats`, `SoftwareFrameStats`, top `repaint_causes()`, and one-shot `Context::is_accesskit_enabled()` activation.
- **Follow-up startup white-tiles fix (`software_integration.rs`):** user test of the new build confirmed lower CPU load, but showed white 64×64 tiles on startup (lower sidebar, static right edge of nav rail) until hovered/updated. Root cause: Frame 1 paints and calls `buffer.present()` while the window is still hidden (`IsWindowVisible == false`, before `post_rendering` calls `window.set_visible(true)`), so Windows discards that `BitBlt`; Frame 2 then saw `buffer.age() == 1` and `was_hidden == false` and only blitted changed tiles. Replaced `was_hidden` with `presented_while_visible: bool` (cleared whenever hidden/minimized/0×0-resized/un-occluded, checked in `should_force_full_paint`, and immediately re-blitted or redraw-requested after `post_rendering` reveals Frame 1). Live confirmation after rebuild pending.
- Live GUI measurement (`TASKMAN_INPUT_STATS=1` + `typeperf`) on the rebuilt installed binary remains to be confirmed interactively by the user.

## 2026-11-18 - in-window mouse movement: skip repaints that cannot change the hover target (fork #10 extended, #11)

- Follow-up measurement after the first throttle (fork #10, refresh-rate cap) still showed
  ~6% total CPU (8c/16t) while moving the cursor across the blank lower sidebar: at a
  high display refresh rate, one full frame per vsync is still ~1 core, because each
  frame rebuilds the whole UI tree and tessellates the full window. Task Manager repaints
  only when the hover target changes, so the cap alone is not enough.
- Change: the `CursorMoved` arm in `egui-winit` now skips the repaint entirely when the
  widgets under the new pointer position are the same as under the last painted frame's
  pointer position — computed with a new `egui` accessor `Context::hit_test_last_pass`
  (fork #11) that runs the exact `hit_test` `begin_pass` runs, over `prev_pass.widgets`
  with interactable layers, layer transforms and `interact_radius`. Blank areas (no
  widget under the pointer) therefore cost zero frames while moving. Moves that do change
  the hover target still go through the #10 throttle (one frame per display refresh,
  single armed trailing repaint).
- Pointer-anchored visuals must not freeze within one widget, so the app sets a per-frame
  hint `egui_winit::POINTER_TRACKING_HINT` (new public fns `set_/clear_pointer_tracking_hint`)
  where it paints at the exact pointer position: `tablekit::TmTable::row` when the row is
  hovered (covers the at-pointer row tooltips on Processes/Details/Modules/Threads/Users)
  and `chart::hover_pos` for the chart hover readout. `app.rs` clears the hint at frame
  start; the hint vetoes the skip, so those areas keep per-move repaints (throttled).
- App-side dep: tm-app now depends on `egui-winit` by path (like `egui_software`) to reach
  the hint fns; resolves to the same patched crate, `cargo tree -d` clean.
- Tests (no real cursor movement): `pointer_move_throttle_tests` in egui-winit now also
  covers `hover_target_change_detection` (runs a real pass with a widget via
  `Ui::new` + `ctx.interact`, then checks same-widget vs off-widget vs blank comparisons
  and the no-pass-yet case) and the hint roundtrip — 9 tests green in `cargo test -p
  egui-winit`; `cargo test -p tm-app` 319 ok.
- Not yet measured live on the running app (GUI not verifiable headlessly); the SendInput
  probe + `TASKMAN_FPS_PROBE=1` harness from the #9 entry is the intended before/after.

## 2026-11-17 - mouse movement over the window no longer repaints per move: pointer-move throttle in egui-winit (fork #10)

- Follow-up to the raw-input fix (#9): movement *inside* the window still ran a full frame
  (logic + whole UI tree + tessellation + paint) per `CursorMoved`, because upstream
  `egui-winit` returns `repaint: true` for every move; a probe measured ~0.96 cores at
  1 kHz. `WM_MOUSEMOVE` is delivered to the window under the cursor regardless of focus,
  which is why the cost appeared focused or not, and over empty areas like the lower
  sidebar too — nothing widget-specific was involved.
- Fix (fork divergence #10, `vendor/egui/crates/egui-winit/src/lib.rs`): a per-window
  `PointerMoveThrottle` now decides the `CursorMoved` repaint. Moves whose position in
  points is unchanged (sub-point jitter at high report rates) are skipped; the first move
  repaints immediately; further moves within one display-refresh period (monitor refresh
  rate, fallback 60 Hz, floor 2 ms) arm exactly one trailing repaint via
  `Context::request_repaint_after_for`, which rides the existing
  `UserEvent::RequestRepaint` -> `EventResult::RepaintAt` plumbing, so the final pointer
  position is always painted. Moves while any pointer button is down or egui is using the
  pointer (drags, selection) always repaint immediately. Hover visuals therefore update at
  most once per display period instead of per mouse packet.
- Deliberately not done: skipping repaints when the hovered widget is unchanged. The chart
  hover readout (`widgets/chart.rs`) and the command-line/process tooltips are anchored at
  the pointer and change continuously *within* the same widget, so a hover-rect check would
  freeze them; the refresh-rate cap keeps them smooth.
- Tests: `pointer_move_throttle_tests` in `egui-winit/src/lib.rs` pin the decision table
  (first move immediate, dedupe, single armed trailing repaint, cadence restart, active
  pointer bypass) — 6 tests, `cargo test -p egui-winit` in `vendor/egui` green, plus
  `cargo fmt --check` and `clippy -D warnings` on the crate. No test moves a real cursor.
- Not yet measured live on the running app (GUI behaviour is not verifiable headlessly);
  the SendInput probe harness from the #9 entry plus `TASKMAN_FPS_PROBE=1` is the intended
  before/after measurement.

## 2026-11-17 - focused-window mouse movement burned CPU: raw input unregistered in the egui fork

- User report: with the TaskMan window open and focused, quickly moving the mouse raised TaskMan's CPU even when the movement was entirely outside the window; clicking another window (focus loss, window still visible) made the same movement cheap.
- Reproduced live against the running release build with DPI-aware SendInput wiggles (probe scripts in the session scratchpad, window state restored afterwards): at ~5 kHz synthetic movement, process CPU was ~0.62 cores with the window focused and the cursor outside vs ~0.06–0.09 with another window focused; per-thread raw counters put ~0.43–0.79 cores on the UI thread. A minimal eframe probe (bench-style app built against the vendored fork) showed the same at 1 kHz: 0.141 cores focused-outside, 0.000 unfocused; its frame counter also showed up to ~145 repaint frames/s driven purely by raw `MouseMoved` device events when the tracked pointer position was stale (teleport out of the window never fires `WM_MOUSELEAVE`), while a real enter/leave produced none.
- Root cause: winit's `EventLoop::new` registers all mice/keyboards for raw input with the default `DeviceEvents::WhenFocused` (`RIDEV_DEVNOTIFY`, no `INPUTSINK`), so while any of our windows is foreground, every mouse packet system-wide arrives as `WM_INPUT` at the thread message target and winit dispatches up to three `DeviceEvent`s per packet; eframe forwards `MouseMotion` to egui-winit, which repaints when it believes the pointer is inside. egui never needs device events: pointer positions come from window `CursorMoved`, drags keep working through implicit mouse capture, and `pointer.motion()` falls back to `pointer.delta()` (see `egui/src/response.rs:490`), which is derived from positions.
- Fix (one line, public API, inventoried as item 9 in `vendor/egui/TASKMAN-FORK.md`): `create_event_loop()` in `vendor/egui/crates/eframe/src/native/run.rs` now calls `event_loop.listen_device_events(DeviceEvents::Never)` after `builder.build()`. On Windows this re-registers with `RIDEV_REMOVE`; macOS/Wayland/Android are no-ops, X11 drops only the raw XI2 events egui does not read. The winit fork stays at its single change. `vendor/winit` was deliberately not patched.
- Verified after the fix (same harness): probe focus-outside 0.141 -> 0.000 cores at 1 kHz, focus-inside hover repaints unchanged (~0.96 cores — that is egui's normal per-move repaint, not addressed here); live taskman at ~5 kHz focus-outside 0.616 -> 0.150 (idle ~0.12), leave-outside 0.603 -> 0.037, other-outside unchanged ~0.06. Gates: `cargo test -p tm-app` 319 ok, `python build.py --check` green (fmt, clippy -D warnings, all workspace tests, both fork gates, host + Linux musl release builds), `--selfcheck` ok; the running instance was restarted onto the new release binary to measure, and its window was put back to minimized.
- Follow-up (code review of the fix): added the Windows regression test `native::run::tests::event_loop_creation_unregisters_raw_mouse_and_keyboard_input` in `vendor/egui/crates/eframe/src/native/run.rs` (reads `GetRegisteredRawInputDevices` after `create_event_loop`; with the call commented out it fails reporting `(1, 2)` and `(1, 6)` still registered; its `windows-sys` `Win32_UI_Input` feature is a dev-dependency only). Gotcha found while writing it: `GetRegisteredRawInputDevices` returns -1 for a non-null buffer of capacity 0, which is exactly the state after the fix, so the helper skips the second call when the count is 0. Corrected the fork notes: the `MouseMotion` forward is not "redundant" — without it `pointer.motion()` is `None` and `Response::drag_motion()` falls back to the clamped `pointer.delta()` on Windows/X11 (macOS/Wayland still deliver raw motion); taskman reads neither. Not upstreamable as an unconditional call. The in-window per-move repaint cost is now in `known-debt.md`. `eframe::create_native` (caller-supplied loop) bypasses the call; unused here.

## 2026-11-17 - process file-I/O list: stale handle-snapshot access and position write-back

- Flaky `current_process_file_io_discovers_opened_files` (~1 in 7 full `tm-platform` runs; 51/1500 runs of the six `process_file_io` tests via the test binary) root-caused: every failure showed the write-only test file as `is_read: true` with `open_handles: 2`. A concurrent enumerator's temporary duplicate of that file reused the handle value of a closed read handle, and `enumerate_process_files` combined the snapshot entry's stale `granted_access` with the duplicate's path/offset. Real product race for any target that churns handles.
- Fix in `crates/tm-platform/src/win/process_file_io.rs`: `inspect_handle` / `inspect_duplicated_handle` read all facts from the duplicate; access via `NtQueryObject(ObjectBasicInformation)` (`None` -> neither flag -> split shown as unavailable). Also replaced `SetFilePointerEx(0, FILE_CURRENT)` (query + write-back into the target's shared file object, could rewind a concurrent target write) with `NtQueryInformationFile(FilePositionInformation)`. New `windows` features: `Wdk_Foundation`, `Wdk_Storage_FileSystem`, `Win32_System_IO`. After: 0/1500.
- Tests: `handle_facts_come_from_the_inspected_handle` (access/offset/size from the handle, position query leaves the target position alone), `unknown_access_sets_neither_read_nor_write`.
- Seen once while looping the whole lib test binary, not investigated: `win::taskbar_monitor::hooks::tests::fullscreen_hook_wakes_immediately_when_suppressing_window_closes` failed at `hooks.rs:1012` in 1 of 18 runs (open: environment/focus dependence like the band-recheck test, or a real race).

## 2026-11-17 - virtual-desktop switch disappearance: measured, not fixable from TaskMan

- Live probes (out-of-context WinEvent hooks + 60 Hz DPI-aware screen captures of the widget area during scripted Ctrl+Win+Right/Left switches against the installed `8cef091` build; scripts stayed in the session scratchpad):
  - Explorer shows `VirtualDesktopHotkeySwitcher` (band 2, full monitor, ex-style `0x8200088`, owner `C:\Windows\explorer.exe`) ~10 ms after the hotkey and hides it ~600 ms later; the visible slide itself lasts only ~100 ms in the middle. `Shell_TrayWnd` never moves or cloaks; the widget never cloaks.
  - The widget does `SW_HIDE` 1 ms after the switcher takes the foreground (fullscreen rule) and shows again within ~10 ms of the switcher's hide.
  - With the `tm-taskbar` thread suspended across the switch (no hide), the stats still vanish for the same span: the animation includes them, but at ~2.5% opacity (uniform contrast ratio 0.024–0.030 across all glyph pixels).
  - A band-1 topmost tool-window ULW test window over the taskbar was likewise drawn at ~2.5%, while identical windows above the taskbar slid at full opacity, so the animation draws the taskbar layer over every separate window. Plain and layered child windows of `Shell_TrayWnd` were not drawn on the taskbar at all (even outside the switch).
- Conclusion: not fixable from a separate overlay window; recorded as a known limitation in `current.md` § Windows taskbar monitor. Resolves the open question from the audit entry below (the earlier `409848e` / `28b1d3e` records were both partly right: there is a `fullscreen` hide, but removing it changes nothing on screen). No code change.

## 2026-11-17 - taskbar monitor module split and explicit visibility state

- Split `crates/tm-platform/src/win/taskbar_monitor.rs` into the `taskbar_monitor/` module directory (layout in `current.md` § Windows taskbar monitor) with tests moved next to their code; all 14 hand-written test `WindowCtx` literals now start from `test_support::test_window_ctx` plus explicit overrides. Mechanical move, no behavior change (separate commit).
- Replaced `last_visible`, `hidden_by_occlusion`, `hidden_by_tray_missing`, `restore_from_cached_layout`, `last_occluded_rect`, `applied_clip`/`clip_occluder` and the hide-reason strings with `visibility.rs`: `WidgetState { visibility: Hidden(HideReason) | Revalidating | Shown, clip, layout_confirmed }`, one `apply_visibility` transition, and `decide_occlusion` -> `apply_occlusion_policy`. Every `hide()` site used to clear `restore_from_cached_layout` exactly when its reason was a pipeline failure or `disabled`; that is now `HideReason::keeps_confirmed_layout()`. The occluded footprint is always the rejected target rect (the old `last_occluded_rect.or_else(last_rect)` fallback was unreachable). Tests changed only where they read/wrote the removed fields; added three state unit tests in `visibility.rs`.
- Pre-existing, unrelated: `elevated_band_recheck_detects_background_topmost_promotion_and_demotion` fails on this host both before the split (on `d94f786`) and after, at the same "pure Z-order promotion ... must hide" assertion. Resolved the same day: environment-dependent, not a regression. The widget does get band 16 in tests; the background window gets `WS_EX_TOPMOST` but, while the test process is not in the foreground, Windows inserts it below the existing topmost windows (here below the topmost mock tray and the real `Shell_TrayWnd`), so it never got above the mock tray. The test now uses a non-topmost mock tray (every topmost window is above it), starts and demotes the background window by inserting it after the tray, and asserts each Z-order precondition explicitly; product assertions unchanged, 3/3 passes.

## 2026-11-17 - taskbar stats audit: reliability and overhead fixes

- Audit of `crates/tm-platform/src/win/taskbar_monitor.rs` with live measurements against the running release build (probe scripts only, nothing installed): idle cost ~2.4 M cycles/s on `tm-taskbar`; `ABM_GETSTATE` ~25 µs (synchronous message to Explorer), `SHQueryUserNotificationState` ~57 µs, above-tray `EnumWindows` ~20 µs; one UIA `FindAll(Descendants)` of `Shell_TrayWnd` ~15 ms wall and ~38 M Explorer cycles; a single window open+close cost Explorer ~410 M cycles (idle ~4 M); repeated rescans are the likely bulk (estimate, not attributed per scan). A thread-scoped `EVENT_OBJECT_LOCATIONCHANGE` hook receives **every cursor move** over the hooked thread's windows (200/200 injected moves delivered as `OBJID_CURSOR`), ~100 M cycles per second of continuous mouse movement; the widget's window is not assigned to any virtual desktop (`GetWindowDesktopId` -> `TYPE_E_ELEMENTNOTFOUND`, same as `Shell_TrayWnd`).
- Fixes (all in `taskbar_monitor.rs`):
  - Failed/empty UIA rechecks of an unchanged target keep the confirmed rects as `UiaCache::stale` (never `current`, widget stays put click-through) for up to `UIA_STALE_LAYOUT_MAX_FAILURES` = 3 failures before clearing and hiding. Previously one timeout hid the widget for >= 500 ms.
  - Event-driven rechecks (`LayoutUpdate::Recheck` with `arm_settle`) set `WindowCtx::debounce_uia_scan`; the refresh path then calls `UiaScanner::request_debounced_recheck`, and the worker waits for `UiaShared::not_before` (300 ms quiet, capped 1 s from `burst_started`). This replaces the settle-timer rescan for rechecks (the timer remains for invalidations). Fullscreen/unavailable/core-geometry paths force immediate scans; no scans run while suppressed (an earlier draft that called the scanner directly from `request_layout_scan` would have scanned during fullscreen and was rejected).
  - The fullscreen suppressor thread's `LOCATIONCHANGE` hook is skipped while the foreground hook already covers that thread (`sync_fullscreen_location_hook`; `fg_location_event_proc` accepts `LIVE_FS_HWND`), halving cursor-move wakeups during fullscreen games. `sync_foreground_hook` installs replacement coverage before unhooking.
  - `is_captioned_maximized_style`: maximized windows with `WS_CAPTION` no longer count as monitor-covering fullscreen (auto-hide taskbar false positive, reasoned from the auto-hide work area; not reproduced live because this host does not use auto-hide).
  - `rerender_in_place` keeps values live during revalidation at an unchanged footprint; `occlusion_leaves_unclipped` orders clip/hide before present and clip removal after it.
  - `is_taskbar_autohidden` checks geometry before `ABM_GETSTATE`; the QUNS query runs only after `is_window_above(fg, tray)`; `hide()` only reads class/band/frame when debug logging is enabled.
  - Diagnostics: own-thread `own_cloak_event_proc` logs DWM cloaks of the widget itself at debug (`cloaked_mask`: 1 app, 2 shell, 4 inherited). Next virtual-desktop switch with `RUST_LOG=info,tm_platform::win::taskbar_monitor=debug` should settle whether that disappearance is a shell cloak; the earlier records conflict (commit `409848e` says the `VirtualDesktopHotkeySwitcher` window was logged as occluder/fullscreen suppressor, the revert `28b1d3e` says no `hide()` happened).
- Tests: renamed/rewrote `failed_uia_scan_still_clears_cached_layout_and_counts_failure` -> `failed_uia_rechecks_keep_stale_layout_until_persistent_then_clear` and `uia_cache_rejects_stale_scans_and_clears_failed_or_empty_results` -> `..._demotes_failed_or_empty_results`; extended `taskbar_focus_refresh_keeps_confirmed_layout_and_window_visible` (stale grace, debounce, live values); added `debounced_rechecks_scan_once_after_the_burst_settles`, `layout_scan_requests_debounce_only_event_driven_rechecks`, `fullscreen_location_hook_reuses_the_foreground_hook_on_the_same_thread`, `maximized_captioned_windows_are_not_fullscreen_suppressors`, `growing_cutouts_apply_before_present_and_vanishing_ones_after`, `own_cloak_hook_reports_widget_cloak_changes`.
- Deliberately not done (not safe without live GUI verification or out of scope): replacing the foreground `LOCATIONCHANGE` hook with shell rude-app notifications / `ABN_FULLSCREENAPP` (would remove the remaining cursor-move wakeups but changes fullscreen enter/exit detection); re-landing the reverted virtual-desktop fixes; splitting the module and replacing the visibility flags with an explicit state machine (large refactor, separate change). Open question: invisible DirectComposition overlays (`WS_EX_NOREDIRECTIONBITMAP`, not layered-transparent) can still count as fullscreen/occluders; the debug hide log names their class.

## 2026-11-17 - taskbar stats occlusion clipping

- Replaced the all-or-nothing `SW_HIDE` occlusion response in `crates/tm-platform/src/win/taskbar_monitor.rs` with a single `apply_occlusion_policy` resolver shared by all three elevated-band check sites (`refresh_taskbar_env_with_occlusion` cached/full paths and `hide_occluded_if_needed_cached`):
  - The above-tray scan can now collect **all** intersecting occluder frame rects (`scan_above_tray_with_collect`, only on the occlusion path). Normalized local rects are sorted/deduped into an `AppliedClip` key, an exact rectangle-subtraction check decides `Clear` / `Clipped` / `Hidden`, and `SetWindowRgn` subtracts the covered strips while keeping the layered window visible and click-through in those strips. A fully covered widget, a GDI failure, or a missing tray still hides exactly as before.
  - `WindowCtx.applied_clip` + `clip_occluder` remember the active clip and its occluder; `set_visible(true)` restores the occluder into `LIVE_OCCLUDER_HWND` after a show, and `hide()`/`reset_clip()` release the HRGN and clear the state. This fixes taskbar right-click menus and always-on-top windows (e.g. Task Manager) partially overlapping the widget blanking the entire display.
- Regression tests: `local_clip_rects_intersect_translate_sort_and_dedup`, `occlusion_outcome_distinguishes_clear_clipped_and_hidden`, `failed_uia_scan_still_clears_cached_layout_and_counts_failure`. GUI reproduction of the context-menu and always-on-top-window scenarios was confirmed with a release build. Virtual-desktop switching was investigated but left unfixed: verbose logs showed the disappearance is not a `hide()` event (a transient `VirtualDesktopHotkeySwitcher` full-screen shell window was initially suspected and several targeted fixes were attempted), so it is likely a DWM composition/cloaking effect on our unowned window; all virtual-desktop-specific changes were reverted.
- Hardened the new behavior against its own side effects:
  - Removed the duplicate occlusion `EnumWindows` pass: `scan_above_tray` now collects occluder frames whenever a probe rect is present, `TaskbarEnvProbe::Ready` carries them in `PrecheckedOcclusion`, and `apply_occlusion_policy` consumes those frames from the same enumeration. A fallback `occlusion_check_with_rects` is used only when no precheck exists. This also prevents clipping against a second enumeration that saw a different window set.
  - `applied_clip_equivalent` tolerates up to 2 px of occluder-frame jitter so an animating popup does not reinstall `SetWindowRgn` and force DWM recomposition on every refresh.
  - `explorer_parent_info_matches_the_live_snapshot` now re-samples when the parent's live/dead state disagrees with the original snapshot, tolerating a process exiting or starting between the two observations.
- Follow-up from visual verification: Windows 11 taskbar flyouts (`Xaml_WindowedPopupClass`, `TopLevelWindowForOverflowXamlIsland`) draw an invisible XAML drop-shadow *inside* their HWND frame. `occluder_frame_for_target` now clamps those popups' occluder rect to `Shell_TrayWnd`'s top edge, so the shadow extending into the taskbar no longer clips the top row of the widget while the real menu (above the taskbar) is still honored. Added `taskbar_flyout_shadow_does_not_clip_the_widget`.
- Made the Windows integration test `explorer_parent_info_matches_the_live_snapshot` environment-independent: it no longer hardcodes `userinit.exe` as Explorer's parent (this host's shell was relaunched by the installed TaskMan replacement, so its parent is `taskman.exe`). It now asserts the parent PID matches the recorded link and that the resolved name/alive state is consistent with the same live snapshot, preserving the terminated-parent check when the parent is gone.

## 2026-11-16 - review fixes for `f1944aaf` (layout invalidation across UIA wait & complete UIA element reads)

- Confirmed and fixed both P2 findings from the review of `f1944aaf` in `crates/tm-platform/src/win/taskbar_monitor.rs`:
  1. **Preserve layout invalidation across pending UIA waits:** When `core_geom_changed` (or `LayoutUpdate::Invalidate`) occurred, `refresh_taskbar_env_with_occlusion` updated `last_env_geom`, invalidated UIA, and returned early at `uia_unavailable` before measuring; once UIA completed, `core_geom_changed` was `false` and `cached_normal_placement` reused the stale `last_size` / `last_display` from the previous taskbar bounds. `core_geom_changed` and `LayoutUpdate::Invalidate` now clear `last_display = None`, `last_anchor_slot = None`, and `last_compact = false` (`present_failed` / `render_failed` also clear `last_display = None`), ensuring the subsequent post-UIA refresh remeasures and rerenders for the new bounds.
  2. **Do not publish partial UIA obstacle lists as complete:** `UiaSession::scan_tray` previously skipped per-element `GetElement` / `CachedBoundingRectangle` errors via `continue`, which could return a partial non-empty rectangle list (`current = true`) and allow placement and click interception over an omitted visible taskbar button. Extracted `collect_cached_rects` to propagate any per-element error (`?`) into `uia_worker_main`'s immediate session re-init retry and progressive backoff path.
- Added regression tests `core_geometry_change_remeasures_layout_after_pending_uia_wait` and `collect_cached_rects_propagates_element_error_instead_of_returning_partial_occupancy`.

## 2026-11-16 — taskbar monitor reliability, flicker & performance overhaul

- Audited live `taskman.log.2026-11-15` (379 `interval changed interval_ms=1000` transitions) and `taskman.log.2026-11-16` (90 transitions) plus `crates/tm-platform/src/win/taskbar_monitor.rs`, `crates/tm-app/src/app.rs`, `crates/tm-platform/src/lib.rs`, and `crates/tm-core/src/format.rs`, then implemented all recommended reliability, latency, telemetry-invariant, and performance improvements:
  1. **`TrayNotifyWnd` resize decoupled from destructive UIA cache invalidation:** `refresh_taskbar_env_with_occlusion` separates `core_geom_changed` (`(tray_raw, taskbar_rect, dpi)`) from `notify_geom_changed` (`tray_notify_rect` only). When `TrayNotifyWnd` grows/shrinks on window switches (IME/privacy/systray icons), the widget queues `LayoutUpdate::Recheck`, keeps `UiaCache::rects`, stays visible, and immediately re-runs `solve_taskbar_placement` with the new `tray_notify_rect` + cached UIA rects in click-through mode (`WS_EX_TRANSPARENT`) until background UIA completes.
  2. **UIA scanner resilience:** Added `min_valid_generation` on `UiaShared` so completed post-invalidation scans superseded by soft rechecks still populate an empty `cache.rects` (`current = false`) instead of starving across event bursts; raised `CUIAutomation8` timeouts from `(50 ms, 80 ms)` to `(150 ms, 250 ms)`; added immediate one-time session re-init + retry on the first `scan_tray` failure before progressive backoff; included `error = ?scan_error` in the rate-limited warning.
  3. **Fullscreen & occlusion hardening + single-pass `EnumWindows`:** Ignored transparent/click-through foreground windows and gated `SHQueryUserNotificationState` (`QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE`) on `is_window_above(fg, tray_hwnd)`; unified `AboveTaskbarScan`, `WidgetOcclusionScan`, and `TopmostTidScan` into `scan_above_tray_in_band` / `scan_above_tray` using stack `ClassNameBuf` and checking `is_window_cloaked` before `OpenProcess`; required `saw_tray || tray_band > 1` (with mid-scan `window_band` retry) before trusting a Band-1 occluder; armed `TOPMOST_RECHECK_TIMER_ID` on `tray_missing_in_enum` hides (`hidden_by_tray_missing`); unhooked `topmost_hooks` while disabled/fullscreen/unavailable.
  4. **WinEvent, UIPI, renderer caching & engine isolation:** Extended `obj_vis_hook` to `EVENT_OBJECT_DESTROY..EVENT_OBJECT_HIDE` (`LIVE_OCCLUDER_HWND`), scoped `EVENT_SYSTEM_MOVESIZEEND` layout recheck to `LIVE_TRAY_HWND`, added `ChangeWindowMessageFilterEx` (`MSGFLT_ALLOW`) for `TaskbarCreated` / `SHELLHOOK` / theme messages, routed all hide paths through `self.hide(reason, detail)`, cached DirectWrite formats/static layouts/sample widths/rendering params/brushes in `Renderer`, skipped redundant `measure_layout` when display and core geometry are unchanged, clamped adaptive font minimum to `MIN_ADAPTIVE_FONT_PT` (`6.5`), cleared stuck hover via `cursor_inside_window`, filtered non-finite `NaN`/`±∞` metrics and rates to unavailable (`"—"`), and gated `engine.set_interval` / `engine.request_refresh` in `TaskManApp::sync_surface_visibility` via `surface_visibility_transition`.
- Added unit/regression tests across `tm-core`, `tm-platform`, and `tm-app` (`tray_notify_resize_repositions_on_cached_layout_without_hiding_or_discarding_uia`, `uia_superseded_scan_populates_empty_cache_while_keeping_provisional_status`, `occlusion_result_rejects_unverified_band1_occluder_when_tray_missing_from_enum`, `fg_event_proc_wakes_on_tracked_occluder_destroy_and_ignores_non_tray_movesize`, plus `surface_visibility_transition` and `NaN`/`INFINITY` telemetry formatting tests).

## 2026-11-15 — UIA worker failure requeue & occluded candidate rect priority

- Confirmed and fixed both P2 findings from the `5e6d6fe..main` review against
  `crates/tm-platform/src/win/taskbar_monitor.rs`:
  1. **UIA failure retry while sampling is paused:** `UiaShared::publish_at`
     returned `changed == false` when `rects` stayed `None`, so
     `uia_worker_main` did not call `post_refresh()` and left `pending` empty
     until an external `request_scan` arrived (stalling recovery indefinitely when
     `UpdateSpeed::Paused`). `publish_at` now re-queues `self.pending =
     Some(target)` on failure (`rects.is_none()`, clearing stale same-generation
     `pending` on success), keeping `500 ms -> 1 s -> 2 s -> 5 s` worker backoff
     without waking the UI loop or breaking `request_scan` deduplication.
  2. **Stale occlusion recheck rect after relocated hide:**
     `recheck_topmost_occlusion_with_tray` previously evaluated
     `self.last_rect().or(self.last_occluded_rect)`, which checked the old
     displayed rect (`last_pos`) instead of the blocked candidate rect stored in
     `last_occluded_rect` before `last_pos` updated. Switched to
     `self.last_occluded_rect.or_else(|| self.last_rect())`.
- Added regression tests
  `uia_failed_scan_requeues_retry_in_worker_without_caller_refresh` and
  `recheck_topmost_occlusion_prefers_blocked_candidate_rect_over_stale_last_rect`.

## 2026-11-15 — faster restore on fullscreen close & Task View (`Win+Tab`) visibility

- Fixed two remaining Windows 11 taskbar monitor suppression/latency bugs in
  `crates/tm-platform/src/win/taskbar_monitor.rs`:
  1. **Delayed restore on closing a fullscreen window:** `sync_fullscreen_hook`
     previously only hooked `EVENT_OBJECT_LOCATIONCHANGE` on `tracked_fs_tid`,
     missing `EVENT_OBJECT_DESTROY..EVENT_OBJECT_HIDE` and
     `EVENT_OBJECT_CLOAKED..EVENT_OBJECT_UNCLOAKED`; `fg_event_proc` /
     `fs_location_event_proc` also didn't mark `FULLSCREEN_WAKE_PENDING` on
     hide/cloak/destroy events, and `FULLSCREEN_EXIT_MAX_RETRIES = 8` at `20 ms`
     (~160 ms) could expire before window teardown or D3D fullscreen release
     finished. Added `fs_lifecycle_hook`, `fs_cloak_hook`, and global top-level
     `cloak_hook`, flagged `FULLSCREEN_WAKE_PENDING` on hide/cloak/destroy
     transitions, and tuned `FULLSCREEN_EXIT_TIMER_ID` to `10 ms × 70`
     (`USER_TIMER_MINIMUM`, avoiding 2-tick 31 ms quantization on 64 Hz Windows
     clocks while keeping a >=700 ms bounded window).
  2. **`Win+Tab` Task View hides taskbar stats:** Windows 11 Task View uses
     DirectComposition host windows (`XamlExplorerHostIslandWindow` /
     `MultitaskingViewFrame`) under `%SystemRoot%\explorer.exe` across the
     monitor while leaving `Shell_TrayWnd` visible and drawn. Added
     `is_shell_host_overlay_class` (`Windows.UI.Core.CoreWindow |
     XamlExplorerHostIslandWindow | MultitaskingViewFrame`) and exempted
     `%SystemRoot%\explorer.exe` in `is_shell_host_overlay_identity`, keeping
     `CabinetWClass`, tray overflow, menus, and tooltips occluding.
- Updated `shell_host_overlay_identity_matches_only_trusted_shell_core_windows`
  and added `fullscreen_hook_wakes_immediately_when_suppressing_window_closes`.
  Live Windows 11 desktop `Win+Tab` and real-app fullscreen close timing still
  require interactive desktop confirmation (`AGENTS.md`).

## 2026-11-15 — taskbar monitor review fixes (WndProc re-entrancy, background topmost promotion, UIA backoff)

- Confirmed all 3 findings from the post-commit taskbar monitor review against `crates/tm-platform/src/win/taskbar_monitor.rs`:
  1. `wnd_proc` held `&mut WindowCtx` from `GWLP_USERDATA` across synchronously re-entrant Win32 calls (`ShowWindow`, `SHAppBarMessage`, `DestroyWindow`) and `TrackPopupMenuEx`'s modal menu loop. Replaced raw `*mut WindowCtx` with `Box::into_raw(Box::new(WndProcState))` (`RefCell<WindowCtx>` + `menu_open: Cell<bool>` + deferred `reentrant_*` `Cell` flags); `with_ctx_mut_or` defers re-entrant updates until the outer `RefMut` drops, drops the borrow before `TrackPopupMenuEx` / `callback(...)`, and cleans up `GWLP_USERDATA` + `Box::from_raw` around `DestroyWindow`.
  2. Empirical WinEvent (`0x0001..0xFFFF`) + `SHELLHOOK` probes confirmed `SetWindowPos(bg, HWND_TOPMOST/HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)` emits zero events on an untracked background thread. Added `TOPMOST_RECHECK_TIMER_ID` (`500` ms) armed only while `in_elevated_band && (last_visible || hidden_by_occlusion)` (0 overhead when disabled, Band 1, or fullscreen-suppressed), syncing `topmost_hooks`, hiding on newly overlapping topmost windows, and refreshing to restore once occlusion clears.
  3. `UiaShared::publish` returned `changed = true` when `rects` stayed `None` across generations, driving an 80 ms `post_refresh()` -> `request_scan()` spin loop while hidden. Added `UiaShared::publish_at` (`rects == None -> None` returns `false` while valid-to-`None` loss still wakes), progressive failure backoff (`500` ms, `1` s, `2` s, `5` s), `next_wait`, and pending non-invalidating scan dedup.
- Added regression tests `wnd_proc_handles_reentrant_show_and_messages_without_aliasing_or_panic`, `elevated_band_recheck_detects_background_topmost_promotion_and_demotion`, and `uia_unavailable_scans_do_not_spin_and_back_off_progressively`. Band-16 creation requires genuine-windows integrity (falls back to Band 1 in test runs); DWM/MPO/game frame impact requires live desktop testing with `PresentMon`/games.

## 2026-11-15 — instant taskbar stats restore on Alt+Tab out of fullscreen

- Investigated delayed taskbar monitor reappearance when Alt+Tabbing out of a
  fullscreen window:
  1. `WindowCtx::refresh` previously cleared `self.last_env_geom = None` on
     fullscreen suppression, forcing `geom_changed = true` ->
     `invalidate_uia_layout = true` (`guard.cache.rects = None`) on return even
     when the taskbar HWND, rect, `TrayNotifyWnd`, and DPI were unchanged, and
     `!uia_occupied.current` blocked hidden windows from reappearing until a
     full cross-process UIA scan (plus 80 ms worker burst coalescing) completed.
  2. When foreground moved away from a fullscreen suppressor (Alt+Tab) while
     the suppressor or `Shell_TrayWnd` Z-order / `SHQueryUserNotificationState`
     was still settling, `sync_foreground_hook` unhooked the fullscreen thread
     and pure Z-order raises emit desktop `EVENT_OBJECT_REORDER` rather than
     `EVENT_OBJECT_LOCATIONCHANGE`.
- Preserved `last_env_geom` across transient suppression and added
  `restore_from_cached_layout` so previously visible widgets reappear
  immediately click-through (`WS_EX_TRANSPARENT`) on their cached UIA layout
  while background UIA revalidates (restoring hit testing once current, or
  relocating/hiding if buttons moved; startup, `no_placement_slot`, failed
  scans, and geometry/DPI changes still wait for fresh UIA). Added
  `sync_fullscreen_hook` (`LIVE_FS_HWND` -> `EVENT_OBJECT_LOCATIONCHANGE`) on
  the suppressing window's thread plus a bounded `FULLSCREEN_EXIT_TIMER_ID`
  (20 ms × 8) when foreground has left a settling fullscreen/D3D state.
- Added `fullscreen_suppression_restores_immediately_on_cached_layout_without_stealing_clicks`
  and `fullscreen_hook_tracks_suppressing_window_moves_after_foreground_leaves`;
  live desktop Alt+Tab visual timing awaits interactive user confirmation.

## 2026-11-15 — taskbar stats kept visible when Windows 11 Start / Search open

- Investigated user report that taskbar stats disappeared upon opening the
  Windows 11 Start Menu after the Band-16 change. Confirmed on this host that
  `CreateWindowInBand(..., 16)` succeeds (`band = 16`), so Start Menu's
  `Windows.UI.Core.CoreWindow` (`StartMenuExperienceHost.exe`, band 6) is
  enumerated above `Shell_TrayWnd` (band 1) by `is_rect_occluded_above_taskbar`
  and becomes `GetForegroundWindow()`. Because Windows 11 UWP shell flyout hosts
  (`StartMenuExperienceHost.exe`, `SearchHost.exe`, `ShellExperienceHost.exe`,
  `ShellHost.exe`) use `WS_EX_NOREDIRECTIONBITMAP` DirectComposition
  transparent canvases rather than `WS_EX_LAYERED | WS_EX_TRANSPARENT`, their
  HWND rects can span the monitor or overlap the taskbar top edge even though
  the floating card sits above the taskbar and leaves the stats unobscured.
- Added `is_non_occluding_shell_host_window` (`is_shell_host_overlay_identity`,
  verifying class `Windows.UI.Core.CoreWindow` + trusted `%SystemRoot%\SystemApps\`
  or `%SystemRoot%\System32\ShellHost.exe` path) so Start/Search/tray-flyout
  `CoreWindow` canvases do not trigger `is_fullscreen_covering_monitor`,
  `is_fullscreen_window_above_taskbar`, `is_rect_occluded_above_taskbar`, or
  `sync_topmost_hooks` while real sub-popups (`#32768`, `Xaml_WindowedPopupClass`)
  still occlude when overlapping. Also updated `TaskbarZOrder` to match
  `window_band(tray_hwnd)` so Band-1 fallback never anchors against a higher-band
  window, and added transition-only `tracing::debug!` hide-reason diagnostics
  (class + frame rect on `true -> false` transitions) plus regression tests
  `shell_host_overlay_identity_matches_only_trusted_shell_core_windows` and
  `band1_ensure_just_above_taskbar_ignores_cross_band_topmost_windows`.
- Follow-up live desktop diagnostic (`diag_start.ps1` + `RUST_LOG=info,tm_platform::win::taskbar_monitor=debug`
  on Windows 11 26H2 build `26300`) captured the exact hide trigger when Start
  opened: `hiding taskbar monitor reason="tray_missing_in_enum"`, alongside
  `Shell_TrayWnd` (`0x100DE`) promoted to `band=6` (`ZBID_IMMERSIVE_MOGO`) and
  `SearchHost.exe` `Windows.UI.Core.CoreWindow` foregrounded in `band=6`, with
  `enumCount=269, enumErr=0, trayIdx=-1, fgIdx=-1` (while `taskman`'s widget
  remained in `band=16`). `EnumWindows` (`NtUserBuildHwndList`) omits band-6
  immersive windows from non-immersive callers, so `widget_occlusion_enum_cb`
  missed `tray_hwnd` and scanned into Band 1 below the taskbar. Fixed
  `check_rect_occluded_above_taskbar` and `is_fullscreen_window_above_taskbar`
  via `is_below_band`, `occlusion_result_after_enum`, and
  `fullscreen_above_result` so lower-band windows (`wb < tb`) are skipped and a
  live `tray_hwnd` in `band > 1` omitted from `EnumWindows` is not misclassified
  as `TrayMissing`; added regression test
  `tray_in_elevated_band_ignores_lower_band_occluders_and_omission_from_enum`.

## 2026-11-15 — taskbar focus text flicker fixed cleanly via window band 16

- Confirmed why the async focus-time WinEvent repair (`6a85d20`) still showed a
  1+ frame text flash when clicking the taskbar after another window had focus:
  `Shell_TrayWnd` lives in band 1 (`ZBID_DESKTOP`, `WS_EX_TOPMOST`), so
  `win32k` synchronously moves `Shell_TrayWnd` to the top of band 1 (above an
  unowned band-1 widget) on activation before any `WINEVENT_OUTOFCONTEXT` hook
  can run. Restoring cross-thread `GWLP_HWNDPARENT` on Explorer was ruled out
  and empirically re-confirmed to block `SetWindowPos` for >3s on a hung owner.
- Implemented native band 16 (`CreateWindowInBand(..., 16)` `ZBID_GENUINE_WINDOWS`,
  verified via `GetWindowBand`, with `CreateWindowExW` band-1 fallback when
  unavailable or denied). Because band 16 sits natively above band 1 without
  ownership, `Shell_TrayWnd` activation can never overtake the widget. Added
  `is_rect_occluded_above_taskbar` (using `DWMWA_EXTENDED_FRAME_BOUNDS` with
  `GetWindowRect` fallback, triggered on `EVENT_SYSTEM_MENUPOPUPSTART..END`,
  filtered top-level `EVENT_OBJECT_SHOW..HIDE`, and foreground/location hooks)
  so overlapping menus, flyouts, tooltips (`tooltips_class32`), Start/Search,
  or `always_on_top` windows still win visually while non-overlapping or
  below-tray windows do not hide it, and anchored right-click context menus
  flush outside all 4 taskbar edges (`context_menu_anchor`).
- Follow-up refinements: added `sync_topmost_hooks` so `EVENT_OBJECT_LOCATIONCHANGE`
  also tracks already-visible background `WS_EX_TOPMOST` / elevated-band threads
  above `Shell_TrayWnd` (as well as non-child topmost windows on the foreground
  or `Shell_TrayWnd` threads) without installing a global `LOCATIONCHANGE` hook
  that would wake on mouse cursor/caret movement, so background topmost/PiP
  moves trigger overlap checks promptly even while updates are paused; made
  `elevated_band_window_stays_above_activated_tray_without_z_order_repair`
  portable across access-denied Band-16 fallback hosts and added explicit Band-1
  fallback (`band1_fallback_restores_order_when_elevated_band_disabled`) plus
  background-thread movement (`sync_topmost_hooks_tracks_background_topmost_thread_moves`)
  regression tests.
- Automated regression tests verify band-16 persistence across repeated mock
  band-1 tray activations without repair calls, Band-1 fallback recovery,
  overlap hiding/restoration under Per-Monitor V2 DPI, transparent/below-tray
  exemptions, background topmost move wakeups, and context-menu anchoring; final
  live desktop taskbar-click visual check awaits interactive user verification.

## 2026-11-15 — remaining taskbar text flash after revalidation fix

- User verification of `c0a75da` confirms the bad full-element flashing is gone,
  while text still flashes on taskbar focus. The installed build hash matched
  the new release. Passive focus callbacks saw the widget visible and above the
  tray; that sampling does not exclude a brief earlier compositor occlusion.
- The previous no-flash implementation (`59b65a2`) relied on Explorer ownership,
  which also attaches input queues. Do not silently restore that coupling.
  Stacking-only repair now runs directly in the existing out-of-context taskbar
  foreground/root event callbacks, before posting heavier refresh work. It uses
  no app/UIA state locks, rendering or additional hooks, changes only our popup,
  and never reveals a hidden widget. Native visibility is reconciled on refresh
  if a failed callback-time placement has hidden it.
- Native coverage raises a mock taskbar, repairs order before any queued refresh
  with both app/UIA mutexes held, and checks visibility reconciliation. This
  removes an avoidable delay; WinEvent delivery itself remains asynchronous, so
  the remaining text flash needs user verification.

## 2026-11-15 — taskbar revalidation still hid on main-window restore

- The root-only focus fix was insufficient. A passive desktop event capture
  confirmed two explicit hide/show cycles (about 114 and 128 ms) around opening
  TaskMan, coinciding with ReBar client reorder and native task-list location
  events away from the widget. The installed executable matched the previous
  release build, ruling out a stale executable.
- Shell creation/destruction/replacement, movesize completion, settings and
  native/accessibility control hints now revalidate instead of discarding the
  cache. During revalidation only an already visible widget retains its pixels
  and footprint, and layered-window `WS_EX_TRANSPARENT` passes clicks through.
  Confirmed results restore interaction or relocate/hide; failed/empty scans
  still clear stale data, and identity/geometry changes still hide immediately.
  Transient visual overlap is possible until revalidation completes, but input
  is not intercepted. Explorer ownership remains disabled.
- Every scan request supersedes older generations, including soft rechecks;
  an unchanged completed scan must wake the widget to restore input. Native
  regressions reproduce the captured control burst, freeze forced redraws while
  pending, and check failure, full-taskbar, recovery and geometry transitions.
  Scanner tests pin stale-result rejection and unchanged-result notification.
  The capture identifies explicit hides; frame-perfect compositor behavior still
  needs a real desktop visual check of the rebuilt executable.

## 2026-11-15 — taskbar focus flicker regression

- The input-queue isolation change introduced two deliberate hide paths on
  ordinary taskbar focus: treating root stacking/unchanged-position notifications
  as invalid occupancy, and inserting after a hidden, inaccessible predecessor.
  A native probe identified Windows' hidden `ForegroundStaging` as one such
  predecessor; it must not be used as an anchor or special-cased by class name.
- Root-window hints now recheck cached occupancy while child/control and actual
  geometry changes still invalidate it. Placement enumerates visible/uncloaked
  peers without a count cap and repairs Z-order before text layout. Explorer
  ownership remains disabled, and failed/empty UIA results still hide the widget.
- A native off-screen regression reproduces taskbar raising with a pending scan,
  asserts no visibility notifications for unchanged geometry, and verifies that
  child/geometry changes still hide and recover. Visibility transitions now emit
  debug-level diagnostics; real desktop visuals remain a manual check.

## 2026-11-15 — taskbar monitor isolation and hidden sampling

- Removed Explorer ownership from the layered popup: cross-thread Win32 ownership
  implicitly attaches input queues, even with `WS_EX_NOACTIVATE`. Placement now
  changes only the widget, follows the taskbar's immediate Z-order predecessor,
  and hides/demotes on denied positioning. Explorer restart rebinds observation
  hooks without transferring ownership.
- Visibility transitions wake app logic, restore the five-second sampler cadence
  when both surfaces hide, and request a fresh sample when the widget returns
  unless paused. Unknown UIA occupancy hides the widget; generation checks reject
  superseded scans and failed/empty results discard stale bounds.
- Added regression coverage for unowned window lifetime, visibility notifications,
  hidden/visible/paused sampling, failed/stale UIA results, and Z-order checks with
  more than 128 intervening windows. Native window tests do not establish DWM/MPO
  behavior or frame-perfect transitions in real games.

## 2026-11-10 — v0.1.24 release

- 2026-11-10: Released v0.1.24. Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for archives (Windows x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.24-windows-x86_64-setup.exe`, `taskman-v0.1.24-windows-arm64-setup.exe`), `.sha256` generated beside each, `gh release create --latest`.
  Release covers: per-file read and written byte tracking in Process Properties I/O dialog, dedicated Process Properties I/O page with inter-process (IPC) telemetry, parent process name and binary display with elevation service support, process properties title and heading process name alignment, I/O tab cleanup and files table path column, I/O graphs theming and pinned hover readout, brokered process file I/O and graceful system process fallback, and process properties file I/O attribution honesty.

## 2026-11-10 — Process Properties process name and I/O tab cleanup & files path column

- Process Properties title bar and heading name alignment:
  - Both the window title bar (`<name> (<pid>) — Process properties`) and the top heading on the General tab now name the executable image name (e.g. `explorer.exe`), rather than the process description (e.g. `Windows-Explorer`).
  - Implemented in `tm-app::tabs::details` with regression coverage in `process_properties_uses_process_name_for_title_and_heading`.
- Process Properties I/O tab cleanup:
  - Removed the Options dropdown menu button and the elevation "Protection" label along with the vertical gap between the summary counters grid and the File I/O section.
- Files table Path column and entry context menu:
  - Added dedicated "Path" column to the files table with interactive sorting (`FileSortColumn::Path`) and truncated text rendering.
  - Enabled `ScrollArea::both` for horizontal scroll capability on narrow dialog widths.
  - Right-clicking table entries offers a context menu with:
    - "Copy": copies the active label text selection if present, or the full cell text as fallback with toast confirmation.
    - "Select all": selects all text in that specific cell/entry widget.
    - "Open file location": reveals the path in Explorer with the file preselected via `open_file_location`.
  - Added unit test coverage for Path column sorting and cell context menu popup triggers.

## 2026-11-09 — Process Properties Parent Process Name and Binary with Elevation Service

- Parent process name and executable binary display on Process Properties:
  - Formatted parent process on the General tab to show both the friendly process name and the binary name alongside the PID (e.g. `Services and Controller app (services.exe) (1496)` or `Userinit Logon Application (userinit.exe) (5428) (Non-existent process)`).
  - Handles dead/terminated parent processes clearly rather than displaying a raw bare PID: when `QueryFullProcessImageNameW` in Win32 format fails with `0x8007001F` on a terminated parent (such as `userinit.exe` for `explorer.exe`), resolution automatically falls back to native NT format (`PROCESS_NAME_FORMAT(1)`) on the open handle and `etw_dos_path` translation, and checks `GetExitCodeProcess != STILL_ACTIVE` (259) to accurately discover the binary name and mark it as terminated.
  - Added an in-session bounded process history cache (`process_history_cache`) to `TaskManApp` to retain process names and display labels even if handles are completely closed.
  - Implemented `format_parent_process` in `tm-app::tabs::details` with thorough unit tests covering all permutations of display name, binary name, PID, and live/terminated state.
- Brokered parent process resolution for elevated processes and services via elevation service:
  - Added `ProcessParentInfo` to `ProcessSecurityInfo` in `tm-platform::win::process_ops` and bumped core service protocol to v11 (`PROTOCOL_VERSION = 11`).
  - Evaluated in `query_process_parent_info` via `NtQueryInformationProcess(ProcessBasicInformation)` to read `InheritedFromUniqueProcessId`, then `resolve_parent_process_info` to open the parent process with `PROCESS_QUERY_LIMITED_INFORMATION`, query `QueryFullProcessImageNameW`, and extract image name, version description, and path.
  - Thanks to the LocalSystem elevation service with `SeDebugPrivilege`, this succeeds for all processes (including elevated ones, protected processes, and system services in any session) without requiring an elevated GUI token.
  - Non-elevated local fallback uses `image_path::of_pid` (`NtQuerySystemInformation(SystemProcessIdInformation)`) to inspect parent process image paths without requiring handles.
  - Added `parent_pid_of` to `CpuLoadSampler` extracting `InheritedFromUniqueProcessId` directly from `SYSTEM_PROCESS_INFORMATION`, providing kernel-table fallback for `ProcessEntry::ppid` in `sampler.rs` so parent PIDs are never omitted.

## 2026-11-09 — Brokered Process File I/O and System/Protected fallback

- Added protocol v10 `ProcessFileIo` endpoint to core elevation service:
  - Added `BrokerRequest::ProcessFileIo` and `BrokerValue::ProcessFileIo` with exact creation-identity verification (`expected_start_epoch_s`).
  - Wire response capped at `MAX_FILES_PER_RESPONSE` (1024) and checked against `MAX_RESPONSE_BYTES` (512 KiB). Excess file entries track their read/write bytes into `omitted_read_bytes` and mark `handles_complete = false`.
  - Routed `BrokeredActions::list_process_file_io` through the authenticated LocalSystem elevation service, enabling unelevated GUIs to inspect file I/O for services (such as `green-curve`) and elevated processes.
- Graceful access-denied fallback for System (PID 4) and Protected (PPL) processes:
  - When handle duplication (`PROCESS_DUP_HANDLE`) fails with `ERROR_ACCESS_DENIED` or for PID <= 4, falls back to reading process-level kernel `IO_COUNTERS` via `PROCESS_QUERY_LIMITED_INFORMATION` or `SystemProcessInformation` without failing with a platform error.
  - UI renders `PropIoFilesUnavailable` ("File information unavailable") when `handles_complete == false` and file list is empty, preserving the product invariant that unavailable telemetry never errors or fabricates zeros.

## 2026-11-09 — Process Properties I/O per-file attribution honesty and accuracy

- Root-cause corrections for per-file attribution in the Process Properties I/O dialog:
  - Eliminated false byte counts where write-only file handles on existing files previously fabricated their entire file size as written bytes (`file_size.unwrap_or(0)`). Write-only handles now accurately attribute only observed file pointer movement (`current_pos`), reporting zero if idle.
  - Eliminated double-counting where handles with simultaneous read and write permissions (`FILE_READ_DATA | FILE_WRITE_DATA`) duplicated their seek pointer into both read and write columns. Handles with joint permissions now report unallocated read/write values (`None`) instead of fabricating a guess.
  - Replaced raw `Vec<ProcessFileIo>` in `PlatformActions::list_process_file_io` with `ProcessFileIoSnapshot`, which carries process-level kernel `IO_COUNTERS` (`ReadTransferCount`, `WriteTransferCount`) alongside open file handles.
  - Clarified UI telemetry: added header tooltip and non-file I/O notice explaining that the graphs and counters above reflect total kernel process I/O (which includes network sockets, named pipes, IPC, and closed temporary files), while the table below displays active disk file handles.

## 2026-11-09 — Process Properties I/O per-file read/written tracking and sorting

- Added per-file read and written byte tracking and interactive sorting to Process Properties I/O dialog:
  - Enumerates open handles for the inspected process via `NtQueryInformationProcess(51)` (`ProcessHandleInformation`).
  - Safely filters disk files (`GetFileType == FILE_TYPE_DISK`), strictly avoiding named pipes, sockets, and character devices that could block.
  - Queries normalized file paths (`GetFinalPathNameByHandleW` with verbatim prefix stripping), current file positions (`SetFilePointerEx`), file sizes (`GetFileInformationByHandleEx(FileStandardInfo)`), and granted read/write access rights.
  - Groups handles by path, tracking exact read and written byte positions and accumulating delta movements while the dialog is open. Files whose handles are subsequently closed retain their recorded read and written byte totals with `(closed)` annotation.
  - Table located directly below the I/O graphs and summary counters in the vertical scroll view.
  - Interactive clickable column headers to sort by:
    - Written most (`write_bytes` descending/ascending)
    - Read from most (`read_bytes` descending/ascending)
    - Total I/O (`total_bytes` descending/ascending)
    - File size (`file_size` descending/ascending)
    - File name (alphabetical ascending/descending)
    Active sort column is indicated with `▲` / `▼` sort direction glyphs.
  - Filter search box with instant clear (`✖`) button to search across file names and paths.
  - Context menu on file rows: "Open file location" (`open_file_location`), "Copy path", and "File properties".
  - Cross-platform trait support via `PlatformActions::list_process_file_io` with Linux `/proc/<pid>/fd` & `/proc/<pid>/fdinfo` implementation.

## 2026-11-09 — Process Properties I/O page theming and pinned hover tooltip

- Aligned Process Properties I/O graphs with the Performance page disk theming:
  - Replaced retro green-on-black GroupBox canvases (`#000700` fill with `#003000` grid and neon `#00ff00` text) with modern `chart_multi` widgets matching the rest of the application.
  - Themed sunken card surfaces (`pal.card_bg_sunken` to provide clean visual contrast against the modal dialog window fill), subtle gridlines (`pal.chart_grid`), and border frames (`pal.stroke`) adaptive to dark and light modes.
  - Themed series traces and translucent fills: Read using `pal.disk_graph` (green), Write using `pal.disk_write_graph` (amber), and Inter-Process / Other using `pal.network_send_graph` (teal).
  - Modern caption row above each chart indicating series title and current transfer rate / delta on the left and vertical scale maximum on the right.
  - Hover readout tooltips now appear directly anchored at the cursor pointer on the tooltip layer with color swatches and age headers, remaining pinned to the hovered sample timestamp across rolling graph updates until the pointer moves.
  - In the "Disk & Inter-Process I/O" table, bounded column widths with right-to-left label allocation were applied to value cells across all three metric columns, fixing an issue where the trailing "Other (IPC)" column expanded across the remaining dialog width and pushed values to the far right window border.

## 2026-11-08 — Process Properties I/O page with inter-process (IPC) telemetry

- Added Process Hacker / System Informer style I/O tab to Process Properties dialog:
  - Rolling history graphs for Read (yellow trace), Write (purple trace), and Inter-Process (IPC / Other, cyan trace) I/O.
  - Pixel-snapped hairlines, dark canvas background (`#000700`), fine green gridlines (`#003000`), live rate/delta overlays (`R: 0`, `W: 0`, `O: 0` in bright green `#00ff00`), and cursor hover tooltips showing sample age and formatted byte values.
  - Comprehensive "Disk & Inter-Process I/O" table breaking down cumulative operation counts (Reads, Writes, Other), cumulative transfer bytes, interval deltas, and current transfer rates.
  - Inter-process I/O extraction: `read_raw_io_counters` in `crates/tm-platform/src/win/cpu_load.rs` reads all six 64-bit integers from the kernel table's `IO_COUNTERS` block (`ReadOperationCount`, `WriteOperationCount`, `OtherOperationCount`, `ReadTransferCount`, `WriteTransferCount`, `OtherTransferCount`), reporting non-disk I/O (named pipes, ALPC, device controls/IOCTLs, and sockets) across all processes (including protected and elevated system processes).
  - Populated `ProcessEntry` fields: `io_other_bps`, `io_other_total`, `io_read_ops`, `io_write_ops`, `io_other_ops`, `io_read_bytes_delta`, `io_write_bytes_delta`, `io_other_bytes_delta`, `io_read_ops_delta`, `io_write_ops_delta`, `io_other_ops_delta`.
  - Added localized strings for I/O page components (`TabIo`, `PropIo*`).
  - Added Options menu with graph customization (toggle IPC graph, switch between rate and delta units, clear history) and process protection status display.

## 2026-11-03 — process command-line hover, batch dumps, v0.1.23 release

- 2026-11-03: Released v0.1.23. Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for archives (Windows x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.23-windows-x86_64-setup.exe`, `taskman-v0.1.23-windows-arm64-setup.exe`), `.sha256` generated beside each, `gh release create --latest`.
  Release covers: batch memory dump creation for multi-selections with progress modal and cancellation, reliable command-line tooltips for all concrete processes on Processes and Details tabs with fallback to executable path/name, Unicode dot leader normalization and Segoe UI Symbol system fallback font for Battle.net, right-click text selection preservation and Copy/Select all context menus in Process Properties, hotkey restoration and cursor unclip over fullscreen 3D games, search bar focus synchronization on restore/activation, Win11 TCP listener state handling, and metric-column tooltip containment.

## 2026-11-02 — Battle.net dot rendering / symbol font fallback & process properties text selection context menu

- Fixed Battle.net name rendering (`Battle.net` showing placeholder box `▢`):
  Blizzard's `Battle.net.exe` PE `FileDescription` metadata uses Unicode ONE DOT LEADER (`\u{2024}`)
  rather than an ASCII period (`.`), mimicking a dot while avoiding chat/url auto-linking in legacy
  protocols. Windows 11's `Segoe UI Variable` lacks U+2024 (and many symbols/punctuation glyphs).
  Fix:
  1. `crates/tm-platform/src/win/version.rs`: `clean_version_string` maps U+2024 to standard `.` so
     process display names render, search (via keyboard `.`), Bing online search, and clipboard copies work.
  2. `crates/tm-ui/src/fonts.rs`: loaded `C:\Windows\Fonts\seguisym.ttf` (Segoe UI Symbol) and Noto Sans
     Symbols as fallback fonts in `FontFamily::Proportional` and `FontFamily::Monospace`, matching
     Windows' DirectWrite system linking and ensuring missing symbols/math/punctuation render properly.
- Fixed process properties text selection discard and added context menu (Copy / Select all):
  When selecting text across labels and property rows in the Process Properties dialog with the left mouse
  button, right-clicking previously collapsed the selection because egui's `text_cursor_state.rs` checked
  `any_pressed()`.
  Fix:
  1. `vendor/egui`: `text_cursor_state.rs` and `label_text_selection.rs` only allow primary button presses
     to start drags or reposition the cursor. Secondary (right) clicks preserve the active selection.
     Deselection only occurs on primary clicks outside labels and when no context menu popup is open.
     Added `LabelSelectionState::active_selection(ctx)` and `select_all_in_widget(ctx, layer, id)`.
     Documented in `vendor/egui/TASKMAN-FORK.md` § 8.
  2. `crates/tm-app/src/tabs/details.rs`: added `selectable_text_context_menu` to `property_row` and header
     labels in the Process Properties dialog. Offers "Copy" (copying the active selection if present, or
     the full property value as fallback with toast feedback) and "Select all" (selecting all text in that
     property row). Added `K::Copy` ("Kopieren" / "Copy") to `i18n.rs`.

## 2026-11-02 — hotkey foreground activation and cursor unclip over fullscreen 3D games

- Fixed input and mouse confinement over fullscreen/borderless games when restoring from minimized:
  When TaskMan was evoked via Ctrl+Shift+Esc while minimized to the taskbar and a game (such as DOOM Eternal)
  held focus, TaskMan's window restored visually on top, but mouse clicks and keyboard input went directly
  to the underlying game and the mouse cursor was trapped inside the game window.
  Root cause: (1) Windows restricts `SetForegroundWindow` so that the calling thread alone having attached
  input queues is not sufficient if the target window belongs to a separate thread; the target window's UI
  thread must also share input rights with the foreground thread during activation; (2) `AttachThreadInput`
  detached immediately before Windows completed the asynchronous `WM_ACTIVATE` transfer; (3) 3D games
  confine the cursor with `ClipCursor`, which Windows does not automatically reset when a background window
  is brought forward.
  Fix in `window_chrome.rs`: `force_foreground_attached` now attaches both the worker and target threads to
  the foreground thread, calls `SetForegroundWindow`, polls `GetForegroundWindow() == target` with bounded
  timeout (60ms max) while pumping worker messages, detaches both queues, and calls `ClipCursor(None)`.
  `sync_foreground_focus`, `activate_owned`, and `activate_foreign` also ensure cursor clipping is cleared.

## 2026-11-02 — multi-process crash dump creation and batch folder export

- Implemented multi-process dump generation when multiple rows are selected:
  Context menus in both Processes and Details tabs now dynamic-label `Create dump file (N)`
  for multi-selection. Single-target continues to use standard `rfd::FileDialog::save_file()`;
  multi-target selection (and aggregate group rows with multiple member processes) prompts
  for a destination directory using `rfd::FileDialog::pick_folder()`.
- Sequential execution and batch progress tracking: Process dumps are processed sequentially
  to prevent heavy disk I/O thrashing and memory pressure. `ActiveDumpTargetInfo` tracks
  current item index (`1..N`), target PID, process name, destination path, and memory estimate.
- Progress dialog shows overall progress (`Create dump file (i/N)`, header badge `[i/N]`),
  per-file throughput (MB/s) and byte counts, status indicator, and cooperative cancellation
  that halts the entire batch immediately and cleans up partial dumps.
- Added localized strings for folder picking, batch progress, and batch completion summaries.

## 2026-11-02 — bug fixes: Win11 TCP listener states, row tooltip scoping, kernel timestamp tolerance, app history core scaling

- Fixed Windows 11 TCP listener state reporting and remote peer placeholder handling:
  On modern Windows 11 builds (build 26100+), `GetExtendedTcpTable` with `TCP_TABLE_OWNER_PID_ALL`
  returns `dwState = 0` for TCP listening sockets. `actions.rs` now maps `0 | 2 => TcpState::Listen`.
  In `win/process_connections.rs`, `remote_of` additionally filters out zero remote ports and
  unspecified IP placeholders (`0.0.0.0:0`, `[::]:0`) so listeners never present dummy remote
  endpoints as active peers.
- Fixed process and details row tooltip hijacking: `processes.rs` and `details.rs` previously
  attached fallback command-line hover tooltips across the entire row response, causing hover
  over metric cells (CPU, Memory, Disk, Network) to pop up huge command-line strings that obscured
  the values. The tooltip is now strictly scoped to hover over the Name and Command Line columns.
- Harmonized 1-second process creation timestamp tolerance across `CpuLoadAccountant`:
  `is_process_live` and `is_suspended` already tolerated 1s skew between `sysinfo` process creation
  times and native `NtQuerySystemInformation` kernel tables, but `base_priority`, `session_id_of`,
  `working_set_of`, `working_set_private_of`, `peak_working_set_of`, `commit_of`, `handle_count_of`,
  and `thread_count_of` demanded strict equality (`!= Some(expected)`), causing intermittent telemetry
  drops on sub-second boundary differences. Replaced with `matches_start_epoch`.
- Fixed App History fallback CPU time accumulation: when `cpu_time_s` is absent and `app_history.rs`
  falls back to computing CPU seconds from `p.cpu_pct`, it now multiplies by `snap.cpu.logical_count`,
  restoring correct core execution seconds from the system-normalized percentage.

## 2026-10-26 — sampled module execution, protected modules, thread search

- 2026-10-26: Released v0.1.22 (tag on `efc366f`, the bump commit). Followed
  `build.md` §Publishing path: `--check` + `--audit` green, stable clippy
  green, bump pushed on main, `build.py --all-targets` for archives (Windows
  x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.22-windows-x86_64-setup.exe`,
  `taskman-v0.1.22-windows-arm64-setup.exe`), `.sha256` generated beside each,
  `gh release create --latest` with target `efc366f0f2a6f09c6d5de1ece0c7a084d3c5f8f1`.
  Release covers: thread live search in Process Properties, code-sample execution
  evidence and protected-process module inventory in Modules, privileged thread
  start addresses via LocalSystem core service (protocol v9), process command-line
  tooltips on hover, thread and module activity reporting enhancements, and fixes for
  false activity, tooltip positioning, and CI runner account canonicalization.
  Verified packaged archives: Windows zip binaries pass `--selfcheck` (`taskman.exe`
  with `--mock`, `taskman-service.exe` reporting protocol v9), setup payloads verify
  cleanly, and the Linux musl binary passes real `--selfcheck` under WSL.

- The Modules page gained on-demand sampled instruction-pointer attribution
  (`profile_etw.rs`, protocol v9 `ProcessModuleCodeSamples`) so injected hooks
  such as RTSS can show executing code independently of origin threads.
  Samples are page-bucketed against exact process module ranges; ETW loss,
  unknown loss, missing target threads, decode failure, and page-budget
  overflow remain explicit unavailable/lower-bound states. The sampled-profile
  MOF type is read from `EVENT_DESCRIPTOR.Opcode` (46), not the manifest-only
  `Id`, and a regression test pins that routing. The first elevated live probe
  failed to enable `SystemProfileProviderGuid` with
  `ERROR_PRIVILEGE_NOT_HELD` (1314); the session now explicitly enables
  `SeSystemProfilePrivilege` before `StartTrace` and provider enablement. A
  rerun decoded 448 real profile records with zero reported loss and
  attributed samples to the target process.
- Protected module inventory now falls back to a LocalSystem
  `SYSTEM_PROCESS_KW_LOADER` session (`module_etw.rs`) when ToolHelp/PEB access
  is denied, covering targets such as `csrss.exe`. The decoder accepts the
  load-only v0 layout (using its event-header PID) and the compact v1/full
  v2/v3 layouts used on current Windows; unknown versions fail closed.
  Non-target records are filtered before path decoding, because decoding every
  system-wide path delayed the rundown. Records are converted from NT device
  paths and exposed only after the initial rundown settles with no target
  decode failure and a queryable zero ETW loss count. A fresh
  handle-free creation-time query fixes the first fallback request: it had
  incorrectly reused the CPU accountant's first `sample()` call, which always
  returns `None` before a delta window exists. The demand-only loader session
  now uses the larger system-provider buffer set because its initial
  system-wide `DCStart` burst can exceed the sparse session ceiling. An
  elevated live probe returned the complete 23-module `csrss.exe` list,
  including `ntdll.dll`.
- The Threads page now has the Modules-style live filter, matching decimal/hex
  TIDs, hex start addresses, module name/path, `module+offset`, priority, state,
  activity, CPU percentage, and CPU time. The filter test builds its text
  through the production `view_for` path rather than duplicating that string.
- Profile and protected-module sessions have fixed crash-recoverable names,
  idle watchdogs, frame/entry bounds, and explicit normal-shutdown teardown.
  The live ETW probes are compiled and run as ignored diagnostics. The medium
  shell proves the privilege boundary; both the elevated App-role probes and
  the installed LocalSystem service-role code-sample probe pass.

- 2026-10-26 (user report — Code samples unavailable for every process):
  the live broker request failed deterministically with
  `StartTrace → ERROR_PRIVILEGE_NOT_HELD (1314)`. The service token is
  LocalSystem, but its SCM `RequiredPrivileges` whitelist contained only
  `SeDebugPrivilege`; a whitelist strips every unspecified privilege, so
  `SeSystemProfilePrivilege` was absent and could not be enabled at runtime.
  Added `SeSystemProfilePrivilege` to the installed service contract and
  preserved exact ETW startup failures through the broker/UI instead of
  collapsing them to generic `None`. The new installed-path
  `--selfcheck-code-samples` probe then decoded 13,446 real profile records,
  attributed 979 samples to its workload process, and matched 971 to modules.

- 2026-10-26 (user report — RTSS overlay module has zero threads): the user
  observed `rtsshooks64.dll` loaded into `csrt8x8.exe` with an active D3D11
  overlay but a zero module thread count. This is correct under the Modules
  page's contract, not missing collection: it counts threads whose START
  address lies inside the module. RTSS hooks execute on existing game/render
  threads, and injection helper threads start in loader routines rather than
  the injected DLL. The UI wording had invited the wrong interpretation, so
  the columns now read "Threads started here" and "Started-thread activity";
  the no-origin-thread state says "None started here" and the page/tooltips
  explicitly explain injected hooks and overlays. A named regression test
  keeps a running render thread from being mistaken for an origin thread of
  the hook DLL. The gap for sampled executing-module evidence is closed by
  the profile/v9 work above; exact CPU-time attribution remains out of scope.

- 2026-10-26 (user report — blank Task Manager thread start addresses): the
  installed, unelevated GUI showed every `taskmgr.exe` thread with "—" in
  Start address even though TaskmanCore was running. Root cause: the page got
  its handle-free thread snapshot locally, but attempted the handle-derived
  start address and cycle counter only with the GUI token; opening an elevated
  process's threads was denied, and the active broker was never asked. Added
  protocol-v8 `ProcessThreadDetails`, a bounded read-only request that retries
  the per-thread handles as LocalSystem and returns only TID, thread creation
  time, start address, and cycles. The GUI fills only evidence whose TID and
  thread creation time match its snapshot, so TID reuse cannot cross values.
  The ordinary local fields remain the fallback when the service is absent or
  older. Also enabled SeDebugPrivilege best-effort in the thread collector,
  switched Start-address sorting to numeric address order, and made remaining
  partial records explicit above the table. Regression tests cover exact
  process identity, wire shape, the 512 KiB bound, creation-matched merge,
  numeric sort, and the existing live local thread collector.

- 2026-10-26 (Process Properties activity audit): two false-positive paths in
  thread activity were removed. `Ready`, `Standby`, and `DeferredReady` were
  treated as if the thread had run, and any counter advance after a long
  sampling gap was labelled as a run “now.” The tracker now uses only
  `Running` as current-execution evidence; counter deltas produce `Recent`
  inside a continuous window; a gap with activity restarts `Observing`; and
  unchanged counters across a gap retain valid idle evidence. The Threads
  page now shows cumulative CPU time, current/average CPU, sample freshness,
  and separate running/recent/idle/observing counts. The Modules page was
  renamed to **origin-thread activity** and distinguishes no own threads,
  missing start addresses, loading, and unavailable thread evidence instead
  of presenting a module-wide dormant/active claim. Module and thread sample
  ages are shown separately. Deterministic regression tests cover runnable
  states, long-gap activity, long-gap inactivity, cumulative CPU, and the
  module evidence reasons.

- 2026-10-22: CI quality gate failure in `windows_core_processes_report_their_owning_account`.
  Root cause: `windows_core_processes_report_their_owning_account` failed in CI on
  `csrss.exe` with `left: "runnervmuzpk7$"` vs `right: "SYSTEM"`. In elevated test
  environments (such as GitHub Actions runners on Windows Server 2025), `sysinfo`'s
  `Users::new_with_refreshed_list()` enumerates LSA logon sessions via
  `LsaEnumerateLogonSessions` and `LsaGetLogonSessionData`. Because sysinfo's internal
  `Sid::account_name()` calls `LookupAccountSidW` with a null domain buffer, it fails
  with `ERROR_INSUFFICIENT_BUFFER` whenever the account has a referenced domain (`NT AUTHORITY`),
  falling back to `data.UserName` from the logon session. For the LocalSystem session (`S-1-5-18`),
  the logon session user name is the machine account (`<COMPUTERNAME>$`). In TaskMan's
  `Sampler`, `build_user_map` previously accepted the raw username from `sysinfo::Users`,
  populating `user_names` with `S-1-5-18 => "<COMPUTERNAME>$"`, which bypassed TaskMan's
  internal well-known SID canonicalization. Fix: updated `build_user_map` to pre-seed
  well-known accounts (`S-1-5-18` -> `SYSTEM`, `S-1-5-19` -> `LOCAL SERVICE`, etc.),
  canonicalize accounts by SID using `process_ops::well_known_sid_name` / `account_name_of_sid_string`,
  map any machine accounts ending with `$` to `SYSTEM`, and populate `entry.user_sid` directly.
  Added regression coverage in `sampler::tests` and `process_ops::tests`. Verified full
  gate (`python build.py --check`) and stable clippy.

- 2026-10-21: CI quality gate failure in `service_catalog_discovers_active_services`.
  Root cause: `process_ops::tests::service_catalog_discovers_active_services`
  asserted exact equality (`resolved.eq_ignore_ascii_case(cmdline)`) between the
  unified command line `command_line_of(pid)` and SCM's `catalog.command_lines_by_pid`.
  In elevated test environments (such as GitHub Actions CI runners),
  `command_line_of` queries the live PEB via `NtQueryInformationProcess`. For
  per-user svchost services (e.g. `UdkUserSvc`, `cbdhsvc`), Windows dynamically
  appends `-s <service>` at process spawn time, whereas SCM's static `lpBinaryPathName`
  only specifies `svchost.exe -k <group>`. Because `catalog.command_lines_by_pid` is
  a `HashMap`, test runs randomly picked different svchosts, causing intermittent CI
  failures whenever a per-user svchost was chosen first. Fix: updated the test to
  check all active svchosts, verifying that each resolves via SCM and that the live
  command line either matches or extends the base service command line (handling
  unquoted and quoted executables). Falsified the earlier "timing-sensitive" assumption
  in `known-debt.md`. Verified full quality gate (`python build.py --check`) and
  stable clippy cleanly pass.

- 2026-10-21: Released v0.1.21 (tag on `b1ccbc6`, the bump commit). Followed
  `build.md` §Publishing path: `--check` + `--audit` green, stable clippy
  green, bump pushed on main, `build.py --all-targets` for archives (Windows
  x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.21-windows-x86_64-setup.exe`,
  `taskman-v0.1.21-windows-arm64-setup.exe`), `.sha256` generated beside each,
  `gh release create --latest` with target `b1ccbc6fae29921303bbc9b746bd3b2666241d14`.
  Release covers: Process Properties pages (Threads, Network endpoints, Services,
  and integrated Modules view), dormant thread/module indicators, priority/affinity
  context actions on Processes tab, physical disk grouping in Performance cards (core
  service protocol v7), and extensive hotkey, keyboard focus, and telemetry accuracy fixes.
  Verified packaged archives: Windows zip binaries pass `--selfcheck` (`taskman.exe`
  with `--mock`, `taskman-service.exe` reporting protocol v7), setup payloads verify
  cleanly, and the Linux musl binary passes real `--selfcheck` under WSL.

- 2026-10-21 (focus after ANY dialog — real root cause): the menu-owner
  fix below was necessary but not sufficient; the user still saw no focus
  after Process Properties, and the same after End process via Delete. Two
  egui behaviors, both read in `vendor/egui` (context.rs `create_widget`,
  memory `Focus::end_pass`): (1) `allows_interaction` uses the PREVIOUS
  frame's top modal layer, and `create_widget` surrenders focus for any
  widget not allowed to interact — so the immediate `request_focus` on close
  was dropped the very next frame, for every modal dialog; (2) the page is
  drawn `ui.disable()`d in the frame a dialog opens, BEFORE the dialog's
  first-frame `capture_focus`, so the list had already lost focus (capture
  = None). Fix: `restore_focus` parks the target, `begin_frame_focus` at the
  top of `TaskManApp::ui` applies it when `allows_interaction(target
  layer)`, and records frame-start focus for `capture_focus`. The F1 help
  overlay's own hand-back now uses `restore_focus` too. Test
  `closing_a_modal_dialog_gives_the_list_its_focus_back` fails on each half
  of the old behavior; `capture_and_restore_focus_round_trip` rewritten for
  the parked contract (it had pinned the immediate semantics). Lesson: the
  earlier test only checked the captured id, not focus after close. User
  confirmed on the installed build: Delete works right after closing.
- 2026-10-21 (focus after menu dialogs): user report — after closing
  Process Properties, Delete did nothing until the row was clicked. Root
  cause (pre-existing, every dialog opened from a context menu): clicking
  the menu entry makes the focused table body surrender focus (egui drops
  focus on a click outside the widget), so the dialog's first-frame
  `capture_focus` saw `None`; a keyboard-chosen entry was captured instead
  and is dead once the menu closes. `capture_focus` now prefers
  `menu::pending_return_focus` (the owner the menu recorded on open).
  Pinned by `a_dialog_opened_from_a_context_menu_returns_focus_to_the_list`
  (real pointer events; fails with `Some(None)` on the old capture).
- 2026-10-21 (live properties pages): user asked why the module list
  needed a Refresh button — it loaded once. Modules and Services now refresh
  at the update speed like Threads/Network, Paused freezes them, and F5 works
  inside Process Properties (it was dead there: `route_global_keyboard`
  returns while a modal is open). Main-page "Refresh now (F5)" menu entries
  stay: native TM parity and the only sample while Paused. Scroll anchoring
  added to all four live tables.
- 2026-10-21 (dialog buttons): user report — the primary button of every
  two-button confirmation was accent-FILLED with a white focus ring (leftover
  theming). `dialog_button_row` and `_mirror` now share `dialog_row_button`:
  both buttons plain, the Enter default outlined in accent. These two rows
  were the only accent-filled buttons in the tree (checked by grep). Pinned
  by `dialog_rows_outline_the_default_and_never_fill_it` (inspects the
  painted shapes; fails on the old fill).
- 2026-10-21 (Process Properties pages): Processes context menu gained
  Priority/Set affinity (shared `details::priority_submenu` /
  `open_affinity_dialog`; group rows act on all members). Modules moved from
  its own dialog into Process Properties; new Threads, Network and Services
  pages. Finding: on build 26300 an unelevated
  `SystemExtendedProcessInformation` query returns every thread with
  `StartAddress`, `StackBase`, `StackLimit` and `Win32StartAddress` = 0 (only
  `TebBase` survives) — caught by the live test
  `live_table_lists_this_process_threads_and_parked_threads_stay_still`;
  start addresses now come from a per-thread handle. Dormancy evidence is
  context switches + CPU time + cycles + on-CPU state (a spinning thread can
  keep its processor without a context switch). GUI not verified by the
  agent (a debug launch hands off to the running instance); the user
  confirmed the pages visually the same day.
- 2026-10-21 (follow-up): hotkey over DOOM worked with TaskMan in the tray
  but not with its window minimized. The log showed every press answered by
  the hook within 0-110 ms, so delivery was fine; the window is band 16 and
  topmost (probed live), so z-order was not it either. Root cause: the
  worker's attached (privileged) `SetForegroundWindow` ran right after waking
  the UI, i.e. on the still-minimized window, which Windows activates without
  restoring; the UI's `SW_RESTORE` + activation afterwards is unprivileged and
  cannot take the foreground back over a fullscreen game. Fix:
  `force_foreground_attached` refuses iconic targets (returns bool now) and
  `serve_press` activates again after the UI's confirmation, when the window
  is restored; the per-press log gains `activated`, `in_front`, `minimized`.
  Also fixed a flaky `moving_to_the_head_leaves_exactly_one_hook`: it read
  the hook bookkeeping from another thread mid-step; steps are now published
  only when complete (40/40 runs). Regression test
  `a_minimized_window_is_never_activated` (invisible WS_MINIMIZE window;
  fails without the check). Awaiting the user's in-game confirmation.
- 2026-10-21: Ctrl+Shift+Esc dead in DOOM Eternal (user report: the hotkey
  did nothing, no window even in the background), then generalized to hotkey
  reliability. Root cause, verified by disassembling `DOOMEternalx64vk.exe`
  (read-only, imports + the hook callback): the cvar `win_notaskkeys`
  ("disable windows task keys") installs a `WH_KEYBOARD_LL` hook once at
  startup, with no focus check, that returns 1 without `CallNextHookEx` for
  Escape while Ctrl is held (meant for Ctrl+Esc), Alt+Esc, Alt+Tab and both
  Win keys. Newest hook runs first, TaskMan's dates from logon, so Escape
  never reached it — nor Explorer. (The same toggle can also write
  `HKCU\...\Policies\System\DisableTaskMgr`, but its only caller passes 0;
  value absent on this machine.) Ctrl+Alt+Del is unaffected (SAS cannot be
  hooked). Fixes in `hotkey_hook.rs`: (1) on the keydown completing a fresh
  Ctrl+Shift chord the callback re-installs the hook at the head of the
  chain and the loop retires the old copy (`begin_move_to_front` /
  `WM_RETIRE_HOOK`) — race-free because the modifiers are earlier events;
  (2) every launch hand-off re-installs (`request_move_to_front` from the
  show listener), healing a silently dropped hook; (3) the worker now waits
  for the UI's confirmation (`notify_shown`) in the handshake's stages —
  since 2026-09-23 it cleared `WORKER_BUSY` right after raising, so a wedged
  UI made every press vanish despite the module docs promising
  pass-through. A provable stall sets `UI_STALLED` (combo passes to
  Explorer until the UI shows a window) and starts `--instance-unresponsive`.
  New diagnostics: one info line per served press, one per launch hand-off
  (the launcher's own log never reaches the file: file logging attaches
  after the first frame, which a handed-off launch never draws). Tests:
  `only_a_fresh_ctrl_shift_chord_moves_the_hook`,
  `moving_to_the_head_leaves_exactly_one_hook` (real hook, no injected input;
  mutation-checked: fails when the superseded copy is not removed),
  `an_unanswered_press_lets_the_combo_through_until_the_ui_answers`,
  `a_confirmed_show_or_a_stop_ends_the_wait_at_once`. Not verifiable
  headlessly: the chain order itself and the raise over DOOM — needs a
  manual check in-game.
- 2026-10-21: GPU row/total mismatch + search-box focus visuals (user report:
  a process at 100 % GPU under a 1 % Processes header; search box sometimes
  without blue frame/caret while selected).
  GPU root cause: PDH publishes engine instances for the software Microsoft
  Basic Render Driver (17 lowercase `3d` engines on its own LUID); a WARP/
  headless test runner pinned them at 100 % while `filter_adapters` keeps that
  adapter out of `snap.gpus` (header, Performance page). `process_gpu_view`
  counted every LUID. Fix (`gpu.rs`, `sampler.rs`): per-process view covers
  only the merged adapters; engine load = SUM of per-process shares per
  physical engine (verified live: several pids share one engine instance),
  adapter = busiest engine; `ProcessEntry::gpu_engines` + `GpuGroupLoad`
  (tm-core) aggregate family/user rows per engine; App roots sort by their
  displayed values (the old sort used a subtree sum incl. foreign-category
  descendants); the DXGI cache keeps software adapters so their LUID no longer
  forces a 30 s re-enumeration; engine label uses `GpuInfo::id`.
  Search root causes: (A) the panel replaced the TextEdit's focus-lock filter
  with Tab-only (since 96cd777), so Left/Right fell through to egui's spatial
  focus move — now `SEARCH_FOCUS_FILTER` keeps the arrows; (C) the caret blink
  restarted only on click/edit, so keyboard focus or window activation could
  hide it up to 0.5 s — egui fork #7 restarts it when the caret starts
  showing. Not changed (no evidence): a winit/OS window-focus desync would also
  hide ring and caret (`Response::has_focus` needs `RawInput::focused`); if the
  report persists with typing working, add change-only focus logging first.
  Regression tests: `engine_load_is_the_sum_of_every_process_share`,
  `process_view_covers_only_the_merged_adapters`,
  `process_view_labels_by_adapter_and_shares_engine_ids`, `gpu_group_load_*`,
  `family_gpu_is_the_busiest_engine_and_sorts_as_shown`,
  `session_gpu_is_the_busiest_engine_not_the_sum`,
  `arrows_keep_focus_in_the_search_field`,
  `search_caret_shows_as_soon_as_the_field_gets_the_keyboard`.
  Follow-ups from a read-only row-vs-total audit — status after the same
  day's follow-up pass (`43c5212`, `c86b7a2`): DONE — per-disk Disk active
  time + carried shares + one card per physical disk (protocol v7); DPC+ISR
  from the core records; held pseudo-rows show current values; network
  header = busiest adapter/direction; loopback excluded; mock CPU total.
  Deliberately left (see `known-debt.md` § Row/total audit leftovers): >64-LP
  processor groups, startup impact attribution, Disk I/O column semantics.
  Original list:
  - Verified: per-process disk active time is a share of service time summed
    over ALL disks scaled by the BUSIEST disk's active % (`disk_active_pct`,
    `DiskNumber` never decoded), so a process saturating a slow disk can read
    a few percent; carried-forward rows (`carry_process_disk`, window < 100 ms)
    keep an absolute % instead of a share of the current total.
  - Reported, not yet verified: DPC time lands in "Terminated processes"
    (only `% Interrupt Time` is subtracted); pseudo-rows keep a stale % during
    their 4-tick decay hold; CPU capacity covers processor group 0 only on
    >64-LP machines; network header sums adapters and recv+sent against a
    one-way link speed; per-process network includes loopback; Performance
    disk cards are per volume, not per physical disk; startup impact charges
    every instance of a shared image.

- 2026-10-06: Released v0.1.20 (tag on `6e8e472`, the bump commit). Followed
  `build.md` §Publishing path: `--check` + `--audit` green, stable clippy
  green, bump pushed on main, `build.py --all-targets` for archives (Windows
  x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.20-windows-x86_64-setup.exe`,
  `taskman-v0.1.20-windows-arm64-setup.exe`), `.sha256` generated beside each,
  `gh release create --latest` with target `6e8e472f6c15c9c3f43aa25460e65a431f5e2a2a`.
  Release covers: loading real application executable icons on the App History
  tab instead of a placeholder window icon, and persisting executable path metadata
  in `app-history.json`.

- 2026-10-06: Missing application icons on App History page (user report: "bug: we don't
  load app icons on app history page (the only affected place?)").
  Audited all tabs/dialogs: App History was indeed the only affected place (Processes,
  Details, Startup, and Users all resolve icons via `shared.icons.get(...)`, Services
  uses `Icon::Properties`, and Modules has no icon column).
  Root cause: `crates/tm-app/src/tabs/app_history.rs` hardcoded `None` in
  `table.icon_cell(ui, rect, None, pal.accent);`, falling back to `icons::draw_app_window`.
  Furthermore, `crates/tm-core/src/app_history.rs` only stored process keys without recording
  exe paths across sessions.
  Fix: Added `icon_paths: HashMap<String, String>` to `DbFile` and `AppHistoryDb` in `tm-core`.
  During sampling observation, `p.exe_path` is recorded for each entry. When loading existing
  DB files, keys starting with drive letters (`:\`) are automatically seeded as exe paths.
  Added `icon_path` and `icon_path_map` methods. In `tm-app`, added `icon_path: Option<String>`
  to `Row`, resolved from DB or live process snapshot, and wired
  `app.shared.icons.get(ui.ctx(), &app.actions, path, 6)` in the icon cell.
  Regression coverage: `app_history_preserves_and_roundtrips_icon_paths` in `tm-core` and
  `row_carries_icon_path` in `tm-app`.

- 2026-10-06: Released v0.1.19 (tag on `771d845`, the bump commit). Followed
  `build.md` §Publishing path: `--check` + `--audit` green, stable clippy
  green, bump pushed on main, `build.py --all-targets` for archives (Windows
  x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.19-windows-x86_64-setup.exe`,
  `taskman-v0.1.19-windows-arm64-setup.exe`), `.sha256` generated beside each,
  `gh release create --latest` with target `771d8451bc8ff195e80839b03fded64a28e6de0f`.
  Release covers: SCM catalog fallback for resolving svchost and Windows service
  command line arguments unelevated, and making Wi-Fi network details opt-in to eliminate
  Windows 11 location-permission prompts. Verified packaged archives and setup installers:
  `taskman.exe` and `taskman-service.exe` in Windows zip pass `--selfcheck` (`--mock`),
  setup installers pass `taskman-payload verify`.

- 2026-10-06: Command line arguments for svchost.exe and Windows services (user
  report: "it seems we can't properly show command line arguments for running
  svchost.exe (and potentially also other processes?)"). Root cause:
  `process_ops::command_line_of(pid)` relied exclusively on
  `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` and
  `NtQueryInformationProcess(ProcessCommandLineInformation)`. When running unelevated
  (TaskMan's standard execution model without UAC prompt), interactive user tokens
  are denied access (ERROR_ACCESS_DENIED / 0x80070005) when opening processes
  running under SYSTEM, LOCAL SERVICE, or NETWORK SERVICE in Session 0. Out of
  ~80 svchost processes on a typical machine, only per-user services (~6) succeeded,
  while ~74 svchosts and dozens of background services showed "—". Fix:
  `ServiceCatalog` already enumerates active services via SCM on every tick and
  caches `QUERY_SERVICE_CONFIGW` with a 60 s TTL in `process_ops.rs`, but previously
  discarded `cfg.lpBinaryPathName` after extracting the bare exe path. SCM stores
  the exact binary launch path with arguments (e.g. `svchost.exe -k <group> -p -s <svc>`)
  in `lpBinaryPathName` which is readable by any unelevated token. Added
  `command_lines_by_pid` to `ServiceCatalog`, mapped each running service PID to its
  configured command line, preserved `known_cmd` across TTL refreshes in `PidAttrs`
  to avoid redundant PEB queries, and added fallback in `Sampler` and
  `command_line_of`. Also added `enable_debug_privilege()` before handle opens.
  Regression coverage: `sampled_snapshot_carries_svchost_command_lines` in
  `tests/integration.rs` (asserts >=90% of svchosts resolve command lines) and
  `service_catalog_discovers_active_services` in `process_ops.rs`.

- 2026-10-06: Windows location-permission spam (user report: "we shouldn't
  request permission for location checking at all", plus "never while running
  in tray"). Root cause: `net_info::adapters()` called
  `WlanQueryInterface(wlan_intf_opcode_current_connection)` (SSID + signal)
  from the routine metadata walk, and the sampler refreshed that walk every
  5 s (`NET_META_TTL`) regardless of settings or visible page. Since the
  Windows 11 Wi-Fi/location privacy changes ("Changes to API behavior for
  Wi-Fi access and location", learn.microsoft.com/windows/win32/nativewifi/
  wi-fi-access-location-changes) that API is gated behind precise-location
  consent: the first unconsented call pops the one-time location permission
  prompt (per executable identity — dev builds, release builds and the
  installed copy each prompt again) and every call registers in the
  "location in use" tray activity. There is NO consent-free source for
  SSID/signal — even WinRT `GetConnectedSsid`/`GetSignalBars` return
  null/denied without location (MS Q&A), so "get SSID silently" is not
  achievable. Design chosen (user picked explicit-opt-in over dropping the
  feature): `Settings.wifi_details` (default OFF — OFF means the gated API
  is never called, not merely hidden), a new `TelemetryDemand::WIFI_DETAILS`
  bit demanded only while the Performance network card is painted
  (`TaskManApp::perf_net_card_painted`, the same logic-before-ui handshake
  as `painted_last_frame`) AND the setting is on; tray/hidden always
  `hidden()` first, which never contains the bit (the user's second ask is
  structural). Sampler gates on the bit in one pure fn
  (`wifi_collection_due`) and throttles consented collection to one per
  30 s (`WIFI_META_TTL`) so the location icon does not blink constantly;
  dropping the demand also drops the cached SSID (stop DISPLAYING, not just
  stop refreshing). `ERROR_ACCESS_DENIED` is surfaced (one warn + a card
  hint with a `ms-settings:privacy-location` link) instead of silently
  losing the rows. Deliberate: `WIFI_DETAILS` is excluded from
  `TelemetryDemand::all()` (a `--selfcheck` must never trigger a privacy
  prompt) — the documented exemption in `all_contains_every_declared_bit`.
  Regression pins: `the_location_gated_wifi_query_never_runs_without_the_opt_in`
  (sampler gate), `wifi_details_are_opt_in_screen_bound_and_tray_silent`
  (demand derivation), `wifi_details_is_opt_in_and_defaults_off` (settings).

- 2026-10-03: Released v0.1.18 (tag on `ec33b82`, the bump commit). Followed
  `build.md` §Publishing path: `--check` + `--audit` green, stable clippy
  green, bump pushed on main, `build.py --all-targets` for archives (Windows
  x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.18-windows-x86_64-setup.exe`,
  `taskman-v0.1.18-windows-arm64-setup.exe`), `.sha256` generated beside each,
  `gh release create --latest` with target `ec33b8205372884d70cf062679ade6e109310b47`.
  Release covers: protected and boot-critical process token identity resolution via
  LocalSystem broker protocol v6, tree termination safety against PID reuse, CPU cache
  calculation fixes, PDH telemetry recovery on unhiding, sampling and repaint performance
  optimizations, and installer DLL planting / image substitution hardening. Verified
  packaged archives and setup installers: `taskman.exe` and `taskman-service.exe` in
  Windows zip pass `--selfcheck` (`--mock`), setup installers pass `taskman-payload verify`.

- 2026-10-03: Whole-program audit (five parallel reviewers: tm-core, Windows
  telemetry, broker/actions, GUI, installer + Linux/macOS + build.py), every
  finding re-verified before fixing; ~45 fixes across 11 commits on `main`.
  Highlights, with the root causes worth remembering:
  - End process tree matched Toolhelp parent PIDs only, so the tree of a
    process that inherited a dead parent's PID took unrelated processes with
    it (explorer.exe's recorded parent is userinit). Now one
    `SystemProcessInformation` snapshot (`cpu_load::process_tree_snapshot`)
    with child-not-older-than-parent. `OpenProcess` errors were compared with
    a bare 87 although windows-rs reports the HRESULT 0x80070057, so
    `ProcessNotFound` never fired anywhere.
  - CPU cache totals divided every cache by its sharers (5700X: L3 2 MB
    instead of 32 MB); Linux only read cpu0 and deduped L1i away.
  - PDH groups never reopened after their 30 s sleep (slot stayed `Some`):
    GPU/disk/CPU-speed went dark for the session after one tray stint.
    PhysicalDisk instances "0 C: D:" only matched the last letter.
  - GUI deadlocks: Users and Services held their cache lock across row
    menus whose actions lock the same std Mutex (Sign out, Start).
  - Engine sampled at the top of every loop iteration, so every command
    forced a sample and Refresh sampled twice; Pause sent before Start was
    dropped (saved "Paused" never applied). Now a deadline cadence.
  - App history differenced cumulative counters against 0 after a gap
    (per-process network is only collected on some pages), re-crediting
    lifetime totals on every tab round trip.
  - Broker exited when all 20 pipe instances were held (ERROR_PIPE_BUSY
    counted as an accept failure). ETW consumers stopped underneath us left
    frozen totals reported as live.
  - Per-tick cost: Toolhelp thread snapshot ~30 ms and SCM config walk
    ~36 ms per tick removed; liveness probes no longer open handles for
    listed processes; tables no longer measure every cell for auto-fit on
    every frame.
  - Installer: delay-loaded non-KnownDLL imports + per-binary hybrid CRT +
    System32-only DLL search, pinned running image, admin-only log folder
    (the old `setup.log` in the service log folder silently disabled service
    file logging), handle-based uninstall relocation, ARP registration right
    after the service step.
  Open items moved to `known-debt.md` (ProgramData pre-creation/manifest
  owner check, instance handshake race, integrity label, pipe re-creation
  window, UTC dates, >64 CPUs).

- 2026-10-02: Details showed "—" / "Unknown" in the User name and Elevated
  columns for ~23 protected processes (user screenshot: Registry, smss,
  csrss ×2, wininit, winlogon, services, lsass, dwm, Memory Compression,
  WUDFHost, dasHost ×2, WmiPrvSE, SearchFilterHost ×5, SearchProtocolHost,
  MicrosoftEdgeUpdate, audiodg — the user pre-selected exactly those rows).
  Three defects behind it:
  - `version.rs` only queried the English `StringFileInfo` blocks
    (040904b0/040904e4). On a German Windows the MUI-locked core binaries
    carry ONLY 040704b0 (verified: `GetFileVersionInfo` translation tables),
    so FileDescription/CompanyName came back empty → `windows_owned_evidence`
    was unknown → `fallback_user_for_known_role` refused → User "—", Elevated
    "Unknown", and the friendly process names were lost on the Processes tab
    for the same images. Now the file's own `\VarFileInfo\Translation` table
    drives the lookup (UI language preferred, legacy English blocks kept as
    fallback for table-less files).
  - The role fallback list already contained "registry"/"memory compression",
    but its gate (`windows_owned_evidence`) can never hold for a process with
    no image file — a dead branch. Kernel pseudo-processes now have their own
    evidence (`kernel_pseudo_role`: the kernel's own bare pseudo-name with no
    directory/extension via `SystemProcessIdInformation`; a spoofed image
    always resolves to a full device path) and also fill Platform ("64-bit")
    and elevated.
  - Row set B (WUDFHost/dasHost/WmiPrvSE/Search*/MicrosoftEdgeUpdate/audiodg)
    has no readable token for ANY interactive caller — verified on the box:
    `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` denied,
    `WTSEnumerateProcessesExW` reports nothing for session 0 / null SIDs for
    session 1, WMI `GetOwner` returns 2. LocalSystem opens them (same
    capability the brokered module inventory already relies on), so
    `core_service` gained an identity-bound `ProcessIdentity` read (protocol
    v6) wired into the sampler's attr cache with a 60 s per-process retry
    (`IDENTITY_BROKER_RETRY`); unanswered stays "—". Needs the matching
    service upgrade to take effect; end-to-end confirmation is user-side.
  - Also: the elevation inference re-runs after
    `inherit_same_image_service_accounts`, so a same-image child of a service
    host no longer shows "SYSTEM" + Elevated "Unknown".
  Coverage: `candidate_codepages` unit tests +
  `a_windows_core_binary_resolves_its_version_metadata` (live; fails before on
  localized systems), `a_system_role_needs_identity_evidence` +
  `kernel_pseudo_evidence_rejects_real_image_paths` +
  `a_known_privileged_account_implies_elevation`,
  `windows_core_processes_report_their_owning_account` (live sampler pin),
  broker `the_identity_read_*` tests and
  `process_identity_checked_is_bound_to_the_exact_process`.

- 2026-10-02: Released v0.1.17 (tag on `a891b6d`, the bump commit). Followed
  `build.md` §Publishing path: `--check` + `--audit` green, stable clippy
  green, bump pushed on main, `build.py --all-targets` for archives (Windows
  x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.17-windows-x86_64-setup.exe`,
  `taskman-v0.1.17-windows-arm64-setup.exe`), `.sha256` generated beside each,
  `gh release create --latest` with target `a891b6d03e510fff4b0abb6e5b8e2746b77f00bc`.
  Release covers: post-install desktop launch token adjustment rights, elevated/desktopless
  admin launch refusal, interactive desktop user folder resolution in elevated CI sessions,
  Windows Task Manager uninstallation restoration, service-free upgrades, protected
  installer staging under Program Files, telemetry gap preservation on disk graphs,
  and batch action error visibility. Verified packaged archives and setup installers:
  `taskman.exe` and `taskman-service.exe` in Windows zip pass `--selfcheck` (`--mock`),
  setup installers pass `taskman-payload verify`.

- 2026-10-01: UX review fixes: full setup removal selectively restores native
  Task Manager, service opt-out removes the old broker before protected binary
  copies, service removal waits for SCM Stopped, desktop identity is separated
  from UAC administrator identity, and optional launch uses a non-elevated
  desktop token/environment. Setup staging now uses an atomic protected DACL
  under Program Files with failure cleanup. Native close is blocked during
  work; failed steps are logged; ARP cleanup happens after file removal.
  Disk history preserves unavailable samples through chart gaps and “—”
  readouts; batched controls preserve partial/all-failed error reasons. See
  `installer.md` for regression coverage and remaining disposable-VM checks.
  Packaging also exposed empty host-architecture suffixes in a restricted
  environment; `build.py` now uses the compiler host triple for naming,
  ARM64 hardening and cross-build selection. Python host-detection regressions
  run in `--check`.

- 2026-09-30: Released v0.1.16 (tag on `b669477`, the bump commit). Followed
  `build.md` §Publishing path: `--check` + `--audit` green, stable clippy
  green, bump pushed on main, `build.py --all-targets` for archives (Windows
  x86_64/ARM64, Linux x86_64 musl) and setup installers (`taskman-v0.1.16-windows-x86_64-setup.exe`,
  `taskman-v0.1.16-windows-arm64-setup.exe`), `.sha256` generated beside each,
  `gh release create --latest` with target `b6694776a42f29a0933c2ca3c940275809c939c8`.
  Release covers: new self-contained Windows setup installer (`taskman-setup.exe`),
  shared theme crate (`tm-ui`), core service plain Automatic start type, distinct
  install-integrity SCM exit codes and GUI diagnostics, and setup wizard layout
  and spacing polish. Verified packaged archives and setup installers: `taskman.exe`
  and `taskman-service.exe` in Windows zip pass `--selfcheck` (`--mock`), setup
  installers pass `taskman-payload verify`.

- 2026-09-29: Core service now installs as plain `Automatic` instead of
  "Automatic (Delayed Start)" (`core_service.rs::install`). Trigger: a
  post-reboot "the service did not start automatically" report turned out to
  be the delayed-start grace period — the service was up 03:08:27, ~2 min
  after the 03:06:18 boot, exactly on schedule. Plain auto-start is still the
  right call for this product: the privileged broker should be ready as soon
  as the desktop is, because privileged actions are exactly what a user needs
  right after boot (TaskMan as Task-Manager replacement), and the 2-minute
  "Stopped" window invites false-alarm reports. The delayed flag lives
  outside `dwStartType`, so `set_delayed_auto_start(false)` must be called
  explicitly: `change_config` never clears it and an existing install stays
  delayed forever otherwise. Takes effect on a machine at the next
  install/repair.
  - Root cause (verified from the service's own logs): every one of the 853
    failures was `broker manifest: installed binary hash mismatch` — the
    fail-closed startup validation in `validate_manifest` refusing to run
    because an installed binary no longer matched `manifest.json`. Timeline:
    the service validated and ran fine from the 25.09 18:30 install through
    26.09 09:08 (ETW traces), then every start from the 26.09 18:22 boot on
    failed validation until the 27.09 08:48 reinstall rewrote manifest and
    binaries. The desync happened out-of-band in the 25.09 18:30 → 26.09
    18:22 window: no product code path writes installed binaries outside
    `install()` (which always rewrites the manifest in the same run), there
    is no 7045 and no GUI-log install/repair activity in the window, and the
    manually created `C:\Program Files\TaskMan\bak` folder (holding 14.09
    binaries, copied 17.09 — nothing in the repo writes `bak`) shows manual
    binary copies into the install dir happen on this dev machine.
  - Fail-closed on a hash mismatch is correct and must stay. The gap is
    diagnosability/operability: 853 silent one-per-minute SCM restarts over
    14.5 h behind a completely opaque System-log signature
    (`ServiceSpecific(1)` renders as "Unzulässige Funktion", and every
    distinct `run_broker` failure shares that one code), with the real reason
    only in an admin-only log. Closed in the same session: distinct
    `ServiceSpecific` codes for install-integrity vs runtime failures
    (`SERVICE_EXIT_INSTALL_INTEGRITY` = 2), error text naming the mismatching
    binary with expected/actual hash fingerprints, corrupt manifests join the
    same class, and the GUI maps the code through `classify_stopped_state` so
    Settings › Advanced shows "integrity check failed" with the Repair action
    (`CoreServiceState::InstallIntegrityFailed`) instead of a bare
    "stopped". Pinned by `a_pinned_hash_mismatch_is_an_install_integrity_failure`
    and `ordinary_broker_failures_keep_the_generic_exit_code`.

- 2026-09-29: Added the self-contained Windows setup installer
  (`taskman-setup.exe`, `crates/tm-installer`) and moved the theme into shared
  `crates/tm-ui`.
  - Green-curve-style custom installer, 100% Rust: eframe wizard (software
    renderer only) rendering with the app's own theme and fonts via `tm-ui`,
    embedded deflate payload (miniz_oxide) with per-entry SHA-256 verification
    before anything is written, silent `/S` + `--uninstall` + shortcut/launch
    flags, ARP uninstall entry, in-place upgrade.
  - Service registration is intentionally NOT reimplemented: install runs the
    app's elevated `--core-service=install --core-service-user=<sid>` helper
    (pinned copy, ACLs, broker manifest, SCM start), so the hardened service
    lifecycle keeps one owner. `--no-service` copies the two binaries directly
    (the app can register later from Settings with UAC). The default install
    includes the service, so the first GUI start needs no UAC prompt.
  - Install dir is fixed at `%ProgramFiles%\TaskMan` and `/D=` is refused with
    an explanation: the broker pins the installed GUI/service path (the
    `install_dir` twin in `tm-installer/src/win.rs` must not drift). Uninstall
    renames the running uninstaller out of the install tree (a running image
    can be renamed, not deleted) and schedules its own deletion at reboot;
    per-user settings survive uninstall.
  - `taskman-setup` gets a requireAdministrator manifest via per-bin
    `cargo:rustc-link-arg-bin` in build.rs, so `taskman-payload` (build.py's
    host-side embedder) stays unelevated. The setup bin target is
    `test = false`: Windows refuses to launch its test harness unelevated
    (os error 740), which is itself the proof the manifest works.
  - `build.py package_setup()` produces
    `dist/taskman-v<version>-windows-<arch>-setup.exe` for x64 and ARM64 (the
    embedder runs on the host, so an x64 host packages ARM64). Archive writer
    and reader live in one crate (`payload.rs` + `taskman-payload`), so the
    format cannot drift.
  - Verified headlessly: payload round trip incl. filesystem `embed`/`open`,
    tamper/traversal/truncation rejection, CLI parsing, install step plans,
    and a real embed smoke on debug exes. GUI appearance (dark/light) and a
    real install/uninstall pass need user confirmation.
  - Visual rework after the first GUI review (compared against the
    green-curve installer): header/footer bands as `Panel::top`/`Panel::bottom`
    chrome — the stacked footer had been pushed out of the clip rect by the
    content `ScrollArea::auto_shrink(false)` (invisible buttons) — plus the
    product icon in title bar and header (shared `app.res`/`icon_64.raw`),
    an MIT license review that gates Next, the Back/Next/Cancel button row,
    and the version in the window title.
  - User report "Setup failed: no embedded payload (bad footer magic)" turned
    out to be the bare `target\release\taskman-setup.exe` build output (no
    appended payload) being run instead of the packaged `dist\...-setup.exe`
    (footer magic verified intact on the dist artifact). Root-cause fixes
    beyond the diagnosis: the wizard preflights the payload and opens on the
    failure page with guidance to the packaged installer (uninstall exempt),
    the payload is extracted+verified BEFORE the running app is stopped (the
    old order stopped Task Manager before failing), the error text names the
    packaged artifact instead of build tooling, and `taskman-payload verify`
    runs after packaging in build.py so an unverifiable artifact never lands
    in `dist/`. Regression tests pin: footer buttons inside the viewport
    (layout via `Context::run_ui`), the license gate, the bare-output
    preflight, and payload-check-before-machine-touch.

- 2026-09-27: Released v0.1.15 (tag on `b4f2b3d`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for archives (Windows x86_64, Windows ARM64, Linux x86_64 musl), `.sha256` generated beside each, `gh release create --latest` with target `b4f2b3d649615352becaee20c8a449d4af3087d6`. Release covers: full keyboard controllability across all tabs and lists, native Task Manager table multi-selection and paging, context menu keyboard focus and trapped arrow navigation, cyclic Tab and F6 landmark navigation, keyboard-scrubbable Performance charts, modal dialog focus containment, screen reader / AccessKit support, and elimination of mid-frame visual selection flicker.

- 2026-09-27: Context menu keyboard focus acquisition and arrow navigation.
  - Premature focus cleanup: `drop_stale_kb_handoff` previously checked `!ctx.any_popup_open()`.
    `Context::any_popup_open` only checks the active pass's layers and is empty before any popup
    calls `show()`, so rows rendered prior to the selected row's popup saw `!ctx.any_popup_open() == true`
    and cleared `KB_INITIAL_FOCUS` on frame 2. Switched to `!egui::Popup::is_any_open(ctx)` which tracks
    popups open in `Memory` across frames.
  - Spatial navigation escaping popup: egui's default cardinal spatial navigation searched across all
    layers, causing ArrowUp on the first entry to jump to the table header, and ArrowDown on the last
    entry to escape into background rows. Added `handle_menu_layer_navigation` in `menu.rs` and installed
    `EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, .. }` on all enabled menu
    items. Handled wrapping ArrowUp/ArrowDown, skipping disabled entries, and Home/End jumps natively
    at the start of popup content closures, eliminating any frame lag.
  - Table row focus & secondary click: In `tablekit::row()`, secondary clicks now also request focus
    on `content_focus_id`. Updated the keyboard menu open gate across all tabs (`processes`, `details`,
    `services`, `startup`) to check `!egui::Popup::is_any_open(ui.ctx()) && (content_has_focus || focused().is_none())`.

- 2026-09-27: Fixed 1-frame visual selection/focus anomalies during keyboard navigation.
  - Fork fix in `vendor/egui/crates/egui/src/memory/mod.rs`: `set_focus_lock_filter` previously
    checked `self.had_focus_last_frame(id) && self.has_focus(id)`. When focus shifted mid-frame,
    `had_focus_last_frame` was false, which rejected filter installation on the landing frame.
    On the subsequent frame, egui's default traversal moved focus away before the widget could
    lock it. Removed the `had_focus_last_frame` precondition so widgets gaining focus immediately
    lock Tab and arrow keys on their landing frame.
  - Sidebar Settings navigation timing: In `sidebar()`, Settings handled `ArrowUp` to the last tab
    *after* the tabs loop had already rendered with the old `app.tab`, painting the old tab for 1 frame
    before switching. Moved Settings keyboard handling before the tabs loop so `app.tab` updates prior
    to tab rendering.
  - Command Toolbar & Chrome Filters: Installed `EventFilter { tab: true, vertical_arrows: true, horizontal_arrows: true }`
    on `cmd_button` and `ellipsis_menu`, and `tab: true` on `global-search`, table headers, and performance cards.
    In egui's right-to-left layout, this prevents default traversal from briefly focusing the first widget in
    layout before custom toolbar/header navigation handlers run.

- 2026-09-27: Comprehensive keyboard navigation audit and refinement pass.
  - Sidebar arrow navigation jumping: Fixed unexpected overshooting and double jumps
    when using ArrowUp/ArrowDown in the sidebar. Installed strict `EventFilter` directional
    locks (`vertical_arrows: true, horizontal_arrows: true`) and explicit focus direction
    clearing (`move_focus(FocusDirection::None)`) across Hamburger, all tabs, and Settings
    so egui's default cardinal navigation never runs or jumps past unselected tabs. Arrow
    keys navigate strictly one item at a time with clean top (Hamburger) and bottom
    (Settings) boundaries, while Tab/Shift+Tab preserves the currently active tab.
  - Seamless Tab cycling across chrome regions: Tab/Shift+Tab cycle deterministically
    across Search, Sidebar (Hamburger, active tab, Settings), Command Toolbar,
    Table Header, and Table Content without dead ends when toolbar items are empty
    or disabled.
  - Active vs. inactive row selection: Active selection renders vibrant accent
    tint with native Windows 11 left vertical accent pill indicator; inactive
    selection renders dimmed accent tint without pill.
  - Fixed tree collapse selection warp: Left Arrow on an aggregate child row
    collapses the parent and directly transfers selection to the parent, preventing
    an orphaned selection on a hidden row from warping selection to row 0 on the
    next keystroke.
  - List navigation clamping: Clamped `current` to `last` on list shrinkage and
    fixed `PageUp` from `None` to start at `last - page`.
  - Type-ahead and search commit on all tabs: Wired type-ahead on Services,
    Startup, Users, and App History. Committing search on Users or App History
    selects the first matching item in live display order and requests scroll.
    Tab switching automatically requests vertical scroll to the active selection.

- 2026-09-27: Removed the whole-section accent focus frame from table bodies
  (`tablekit::scrolled_rows`) and the Performance card column. Keyboard focus
  and selection are now indicated solely by the clicked/focused row or card,
  restoring native Task Manager aesthetics.

- 2026-09-25: Second keyboard/screen-reader pass, on top of the one above. The
  model changed shape: a page is now exactly FOUR egui focus targets cycled
  with F6/Shift+F6 (search, sidebar, command buttons, content), and the content
  target is ONE `content_focus_id(tab.key())` surface wrapping the whole table
  or card list instead of a stop per row. `search::nav_gate` /
  `row_action_gate` consequently stopped asking "does nothing hold focus?" and
  now ask "does THIS page's content hold focus?" (`content_has_focus` against
  the `tm-active-content` temp key) — which is what let the previous pass's
  "rows are not focusable" rule stop being a source of dead keys.
  - **Dialogs became real modals.** New fork addition `Window::modal(true)`
    (see `TASKMAN-FORK.md` § 6): raises the area to `Order::Foreground` and
    sets the modal layer, and `Focus` gained `modal_interested` — the
    focusable ids met on that layer, in Tab order — which `end_pass` uses to
    redirect a pending focus request into the dialog and clamp Tab to its
    members. This is what actually closes the residual recorded in
    `known-debt.md` ("Tab can leave a tab-through dialog into the background
    chrome"); the app-side key contracts stay and still own per-dialog Tab
    behaviour. The fork also had to expose `Context::register_accesskit_parent`
    and repair the parent link when it changes after the node exists, because
    the non-focusable rows/cards attach their accesskit nodes by hand.
  - **Charts became keyboard-scrubbable** (`chart::keyboard_sample`): the
    cursor is pinned to a sample TIMESTAMP, not an index, so live telemetry
    appending samples cannot slide the selection out from under the user, and
    the accessible value only changes on an actual key gesture. Left/Right
    step, Home/End jump, Up/Down switches series on `chart_multi` and the core
    in the per-core CPU grid. The grid drives ONE group focus target and only
    the selected core's chart gets a readout, so the siblings stay click-only.
    The big graphs' context menus switched from "not modal" to
    `resp.has_focus()` gating, which is what makes Shift+F10 reach them.
  - **Header cells reorder** with Alt+Left/Right inside the table's
    `reorderable` range (this closes the Users mouse-only-drag residual), the
    Performance card-column splitter is a focusable `Role::Splitter` that
    reports its width and resizes with Left/Right (Shift = 32 px), and menus
    record their owner so `restore_closed_menu_focus` returns focus on close.
  - **Accesskit tree** for tables, the card list, the charts and the
    dialog-adjacent chrome: list/list-item with `position_in_set` /
    `size_of_set` / `selected` / `set_active_descendant`, splitter with its
    value, chart publishing the selected sample as its `value`. Six new
    i18n keys back the new F1 help rows.
  - Regression tests: chart scrub exposes a stable sample and survives a
    growing series; toolbar focus/region helpers; the gates' new
    content-focus requirement. The five gates that existed for the previous
    pass were updated for the new gate semantics, not deleted.
  - Housekeeping found while finishing: the fork edits were never
    `cargo fmt`-ed and the main crate had drifted, and clippy had 8 new
    lints (3 collapsible-if, 5 too-many-arguments) — all fixed, the
    too-many-arguments ones with the `#[allow]` the repo already uses in
    `tablekit.rs`/`users.rs`. `build.py --check` and the stable-clippy
    cross-check are green.
- 2026-09-25: Keyboard-only accessibility pass. Implemented as three stacked
  branches — feat/kb-dialogs (5751d2b) → feat/kb-shell (33fca3d) →
  feat/kb-tables (1e7f8e6) — reviewed and fast-forwarded onto main in that
  order, then finished by a small integration pass. `current.md` § Keyboard
  interaction model is the durable summary; the accepted residuals are in
  `known-debt.md`.
  - **Dialogs** (5751d2b): `consume_dialog_keys_tab_through` — the shared
    dialog contract minus Tab/Shift+Tab (egui's focus system cycles the
    controls), Enter/Space consumed only while NO widget holds focus so a
    focused control keeps its native activation. Settings switched to it:
    initial focus anchored on the first control, freshly focused controls
    scroll into view in the vscroll dialog. `dialog_button_row_mirror`
    follows REAL egui focus instead of pinning it;
    `capture_focus`/`restore_focus` hand focus back to the invoking widget
    when the settings, end-task, run and module dialogs close. Menus: Tab
    closes an open popup instead of stranding it, ArrowRight/ArrowLeft
    open/close submenus, and the Menu/Application key triggers while any
    non-text widget holds focus (gate relaxed from
    `egui_wants_keyboard_input` to `text_edit_focused`). Module filter
    takes initial focus.
  - **Shell** (33fca3d): Ctrl+Tab / Ctrl+Shift+Tab page cycling and
    Ctrl+1..9 direct jumps (`page_switch_target`, pure and unit-tested,
    gated on `TaskManApp::modal_open` like Delete); F1 toggles a localized
    DE/EN shortcut help overlay (nothing focusable inside, Esc closes; the
    README gained a matching "Keyboard shortcuts" section); hand-painted
    focus rings on the custom shell widgets (sidebar entries, command
    buttons, search box + clear button, toast close); disabled command
    buttons leave the Tab order; titlebar drag regions drop the focusable
    bit (`Sense::CLICK | DRAG`) so the startup strips are no longer
    invisible dead Tab stops; search focus hygiene — Enter commits
    `commit_search_selection` and surrenders the field, a click outside
    releases it, Esc clears globally behind the dialog/popup/help gate.
  - **Tables** (1e7f8e6): tablekit rows become click-sensing WITHOUT the
    focusable bit — `Sense::click()` is ALSO focusable, which is what let
    one focused row kill the app's model-index arrow navigation and hand
    every keypress to invisible spatial focus; the visible selection IS the
    keyboard focus now, native-TM style. `list_nav` reports Shift (range
    extension) and Ctrl (plain movement) instead of swallowing them,
    re-arming the previously dead Shift+arrow range-select;
    `row_action_gate` keeps Enter/Space row bindings dead while anything
    holds focus (Space toggles the primary row, Enter = Go to details /
    Process Properties); PgUp/PgDn page by the visible span
    (`body_viewport_h`/`page_rows`); focused header cells ring and sort,
    ContextMenu/Shift+F10 opens the Details column chooser from a header
    cell, focused resize handles step 8 px / Shift 32 px
    (`header_has_focus` keeps the page layers from double-firing with
    egui's spatial header movement); Services/Startup/Users/App history and
    the Performance cards gain arrow/Home/End/Page selection movement with
    one-shot owner-keyed scroll (`request_row_scroll`); select-columns and
    process-properties go tab-through with initial focus parked past egui's
    invisible sizing pass.
  - **Integration pass** (5641d9a, post-merge, user-invisible refinements
    folded into the changelog entries): the affinity dialog moves from the
    old pinned `dialog_button_row` (it carried a merger note at merge time)
    onto `dialog_button_row_mirror`, making its CPU checkboxes
    Tab-reachable; the search-commit path consumes Enter so committing
    cannot also fire the row action on the same keypress, commits the first
    match under each tab's LIVE display order (the same filtered/sorted
    model the type-ahead walk uses — the interim display-name mirror
    helpers were deleted) and parks the one-shot scroll target so the
    committed row always scrolls into view; table
    arrows/type-ahead/Enter/Space and the row context-menu key stand down
    while any dialog is open (threaded only through PAGE-level call sites —
    dialog-internal gates stay focus-based, which is what keeps
    Select-columns/Properties Enter-close and the module inspector's own
    list nav alive); focus capture/restore extended to the remaining
    details.rs dialogs and the services/users/app-history/startup confirms
    (plus the modules inspector X-path temp cleanup); disabled affinity
    checkboxes leave the Tab order, Select-columns chevrons and checkboxes
    gained rings; page switching and F1 also stand down while a popup is
    open; four new help-overlay rows (Shift+arrows, Ctrl+A, PgUp/PgDn,
    column resize); performance cards made non-focusable (selection is the
    indicator, no spatial drift); App history highlights a clicked row
    same-frame.
  - Regression tests: page switching (wrap/clamp), search-commit ordering
    and synthetic-row exclusion, tab-through consumption set, mirror-row
    focus following, capture/restore round trip, rows non-focusable,
    `header_has_focus`, keyboard resize steps, list_nav modifier reporting,
    app-history selection walk incl. one-shot scroll identity, services
    selection walk.
- 2026-09-23: Released v0.1.14 (tag on `8c1c8ae`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for all four archives (Windows x86_64/ARM64, Linux x86_64/ARM64), `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Release covers: unblockable Ctrl+Shift+Esc hotkey handling with desktop input queue isolation, power throttling (EcoQoS) exemption for low-level keyboard interception, self-targeting process operation safeguards, non-blocking UI settings persistence, reliable process-lifetime file logging and crash records, orphan-free kernel ETW trace session teardown on abnormal abort, accurate StartupApproved empty state handling, and allocation-free case-insensitive table sorting. Verified packaged archives: `taskman.exe` and `taskman-service.exe` in Windows zip pass `--selfcheck` (`--mock`), and Linux archives include desktop metadata.
- 2026-09-23: Follow-up review of the Ctrl+Shift+Esc path (keyboard-latency
  angle). Four fixes, all around the hook rather than in its callback:
  - **The hotkey worker could block forever on TaskMan's own UI thread.**
    `activate()` ran `ShowWindow`/`SetWindowPos`/`BringWindowToTop` against
    the UI thread's window from the worker before its hung check; cross-thread
    those wait with no timeout. A wedged UI therefore parked the worker for
    good: the hook kept eating every Ctrl+Shift+Esc (so Explorer never started
    a fresh task manager) and the IFEO watch went unserviced (so turning the
    replacement off left the keyboard hook installed). The attached path now
    only activates; the UI shows its own window. `force_foreground` posts
    (`ShowWindowAsync`, `SWP_ASYNCWINDOWPOS`) from foreign threads.
  - **The merge chained the game onto the UI thread.** It attached both the
    foreground AND the target thread, so all three shared a queue and a slow
    TaskMan frame stood between the game and its input until the detach
    (`IsHungAppWindow` needs ~5 s to trip). Foreground thread only now.
  - **The combo was swallowed when nothing could answer it** (before the
    window existed, or while the worker was stuck). Now passed through to
    Explorer in those states (`TARGET_WINDOW`, `WORKER_BUSY`).
  - **Escape could stick after releasing Ctrl+Shift first.** Auto-repeat
    presses reached the app but the release was still swallowed; any
    delivered Escape press now clears the swallow.
  - Side effect: the worker no longer shows a tray-hidden window, which had
    shown it UNcloaked before the UI could cloak it (white flash, then a
    two-frame blink when the UI cloaked the already-visible window).
  - Unverifiable headlessly: foreground takeover over a real exclusive-
    fullscreen game with the foreground-only merge — needs a manual check.
- 2026-09-22: System-wide keyboard-latency audit of everything TaskMan puts on
  the desktop's input path, and six fixes. The `WH_KEYBOARD_LL` callback itself
  was already clean; every finding was around it. Verified on the dev box that
  the IFEO registration was live, so the hook WAS installed and
  `GetProcessInformation(ProcessPowerThrottling)` on the running GUI returned
  `ControlMask=0` — system-managed, i.e. throttleable.
  - **The hook thread was subject to EcoQoS.** Windows throttles a process it
    considers background; a task manager in the tray is exactly that, and
    `THREAD_PRIORITY_HIGHEST` is a scheduling knob, not a QoS one. The thread
    carrying every keystroke on the machine was therefore parked on an
    efficiency core at reduced clock whenever the app was idle — its designed
    resting state. Now opted out per-THREAD; opting out the process would undo
    `set_sampler_background`.
  - **Nothing stopped TaskMan suspending or throttling itself.** Only `unload
    module` and tree-kill descendants guarded `std::process::id()`; Suspend,
    priority, affinity and EcoQoS did not, and `open_destructive_process_verified`
    only refuses `IsProcessCritical` targets. Suspending the running copy
    freezes the hook thread, so every keystroke on the desktop stalls for
    `LowLevelHooksTimeout` until Windows silently drops the hook — and the
    window that would undo it is the suspended one. Worse, priority and affinity
    persist through "Save for this program" and `apply_process_rules` had no
    self-exclusion, so the setting came back on every launch. `refuse_self` sits
    in `process_ops` because that is the one place all entry points cross.
    Repairing directions stay allowed.
  - **`force_foreground` violated its own documented contract at three call
    sites.** The worst was `instance.rs` handshake: a launcher thread with no
    message loop, reached only AFTER `FIRST_ACK_MS` proved the primary's UI
    thread slow, merging its input queue with the foreground GAME's and then
    blocking in cross-thread `ShowWindow`/`SetWindowPos`/`SetForegroundWindow`
    against that slow thread. The `fg_hung` guard did not help: it watches the
    wrong side (the block is on the target) and `IsHungAppWindow` needs ~5 s.
    Split into `force_foreground` (never attaches, safe anywhere) and
    `force_foreground_attached` (hotkey worker only); blocking window ops moved
    out of the merge; a hung window on either side now cancels it.
  - **Raising the window injected a real Alt keypress into the foreground app.**
    `ViewportCommand::Focus` → egui-winit → winit `force_window_active`, which
    `SendInput`s left-Alt down/up to beat the foreground lock. Fires exactly in
    the exclusive-fullscreen case the hotkey exists for, and a bare Alt opens
    the menu bar in most Win32 apps, eating the next keystroke. Command removed;
    `force_foreground` already did more. `vendor/winit` deliberately NOT patched
    a second time — see `TASKMAN-FORK.md`, the fork is one change.
  - **A swallowed Escape press whose release landed elsewhere ate a stranger's
    release.** `CONSUMED_DOWN` was spent by the next Escape key-up anywhere once
    the matching one was delivered on the UAC secure desktop / lock screen /
    another session. That application then saw Escape pressed and never
    released. The key-up is now only swallowed while it still matches a press
    inside `CONSUMED_DOWN_TTL_MS` (1 s, the same window auto-repeat already
    refreshes).
  - **`tracing` ran on the hook thread with a hook installed.** `set_hook` logged
    AFTER `SetWindowsHookExW` succeeded, and between that and the next
    `GetMessageW` no keystroke on the machine can be delivered. Logging moved
    ahead of the install; the removal path already unhooks first.
  - Checked and cleared, so it is not re-investigated: raw input (winit defaults
    to `DeviceEvents::WhenFocused`, so `RIDEV_DEVNOTIFY` without `INPUTSINK`);
    the ETW sessions (64 KB x 4-16 buffers, 1 s flush, demand-gated); the tray
    thread's `TrackPopupMenuEx` (already isolated); `SystemParametersInfoW`
    (read-only, no `SPIF_SENDCHANGE`); the per-image affinity rule engine (exact
    exe path, once per process identity); and the callback's non-Escape fast
    path.

- 2026-09-22: Completed default integration from `aufkrawall/llm-prompt-templates`: added root `CHANGELOG.md`, `llm-wiki/changelog-guidelines.md`, and `llm-wiki/secret-leak-prevention.md`; added `tools/tests/test-debug-tool-discovery.ps1` for discovery regression testing; updated `llm-wiki/index.md` catalog; and merged mandatory secret-leak check and changelog commit gates into `AGENTS.md`.
- 2026-09-21: Diagnostics pass. The app had a complete logging subsystem that produced exactly one line per run, and no crash record at all; both are fixed, plus four smaller findings from the same review.
  - **Every log file on disk held one line.** Two independent defects. (1) `tm-app/main.rs` bound the appender guard to a `let _log_guard` INSIDE the `if selfcheck || verbose` block, so it dropped one line later; `tracing_appender`'s non-blocking writer is lossy, so every record after that was silently discarded — including `tracing::info!("taskman starting")` on the next line. The `_` prefix is why no unused warning ever fired. (2) `attach_file_logging` had ZERO callers, so a normal GUI launch (`init_early(false)`) wrote nothing at all: ring sink, no console, no file. Verified against the real logs in `%LOCALAPPDATA%	askman\logs`, every one of which contained only "logging initialized". The guard now lives in a process-lifetime static in `tm-core::logging` and is returned to nobody; `init`/`init_in_dir`/`attach_file_logging` return `bool`, `shutdown()` is the controlled flush (called from `TaskManApp::shutdown` last, after everything that might still log), and `app.rs` attaches the file sink on the frame that starts the engine — same reason the engine starts there, the directory and appender are disk I/O that must not sit on the path to the first frame. Regression test `logging_keeps_recording_after_init_returns` fails against the old behavior (verified by reintroducing the early drop).
  - **`DeferredFileLayer` carried no filter.** It was added to the registry unfiltered, which makes every level interesting to the whole subscriber — defeating `tracing`'s global max-level short-circuit on the sampler's hot path, and burying our records under wgpu/naga trace spam the moment a file sink existed. It now clones `init_early`'s filter.
  - **A release crash left nothing behind.** `quiet_panic_hook` logged through the sink above and captured no backtrace; release is `panic = "abort"`, so the hook returns into `abort()`, `NonBlocking::flush` is a documented no-op and the worker thread is never scheduled again. `write_crash_record` now appends synchronously to `<log>.crash` with `sync_data`: payload, thread, `Backtrace::force_capture`, and the pre-attach ring when the file sink never came up (the startup-crash case, where the ring is the only history). Panic-hook safe throughout — `try_lock` not `lock`, because the panicking thread may already hold either mutex in `DeferredFileLayer::on_event` and blocking there hangs the process instead of aborting it. Release `strip` moved `symbols` → `debuginfo` so those backtraces symbolize; measured cost 52 KB on a 14.8 MB binary, no runtime change.
  - **A crash orphaned its ETW sessions.** An ETW session is a kernel object that outlives its host and keeps tracing every disk and network operation on the machine; teardown was `Drop`-only, which `panic = "abort"` and a kill both skip. Fixed session names meant the NEXT run reclaimed the orphan, but a user who crashes and does not relaunch keeps paying until reboot. `etw::stop_live_sessions` is now registered through the new `tm_core::logging::set_panic_cleanup` the first time a session starts, and runs BEFORE the crash record. It stops only sessions THIS process started (lock-free `LIVE_SESSIONS` flags over the exhaustive `SESSION_NAMES`), so a crashing GUI cannot stop the still-healthy service's. `net_etw`/`disk_etw` each pin their names against that list.
  - **`build.py --live-tests`** runs the five `#[ignore]`d tests and exits; Windows-only, and it refuses unelevated rather than reporting a pass it did not earn. They are the only checks that prove the hand-written NT offsets and ETW decoders against a live kernel, and `--check` cannot run them. `memory_list_layout_decodes_plausible_page_counts` passes unelevated on this build; the disk/network ones still need an elevated run (`known-debt.md` still records the 2026-09-11 system-logger switch as unproven on live events).
  - **`sample_inner` 760 → 629 lines.** `collect_gpus`/`collect_disks`/`collect_networks` extracted verbatim (diffed line-for-line), `apply_process_gpu` split out, and the zombie-eviction rule extracted as `is_zombie` with seven unit tests. Its `terminated`/`live_in_kernel_table` arguments are CLOSURES, not `bool`s: `is_process_terminated` opens a process handle, so eager evaluation would put one `OpenProcess` per process per tick on the hot path. The process loop itself stays inline.
  - **`startup.rs` had 541 lines and no tests; it now has seven, and one real bug is fixed.** `approval_says_enabled` reads a `StartupApproved` value: an ABSENT value meant enabled, but a present-but-EMPTY one meant disabled, because `data.first()` on an empty slice is `None` and `is_some_and` then yields false. Nothing in an empty value says "disabled" and Windows runs the item at the next logon, so the Startup page greyed out an entry that was live — the same class of error as rendering missing telemetry as zero. Both open-coded copies of the rule are now one function; `disabled_approval_blob` is the matching encoder.
  - Audited and found sound, so it is not re-derived: the `WH_KEYBOARD_LL` callback (one `u32` compare for any non-Escape key, then `CallNextHookEx`; no allocation, no locks, the expensive work punted to a worker via `SetEvent`), `force_foreground`'s hung-check and symmetric detach, the hot sampler path asking only for `PROCESS_QUERY_LIMITED_INFORMATION`, no `timeBeginPeriod` anywhere (the global timer resolution is never raised), atomic settings writes (temp + rename), and the hidden-surface background contract. Two accepted residuals recorded in `known-debt.md` § System state this program can leave behind: the IFEO registration outliving a deleted app, and sysinfo's own `PROCESS_VM_READ` handle per process.
  - Note for the next patch author: a Python patch script written through a bash heredoc silently ate a backslash and wrote a literal NUL byte into `etw.rs` (valid Rust inside a char literal, compiles and tests clean, but git then treats the file as binary). Scan touched files for NULs after scripted edits.
- 2026-09-20: Released v0.1.13 (tag on `46cdfd6`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for all four archives (Windows x86_64/ARM64, Linux x86_64/ARM64), `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Release covers: VidMm-accurate dedicated and shared GPU memory reporting via `\GPU Adapter Memory(*)\Dedicated Usage` & `Shared Usage` performance counters, zero-overhead background operation with visibility-gated telemetry demand and stretched cadence, dynamic event-driven WH_KEYBOARD_LL keyboard hook installation via IFEO RegNotifyChangeKeyValue monitoring, topmost keeper cleanup without EVENT_OBJECT_REORDER, hung window protection during foreground activation, and ephemeral trace watchdog lifecycle management. Verified packaged archives: `taskman.exe` and `taskman-service.exe` in Windows zip pass `--selfcheck` (`--mock`), Linux binary passes `--selfcheck` under WSL.
- 2026-09-19: Fixed heavily overstated dedicated GPU memory reporting on Windows:
  - **Root cause:** `gpu::merge()` previously computed adapter `dedicated_used_bytes` and `shared_used_bytes` by summing `\GPU Process Memory(*)\Dedicated Usage` across all processes matching the adapter's LUID. Under WDDM, `\GPU Process Memory` represents per-process virtual committed video memory. Furthermore, display surfaces and window buffers are shared across processes and Desktop Window Manager (`dwm.exe`). Summing all process instances double-counted shared surfaces (e.g. `dwm.exe` alone routinely reports 8-10+ GB of virtual committed dedicated memory due to composed windows), causing an idle adapter using ~1.5 GB of VRAM to be reported and charted at 11+ GB (often 90-100% capacity) on the Performance GPU page.
  - **Fix:** Added `\GPU Adapter Memory(*)\Dedicated Usage` and `\GPU Adapter Memory(*)\Shared Usage` to the GPU PDH query group in `tm-platform::win::perfcounters`, returning typed `GpuAdapterMemRecord`s directly from the Windows Video Memory Manager (VidMm). Updated `gpu::merge()` to read the adapter's dedicated and shared memory directly from `GpuAdapterMemRecord` by LUID matching instead of summing process instances. Per-process memory in `process_gpu_view` continues using `GpuMemRecord` from `\GPU Process Memory` for the Details tab columns.
  - **Verification:** Unit and live counter tests in `tm-platform` verify that `read_gpu_adapter_memory` warms up and samples sane VRAM numbers matching Windows Task Manager.
- 2026-09-19: Background-impact audit and fixes. The question was whether anything this program does can degrade the rest of the machine while it sits in the tray; four things could, all now closed. See `current.md` § Background-cost contract for the resulting rules.
  - **Telemetry demand ignored visibility.** `demand_for` derived everything from the active tab, so "start with Windows + close to tray + default page Processes" kept both kernel ETW sessions (`Microsoft-Windows-Kernel-Network` all keywords; `SystemIoProviderGuid` disk + `SystemProcessProviderGuid` thread rundown) running for the whole logon session. Measured on the dev box before the fix: `TaskMan-Net-Service` 17354 and `TaskMan-Disk-Service` 27185 buffers of 64 KB in 37 minutes, i.e. ~1.25 MB/s of kernel trace throughput for a tray icon. A hidden surface now demands `TelemetryDemand::hidden()` (`CORE_PROCESS` only). Visibility is detected as "eframe ran `ui` last frame" — `update_logic_only` skips the UI pass for a hidden, minimized OR occluded window while still running `logic`, so one flag covers all three without plumbing shell state down from `NativeApp`.
  - **The tick and the thread priority ignored it too.** Hidden now means `HIDDEN_INTERVAL` (5 s) instead of the user's speed, plus `THREAD_MODE_BACKGROUND_BEGIN` on the engine thread via the new `SystemCollector::set_background`. Stretching the tick is safe because the charts are timestamp-anchored (`chart::x_on_axis`) and `AppHistoryDb::observe` already scales by the engine interval; restoring the window forces one immediate sample. The process priority class stays `ABOVE_NORMAL` deliberately — lowering it would weaken the one case a task manager exists for.
  - **`WH_KEYBOARD_LL` was installed unconditionally**, so every keystroke on the desktop was routed through this process even for a user who never enabled the Task Manager replacement, and the callback did `current_exe()` + an HKLM read (2 s cache) on the input path. The hook is now installed only while the IFEO registration is present and removed when it goes, driven by `RegNotifyChangeKeyValue` on the IFEO root (`taskmgr_replacement::ReplacementWatch`; the ROOT, because the `taskmgr.exe` subkey disappears with the registration and a notification armed on it would be lost). `tm-hotkey-hook` keeps the registration and handles `WM_SET_HOOK`; the callback reads one atomic. Worker waits moved from a 500 ms `WaitForSingleObject` poll to `MsgWaitForMultipleObjects` on [trigger, registry-change] with `INFINITE`.
  - **`force_foreground` attached input queues from a thread with no message pump.** `AttachThreadInput` merges two input queues, and a non-pumping partner is how the other application stops processing input; the activation calls can also block on the other side's pump. `tm-hotkey-worker` now pumps (`drain_messages`), and a foreground window that is already hung is never attached to — activation still runs, just without the foreground-lock bypass.
  - **Three system-wide `SetWinEventHook`s, never removed.** `EVENT_OBJECT_REORDER` is gone (it fires for z-order churn inside other processes' list/tree/tab controls, each one a cross-process marshal into this process before the callback could reject it); the remaining foreground/show hooks are stored and unhooked when always-on-top is switched off, instead of living behind a `Once` for the rest of the session.
  - **Broker trace watchdogs outlived their traces.** `spawn_disk_trace_watchdog`/`spawn_net_trace_watchdog` were `OnceLock`-guarded threads polling every 5 s forever; they share `spawn_trace_watchdog` now, which sleeps to the exact idle deadline and returns once it has stopped the session.
  - Measured and deliberately NOT changed, so it is not re-investigated: `DwmGetWindowAttribute(DWMWA_CLOAKED)` is ~20 ns/call (shared section, no `dwm.exe` RPC), so the per-window-per-tick call in `windows_enum` is free; a keyword mask on `Microsoft-Windows-Kernel-Network` is a no-op because all 22 of its events carry IPv4 (0x10) or IPv6 (0x20) — only an `EVENT_FILTER_TYPE_EVENT_ID` filter would narrow it to the eight data events, and that has no automated coverage; PDH is not the per-tick cost (`GPU Engine(*)` = 0.35 ms over 522 instances, `PhysicalDisk(*)` = 0.06 ms), core process enumeration is.
  - Not done: the core service stays `AutoStart`. `DemandStart` would need an unelevated GUI to start a service, which is exactly the privilege boundary the broker exists to avoid crossing.
- 2026-09-19: Released v0.1.12 (tag on `e9b1fdf`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for all four archives (Windows x86_64/ARM64, Linux x86_64/ARM64), `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Release covers: authoritative kernel table zombie eviction without sampler freeze, cycle-safe PPID hierarchy walking, false-positive elimination for "Not responding" status on background games, restored action toast TTL with a "Clear all" stack button, low-latency WH_KEYBOARD_LL hotkey hook handling, and truthful GPU driver version reporting. Verified packaged archives: `taskman.exe` and `taskman-service.exe` in Windows zip, selfcheck verified under Windows and WSL.
- 2026-09-19: Toast lifetime restored, and "Not responding" no longer fires on throttled background games:
  - Action toasts expire again after `TOAST_TTL` (30 s), fading over the last `TOAST_FADE` (600 ms) so one never vanishes mid-glance. 8a36e5b had removed the TTL outright to stop accidental click-dismissal; the close button (the part that fix was actually about) stays, and the expiry is back on top of it. `TaskManApp::update` schedules the repaint that performs the expiry — nothing else wakes an idle app — switching to a 33 ms cadence only once a toast is inside its fade.
  - A stack of more than one toast now carries a "Clear all" button (`app_ui::original::clear_all_button`, `K::ClearAllToasts`) above the newest toast, where it cannot be hit while aiming for a close button. Test note: the FIRST frame of a new egui `Area` lays it out before its anchor applies, so `Memory::area_rect` only reports the resting position from the frame after — a click test must render twice before reading the rect.
  - Fixed the false "Not responding" on a game running at low fps in borderless windowed mode in the background. `IsHungAppWindow` is an EDGE trigger — true the moment a window's thread has not pumped for 5 s, false again the moment it does — so any frame interval above 5 s trips it even though the process is rendering and answers the next click. `tm-platform::win::sampler::NotRespondingHold` now requires the hung state to hold CONTINUOUSLY for `NOT_RESPONDING_GRACE` (10 s) before the status is set: one pumped tick clears the hold, so no frame interval below ~15 s can be reported, while a genuinely wedged process never clears it. The hold is keyed by pid + creation time (a recycled pid starts its own) and pruned to pids that own a window. `windows_enum::record` keeps reporting the raw edge and says so; the sampler is the single choke point every consumer of `ProcessEntry::status` reads through.
  - Open, if the false positive survives: the next corroboration would be per-process GPU activity (evidence the process is still presenting). Deliberately not added yet — it depends on GPU telemetry being demanded, and liveness-by-progress risks the opposite error on a process wedged in a spin loop.
- 2026-09-19: Review pass over the v0.1.10..v0.1.11 work; five defects fixed before shipping:
  - `CpuLoadAccountant::is_process_live` judged liveness from a table that may be STALE. `sample()` leaves `prev` untouched when `NtQuerySystemInformation` fails, so after a failure lasting longer than the 2 s new-process grace every newly started process was absent from it and got evicted from the snapshot — processes silently missing from a task manager. Absence is now evidence only while the table is younger than `PROC_TABLE_MAX_AGE` (5 s).
  - Zombie eviction hid the symptom but left the cause: sysinfo's own `PROCESS_VM_READ` handle is part of what pins a crashed process's `EPROCESS`, and omitting the row does not release it. `should_release_handles` (sampler.rs) recreates `System` again — but only on the first sighting of a given zombie (`Sampler::zombie_pids`) and at most once per `SYS_RESET_COOLDOWN` (15 s), which is exactly what the per-tick version lacked.
  - `hotkey_hook`: `Drop` tore down the worker event BEFORE unhooking, so a callback that had already read `TRIGGER_EVENT` could `SetEvent` a closed — and by then recycled — handle. The hook is uninstalled first now, and `stop_worker` is shared with the two `install` failure paths that previously leaked the event and left `WORKER_RUNNING` set. The worker also captures the handle value instead of re-reading the global it would find cleared.
  - `gpu::adapters` formatted a zero `CheckInterfaceSupport` result as `0.0.0.0`; an adapter with no user-mode driver now reports an empty string, which the Performance page renders as unavailable (core invariant: never a fabricated value).
  - `startup::toggle_item` looked `location` up from the startup cache ON THE WORKER THREAD — a lock both callers hold for the whole frame, with an empty-string fallback if a refresh had replaced the row. Captured at dispatch instead; the failure rollback still runs on the worker.
  - Reviewed and found sound: PPID cycle guards (all four walks), `terminate_handle`'s `GetExitCodeProcess` fallback, `SeDebugPrivilege` activation, the single-instance fast path (CLI helper modes all exit before it; `activate_existing` marks `PROBE_UNRESPONSIVE` so the second probe short-circuits), `StartupImpactTracker`, the dialog key helpers, and the memory composition bar's in-use derivation.
  - Open UX question raised here, resolved 2026-09-19: action toasts no longer expired at all (8a36e5b). `MAX_TOASTS` bounded them at 6, but an ignored toast occupied the corner for the rest of the session; a 30 s TTL and a "Clear all" button now answer it.
- 2026-09-18: Ghost/zombie process eviction, PPID cycle detection, and sampling freeze fix:
  - Eliminated sampler 100% CPU lockup and process page freeze caused by `self.sys = System::new()`: recreating `sysinfo::System` inside the sampling loop when dead PIDs were found forced a full system process re-enumeration on every tick. Because external handles (from Steam, Discord, RTSS, Defender, or WER) linger on exiting/zombie processes, Toolhelp continued enumerating them, making `dead_pids` non-empty on every single sample. This caused continuous LSASS SID lookups (`LookupAccountSidW`) and process memory reads across all 300+ processes, starving the engine thread (`tm-engine`) in heap teardown and freezing the UI. Removed the per-tick `System::new()`. (Superseded 2026-09-19: the recreation is back, but gated on the FIRST sighting of a given zombie and a 15 s cooldown, so the per-tick storm cannot recur.)
  - Eliminated infinite loop in `refine_categories_and_group_apps`: attached debugger (`cdb.exe`) to running frozen TaskMan instance and inspected `tm-engine` thread, finding RIP stuck at `taskman+0x72338d` in the app-root ancestor walk (`loop { ... cur = pi; }`). On Windows, Toolhelp parent PIDs can be cyclic due to PID reuse or parent spoofing (`PROC_THREAD_ATTRIBUTE_PARENT_PROCESS`). When a windowed process or game (e.g. Alan Wake 2) exited and its window was destroyed, walking upward through windowless non-core background ancestors entered cyclic PPID loops with zero cycle detection, spinning at 100% CPU indefinitely and preventing any snapshots from being published. Added `seen_in_walk: HashSet<usize>` to break cycles and exported canonical `is_plausible_parent` (`tm_core::model::is_plausible_parent`) to reject traversals into reused PIDs from the future across `sampler.rs`, `processes.rs`, and `details.rs`.
  - Added authoritative NT kernel process table liveness check (`CpuLoadAccountant::is_process_live` in `tm-platform::win::cpu_load`) using `NtQuerySystemInformation(SystemProcessInformation)`, the exact source table queried by native Windows Task Manager. Tolerates 1-second timestamp skew while rejecting PID reuse.
  - Fixed zombie game processes (e.g. Alan Wake 2 stuck in driver/GPU rundown) lingering in Details: previously, eviction was gated on `threads <= 1 && is_process_terminated`. Terminating games often keep driver-created threads or fail `OpenProcess` with `ERROR_ACCESS_DENIED`/`STATUS_PROCESS_IS_TERMINATING`. Now processes are omitted and their attribute/image path caches purged if `threads == Some(0)`, or `is_process_terminated(pid_u)`, or `!is_process_live(pid_u, start_epoch_s)` (with a 2-second grace period for newly spawned processes). Added `ImagePaths::remove(pid)` for immediate path eviction.
- 2026-09-18: WH_KEYBOARD_LL hotkey hook responsiveness and test isolation:
  - Optimized `WH_KEYBOARD_LL` low-level keyboard hook in `tm-platform::win::hotkey_hook`: elevated hook thread priority to `THREAD_PRIORITY_HIGHEST` to prevent scheduling delays from lagging system-wide keyboard input; decoupled window raising (`force_foreground`, `AttachThreadInput`, and UI signals) from the synchronous hook callback onto an asynchronous background worker thread (`tm-hotkey-worker`) driven by an auto-reset Win32 event; replaced mutexes with lock-free atomic debounce (`GetTickCount64`), and cached the IFEO replacement check with a 2-second TTL. The hook callback now returns in <1 microsecond with zero blocking operations.
  - Isolated minidump unit tests in `tm-platform::win::process_ops`: spawned an isolated dummy child process (`cmd.exe`) and waited for child initialization before dumping, preventing `MiniDumpWriteDump` from suspending test runner threads and deadlocking against parallel tests holding internal loader/MUI locks.
- 2026-09-18: Released v0.1.11 (tag on `cb495dd`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for all four archives (Windows x86_64/ARM64, Linux x86_64/ARM64), `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Release covers: deliberate toast dismissal via an interactive close button (no auto-timeout or accidental text-click dismissal), service `SeDebugPrivilege` for elevated termination with enriched diagnostics, kernel memory composition visualization, dedicated/shared GPU metrics, measured startup impact, keyboard-navigable context menus, safe dialog keyboard defaults (Esc and unfocused Enter default to Cancel/Safe), and single-instance coordination improvements. Verified packaged archives: `taskman.exe` and `taskman-service.exe` in Windows zip, selfcheck verified.
- 2026-09-18: Process termination and core service privilege improvements:
  - Investigated and addressed `TerminateProcess: Zugriff verweigert (0x80070005)` on hung gaming processes (e.g. Alan Wake 2 hanging during GPU/D3D12/driver teardown). When a process is already shutting down, the Windows NT kernel (`PspTerminateProcess`) returns `STATUS_PROCESS_IS_TERMINATING` (0xC000010A), or if a driver created a system thread in the address space (`PsCreateSystemThread`), `PspTerminateThreadByPointer` returns `STATUS_ACCESS_DENIED` (0xC0000022). Both map via `RtlNtStatusToDosError` to Win32 `ERROR_ACCESS_DENIED` (0x80070005). User-mode termination (even running as `NT AUTHORITY\SYSTEM` with `SeDebugPrivilege`) is explicitly rejected by the Windows kernel to prevent BSODs and state corruption.
  - Updated `tm-platform::win::process_ops::terminate_handle`: if `TerminateProcess` fails, query `GetExitCodeProcess`; if `exit_code != STILL_ACTIVE`, the process has already terminated and the call succeeds (`Ok(())`). If still active, enriched the `ERROR_ACCESS_DENIED` error message with diagnostic context clarifying that the process is stuck in kernel/driver teardown or contains protected driver threads and cannot be killed from user mode even as SYSTEM.
  - Enabled `SeDebugPrivilege` at `tm-service` startup and in `open_destructive_process_verified`: SCM configured `SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO` with `SeDebugPrivilege`, but privileges start disabled in the token by default. Activating it at service launch and before destructive handle operations ensures worker threads have active debug privileges across sessions and restrictive ACLs.
- 2026-09-18: GPU and memory page improvements:
  - Removed superfluous shared memory graph on GPU page while retaining dedicated VRAM chart and shared memory bytes in page-bottom key-value statistics.
  - Software renderers (Microsoft Basic Render Driver) are filtered out during DXGI adapter enumeration in `tm-platform::win::gpu::adapters` whenever physical/hardware GPU devices are present; populated GPU driver version through DXGI `CheckInterfaceSupport(&IDXGIDevice::IID)`.
  - Fixed memory composition bar in-use calculation in `tm-app::tabs::performance::memory_composition_used`: `mem.used_bytes` is already `total - available` (active + modified) and does not contain standby cache; in-use memory is computed from `mem.total_bytes - (modified + standby + free)` so the legend below the bar reports true active memory rather than 0 B.
  - Interactive GPU metrics selection: `caption_dropdown` allocates an interactable arrow/dropdown target with hand cursor and hover highlighting; unified `menu::dropdown_menu` to handle both primary click toggle (anchored below the button) and secondary click open (at pointer), resolving a popup collision where concurrent dropdown and context menu calls caused left-clicks to immediately close and right-clicks to spawn two duplicate menus.
- 2026-09-18: Single-instance detection and prevention improvements: in `tm-platform::win::instance::handshake`, responsive windows (`window_responds == Some(true)`) are now treated as `Activation::Activated` with forced foregrounding, preventing duplicate instances when `ack` was consumed by a concurrent launch or delayed by modal tray menus / dialogs; re-checked `process_alive` on wait expiry to drop dead-instance timeout from 5.5s to 1.5s; added fast-path `activate_existing()` in `tm-app::main` prior to `redirect_to_installed_gui` to avoid binary SHA-256 hashing and SCM queries when an instance is already running; added `--instance-unresponsive` forwarding during auto-elevation so elevated child instances do not repeat a 5.5s probe against a known unresponsive instance.
- 2026-09-18: Integrated debug/developer tool discovery and local path overrides from `aufkrawall/llm-prompt-templates`: added `tools/discover-debug-tools.ps1` (with discovery for Windows SDK debuggers/signtool, MSVC, LLVM, Sysinternals, media/capture, Windows Performance Toolkit/ETW, and Rust verification tools) producing `%LOCALAPPDATA%\LLMDebugTools\debug-tool-manifest.json`, added `tool-paths.example.env`, updated `.gitignore` to keep local tool manifests/overrides uncommitted, and synchronized `AGENTS.md` and `llm-wiki/debug-tools*.md` tool resolution precedence.
- 2026-09-14: Released v0.1.10 (tag on `48030f0`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for all four archives (Windows x86_64/ARM64, Linux x86_64/ARM64), `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Release covers: Private Working Set aligned per-process memory by default, explicit `Memory (active private working set)` column labeling and tooltips, comprehensive RAM metrics in Details (added `SharedWorkingSet` alongside `WorkingSet`, `PeakMemory`, and `Commit`), Process Properties statistics updates, real-time crash dump progress dialog with instant cancellation, and tray hotkey debounce fixes. Verified packaged archives: `taskman.exe` and `taskman-service.exe` pass `--selfcheck` in the Windows zip (reporting `version=0.1.10`).
- 2026-09-14: Explicit Private Working Set labeling and comprehensive RAM measurement columns: Details column picker and table header now explicitly title the default memory metric as `Memory (active private working set)` (`ColMemoryPrivateWs`), matching Windows Task Manager. Added `ColumnId::SharedWorkingSet` (`shared_working_set_bytes` = `working_set - mem_bytes`) to Details columns and properties dialog alongside `WorkingSet`, `PeakMemory`, and `Commit`. Header cells across `tablekit` now support localized tooltips (`TmColumn::with_tooltip`); the Processes and Users tab Memory header tooltip explains that it shows Private Working Set and directs users to Details for Working Set, Peak, Shared, and Commit metrics.
- 2026-09-14: Per-process memory metric aligned to Private Working Set by default: `SYSTEM_PROCESS_INFORMATION.WorkingSetPrivateSize` (offset 8) is extracted in `cpu_load.rs` and populated into `entry.mem_bytes` across Windows sampling, matching native Windows Task Manager (Processes & Details tabs). Total Working Set is preserved in `ProcessEntry::working_set_bytes` and exposed as an optional Details column `ColumnId::WorkingSet` and in process properties.
- 2026-09-14: Process crash dump creation progress dialog and responsive cancellation: `MINIDUMP_CALLBACK_INFORMATION` with `CancelCallback` periodically checks `DumpProgressTracker::is_cancelled()`, immediately terminating `MiniDumpWriteDump` upon user request. Bytes written are polled via `GetFileSizeEx` on the open dump file, driving an egui progress modal with percentage, estimated completion, MB/s throughput, and elapsed time. On cancel, partial dumps are removed and the `DUMP_TYPE_REDUCED` fallback is skipped.
- 2026-09-14: Hotkey hook Ctrl+Shift+Esc double press fix: `CONSUMED_DOWN` in `hotkey_hook.rs` debounced auto-repeats on `WM_KEYDOWN` but was only reset on `WM_KEYUP` within the `is_ctrl && is_shift` guard. If a user released Ctrl or Shift before Escape, `CONSUMED_DOWN` was stranded `true`, causing the subsequent hotkey invocation to be debounced and swallowed without showing the window until pressed a second time. Fixed by resetting `CONSUMED_DOWN` and consuming `WM_KEYUP` on Escape release regardless of modifier state, backed by a 1000ms watchdog for stale down states.
- 2026-09-14: Process dumps now offer Minimal, Limited, Normal, and Full options via a context submenu on Processes and Details matching System Informer / Process Hacker. `DumpType` in `tm-core::model` drives `process_ops::create_dump_file` flags (`DUMP_TYPE_MINIMAL`, `DUMP_TYPE_LIMITED`, `DUMP_TYPE_NORMAL`, and `DUMP_TYPE_FULL`), with fallback to `DUMP_TYPE_REDUCED` on address space access failures.
- 2026-09-13: Fullscreen 3D game Ctrl+Shift+Esc interception: Windows suppresses shell RegisterHotKey (preventing Explorer from launching taskmgr.exe / IFEO debugger) when exclusive or borderless fullscreen games hold focus. Fixed by installing a dedicated WH_KEYBOARD_LL low-level keyboard hook on thread `tm-hotkey-hook` gated by `is_replacement_enabled()`, combined with `force_foreground` (`AttachThreadInput` + `SwitchToThisWindow`) to bypass fullscreen foreground lock restrictions.
- 2026-09-12: Scroll anchoring follows the MAJORITY displacement of the previously visible rows instead of one row's, and a viewport parked at the top stays there; sorting Processes by CPU load no longer walks the list downwards as rows re-rank.
- 2026-09-08: Linux parity + release validation: the collector no longer lists threads as processes (sysinfo 0.39 keeps `tasks` enabled by default) and thread counts include the leader; Linux sub-pixel AA follows fontconfig `rgba` (`rgb`/`bgr` only); `build.py` warns that the static-musl fallback is headless-only; v0.1.3 ships a GUI-capable glibc Linux artifact validated under WSLg.
- 2026-09-08: Published TaskMan v0.1.2 for Windows x86_64 and Linux x86_64 (static musl PIE); both archives and their SHA-256 checksums are on GitHub. Release publication steps are now in `build.md`.
- 2026-09-08: Processes/Details scroll stability: `tablekit::scrolled_rows` anchors the viewport to the top visible row identity across model rebuilds (new/removed processes, tree expand/collapse), and Processes ordering is deterministic (creation-order snapshot sort plus pid tie-breaks) so equal-valued or same-named rows no longer reshuffle every sample.
- 2026-09-08: Security audit pass: the broker's installing SID must resolve to a user account (group/alias SIDs rejected), file-log verification no longer gates broker startup (a planted `ProgramData\TaskMan\logs` entry could disable the privileged control plane), Win32 scratch buffers are pointer-aligned (`aligned.rs`), Windows release binaries are CET-compatible, `build.py --audit` runs cargo-audit/gitleaks, and `tm-core` denies `unsafe_code` while `tm-platform`/`tm-app` deny `unsafe_op_in_unsafe_fn`.
- 2026-09-08: `python build.py` now always builds the Linux x86_64 release too: glibc via `cross`/`cargo-zigbuild` when present, otherwise a self-contained static musl PIE linked by the bundled `rust-lld` (rustup std only, no zig/Docker). Fixed `crates/tm-app/build.rs` using HOST `cfg`, which attached the Windows `.res` to Linux links. Linux artifact verified by `--selfcheck` under WSL.
- 2026-09-08: Full-repository audit fixes: non-Windows backends compile again (`cargo check --target x86_64-unknown-linux-gnu` / `aarch64-apple-darwin`), and `build.py --check` now runs those cross-target checks (CI installs both targets). MSRV corrected to 1.88 (let-chains/`as_chunks`), release `--remap-path-prefix` also strips the checkout root, config/history reads are capped, and the ETW properties buffer is word-aligned.
- 2026-09-08: Agent/template alignment: generalized the security-audit tool inventory (removed captureengine-era DX12/hook content), merged missing upstream agent rules into AGENTS.md/CLAUDE.md, filled the codestyle page, and completed the wiki catalog.
- 2026-09-08: Run dialog focus state now has an explicit Command default, satisfying egui IdTypeMap temporary-state removal requirements while keeping initial keyboard focus semantics centralized.
- Run-new-task dialog now owns a native-style keyboard focus loop: Tab/Shift+Tab cycle command, elevation checkbox, Cancel, Browse and OK; Enter invokes the focused push button or default OK; Space toggles/activates focused controls; Escape cancels; the command edit is focused only while it is the active stop.
- 2026-09-08: Details gained optional Network / Network receive / Network send columns. PROCESS_NET demand now follows those visible columns and stays active while Process Properties is open, fixing blank live network statistics there without running the ETW session continuously on Details.
- 2026-09-08: Process Properties now summarizes mitigations with System Informer-style qualifiers (permanent DEP, high-entropy ASLR, prohibited/disabled wording, CF Guard and stack protection), and module inventory uses the authenticated LocalSystem broker for identity-bound SYSTEM/service inspection with bounded responses.
# Recent Activity

## 2026-09-17 — UX overhaul across dialogs, tabs, Performance and Startup

Planned from a UX audit against native Task Manager conventions; implemented
and committed as ten reviewable commits (batches 1–7).

- **Dialog keyboard contract.** New `app_ui::consume_dialog_keys` /
  `dialog_key_decision` / `dialog_button_row` in `app_ui/original.rs`. Every
  confirmation dialog consumes its keys BEFORE `Window::show` (egui's built-in
  Enter/Space activation on a focused button would otherwise double-fire) and
  the SAFE button owns the default: Escape and an unfocused Enter resolve to
  Cancel/Close, and a focused but DISABLED primary still falls back to safe.
  `process_end_dialog` therefore now focuses **Cancel** (it used to default to
  End task, so Enter killed the selected processes); the UAC dialog's
  non-consuming `key_pressed` (Enter = destructive Apply, and keys leaked to
  later dialogs) is gone. Applied to Settings, Run task (unchanged), End task,
  UAC, session logoff, affinity, unload confirm, Startup properties, Select
  columns, Process properties and the modules dialog.
- **Toasts** stack by their measured frame heights instead of a fixed 46 px
  step (a wrapped message used to overlap the toast below it), persist until
  deliberately closed via an 'x' button (no automatic timeout), and do not
  close when clicking message text.
- **Services**: the row menu gates Start/Stop/Restart on the service's actual
  state (Start on a running service was a guaranteed error toast) with
  hover explanations, stopped services show "—" in the PID column, and
  Stop/Restart park behind a confirmation (`pending_service_control`).
- **Users** row menu is always attached; without the session-control
  capability its actions render disabled with an explanation instead of
  right-clicking into silence. **App History** confirms "Delete usage history"
  and explains its unavailable network cell. **Startup** reverts an optimistic
  enable/disable flip inside the worker job when the SCM write fails.
- **Double-click** on a Processes row opens it on Details; a group row carries
  every member (`PendingDetailsFocus` now holds a target list whose first entry
  is the primary, consumed by `Selection::select_exact`). "Go to details"
  shares the semantics.
- **The top search strip renders drag regions only on Performance** — the box
  was permanently visible there but dead (the page has no search) — and
  Alt/Ctrl+F no longer targets it on that tab. Empty filtered tables draw a
  centered "no matches" message (`scrolled_rows` gained `empty_message`).
- **i18n**: the Settings "Advanced"/Task-Manager-replacement block, the
  move-column chevron tips, the L1/L2/L3 labels and "SSID:" are localized
  (DE/EN) instead of hardcoded English.
- **Truncation tooltips**: `TmTable::text_cell` reports whether the text was
  clipped; Details, Services, Startup, Modules and the Processes name column
  attach the full value to the row tooltip (lowest precedence after the
  status/unknown-cell tips).
- **Menu keyboard navigation**: a keyboard-opened menu hands focus to its
  first enabled entry; arrows/Enter/Space then ride egui's focus system.
  The request is stored against the POPUP id, because a popup's first frame is
  a sizing pass where `ui.is_enabled()` is false for every entry — a bare flag
  was consumed by that pass and never applied.
- **Details**: unavailable "—" cells (network / disk active time / GPU) explain
  themselves under the pointer via per-row unknown flags plus the
  processes-style pointer containment; the Name header documents the 3-state
  sort and the tree state draws a branch glyph (`Icon::Hierarchy`) where the
  sort caret would be, since hierarchical is a state with no arrow.
- **Performance**: Memory/Disk/Network graphs answer right-click with a
  time-window menu (CPU/GPU keep theirs); the selected resource persists
  (`perf_selected_key`); GPU memory is two graphs (dedicated scaled to VRAM
  capacity, shared scaled to peak with a half-of-RAM floor) fed by a named
  `GpuHistoryPoint`; the stats block labels capacity as capacity.
- **Memory composition bar** on the Memory page (in use / modified / standby /
  free + numeric legend) from `NtQuerySystemInformation(SystemMemoryListInformation)`
  — a hand-written class constant and struct with a live kernel test, filled
  into the new `MemoryInfo` fields. Omitted entirely when unreported.
- **Measured Startup impact** replacing the permanent "Not measured":
  `tm-core::startup_impact` folds per-tick deltas of the kernel's CPU time and
  IO_COUNTERS bytes into per-image totals across the boot window (120 s),
  classifies with Microsoft's documented thresholds (Low < 300 ms and
  292 KB, High > 1 s or 3 MB), persists per image and joins by resolved
  command target. Research finding that shaped it: startup impact is NOT in
  SRUM (whose tables carry hourly App History aggregates), so it cannot be
  read from there; the measurement is ours, and a session that misses the
  window leaves the column honestly unmeasured.
- Cross-target break caught by the release gate: the impact join called the
  Windows-only startup module from shared tab code; resolution is now
  platform-gated.
- Gate: `python build.py --check` green (fmt, clippy -D warnings, fork gates,
  workspace tests incl. the live page-list test, host + Linux release,
  packaging).

## 2026-09-14 — Process crash dump creation progress status and responsive cancellation

Writing process memory dumps (especially Full dumps of multi-gigabyte processes) can take substantial time. Previously, dump generation was an unmonitored background task with no user-visible progress indication, nor any mechanism to cancel an in-progress dump that was consuming disk space or I/O bandwidth.

### Architecture & Implementation

1. **Progress Tracking & Instant Cancellation (`tm-core` & `tm-platform`):**
   - Introduced `DumpProgressTracker` in `tm-core::model` holding atomic cancellation (`request_cancel`, `is_cancelled`) and byte counter (`bytes_written`, `set_bytes_written`).
   - Extended `ActionSink` with `create_dump_file_with_progress`.
   - Configured `MiniDumpWriteDump` with `MINIDUMP_CALLBACK_INFORMATION` using `CancelCallback` (`CallbackType == 6`).
   - If `tracker.is_cancelled()` is true, the callback sets `Cancel = TRUE`, causing `MiniDumpWriteDump` to abort immediately with `ERROR_CANCELLED` (< 1 ms latency).
   - Real-time progress is captured by querying `GetFileSizeEx` on the open dump file handle every 32 callbacks (~a few milliseconds interval), updating `tracker.set_bytes_written(...)`.
   - Clean abortion: On cancellation, `create_dump_file_with_progress` skips any fallback to `DUMP_TYPE_REDUCED`, closes the file handle, deletes the partial dump file from disk, and returns `Err(TmError::Canceled)`.

2. **Progress Modal UI & Repaint Driver (`tm-app`):**
   - Added `ActiveDump` state to `TaskManApp` storing tracker, target PID, process name, dump type, output path, estimated total bytes (derived from `commit_bytes` or `mem_bytes`), start time, and a status receiver.
   - When an active dump is running, `logic()` schedules a 50ms repaint timer for smooth progress animation and real-time throughput / elapsed time display.
   - Rendered modal dialog `dump_progress_dialog` showing:
     - Target process name, PID, dump type, and destination file path.
     - Animated `egui::ProgressBar` with percentage (if estimated total is known) or pulsing bar.
     - Written bytes vs estimated total (e.g. `142.5 MB / 1.20 GB (11%)`).
     - Write speed (MB/s) and elapsed time formatted as `MM:SS`.
     - Prominent "Cancel" button, Esc key shortcut, and window close button wired to `tracker.request_cancel()`.
     - Upon cancel, the dialog indicates "Cancelling..." until the background worker finishes cleanup, then shows completion/cancellation notice with a dismiss button.

## 2026-09-12 — CPU-sorted list walked downwards under the viewport

Reported as "when sorting for cpu load, the list can scroll jump down, so you
can't track the process with the highest cpu load".

`AnchorState::restored_offset` followed ONE row: the selected row if it was on
screen, else the topmost surviving one. That is right for an edit (a spawn or
exit above the viewport moves every row alike) but wrong for a re-rank: with a
live sort key the tracked row trades places with its neighbours every sample,
and the viewport was dragged after it a few rows at a time, always away from
where the user was looking. The screenful-sized `max_shift` guard only caught
wholesale reorders, not this drift.

The displacement is now read from ALL remembered rows:

1. Match every remembered identity in ONE pass over the model, take each
   row's shift, and use the longest run of equal shifts — but only when it
   covers more than half the survivors. An insert/remove moves every
   remembered row by the same amount (clear majority, followed exactly);
   re-ranking scatters the shifts around zero (no majority, viewport stays).
2. `prefer_key` became a GUARD rather than the driver: the shared shift is
   replaced by the selected row's own only when it would push that row out of
   the viewport. A selection that moves while staying visible no longer
   scrolls the list.
3. A viewport parked at the very top stays at the top. Nothing above it can
   shift it, and a process taking over rank 1 must be shown rather than
   scrolled past — which is the whole point of watching a CPU-sorted list
   from the top.

Tests: `live_sort_churn_does_not_drag_the_viewport`,
`selection_does_not_drag_the_viewport_while_it_is_visible`,
`a_viewport_at_the_top_stays_at_the_top` (plus the 2026-09-08 anchoring tests,
unchanged).

## 2026-09-11 — Performance graphs did not reach their own left edge

Reported as "resizing the window horizontally beyond some size leaves a gap
on the left side of some graphs". The gap was always there; it is a fixed
FRACTION of the axis, so it only becomes a visible notch once the chart is
wide.

The rolling charts anchor x to the CONFIGURED window (`chart::TimeAxis`):
the axis opens at `newest - window`. Samples land wherever the sampler
ticked, so unless the interval divides the window exactly, the oldest sample
INSIDE the window sits short of that edge — up to one full interval, i.e. up
to `interval / window` of the chart (~1.7 % at the 1 s / 60 s defaults, ~22
px on a maximized page). `visible_slice` handed the charts only in-window
points, so the series had nothing to draw the crossing segment from and
simply started late. Card sparklines were unaffected (they space samples by
index), which is why only "some graphs" showed it.

Fix, in two halves that only work together:
* `visible_slice` now also carries the one point just BEFORE the window.
* `chart::x_on_axis` computes a SIGNED offset, so that lead-in point plots
  LEFT of the rect and the segment entering the chart covers the edge at the
  data's true slope. It used to `saturating_sub` onto the edge, which draws
  the same picture as having no lead-in at all.

The painter's clip rect trims the overhang. The hover readout must not lock
onto the off-axis point (its marker would be clipped away, leaving a value
with no marker), so both charts clamp the picked sample to
`first_on_axis`, and the readout pin is now released against the axis start
rather than against the oldest plotted sample.

Same pass: the Performance cards' mini graphs went from 62x40 to 74x48 (same
1.55 aspect, 8 px inset in the 64 px card) — a 40 px cell read as a
thumbnail next to a text block of a 17 px title over two 13 px lines.

## 2026-09-11 — CI red again: a lint only the stable toolchain fires

The winit-asset fix cleared the fork gate, and the same run then failed on
the step before it: `cargo clippy --workspace -- -D warnings` rejected
`for i in 0..VALUE_COLS` in `normalize_heat` (`tabs/processes.rs`) with
`needless_range_loop`. `build.py --check` had been green locally, because
the dev box's nightly 1.99 clippy does not fire that lint there and CI runs
stable 1.98 — the local gate structurally could not catch it. Recorded in
build.md § CI along with the `cargo +stable clippy` command that reproduces
CI, and the stable toolchain is now installed locally so it can be run.

The loop is gone rather than silenced: `d.heat` is built in one
`std::array::from_fn`, which is what the loop meant (heat is a function of
the logical column index) and what `tabs/users.rs` already does for its
per-column arrays. Same expression, same values. Verified both ways under
stable 1.98.1 — the old code reproduces the error, the new code is clean —
plus a full `python build.py --host-only --check`.

## 2026-09-11 — CI red: vendored winit example assets were never committed

`tools/check-fork.ps1` failed on CI with four `couldn't read
examples\data/icon.png` errors from `vendor/winit/examples/window.rs`
(`include_bytes!`), which stopped the gate before the winit tests ran. The
files exist locally — the vendored tree was unpacked in place — but the
repo-wide `*.png` rule in `.gitignore` matched them, so they were never
tracked and a fresh checkout has none of them.

Scoped the ignore with `!vendor/**/*.png` (it is meant for screenshots and
capture output, not vendored source) and committed the four assets, 3.5 KB
total. `vendor/egui`'s equivalents were already tracked, which is why only
winit broke. Verified on a detached worktree of `HEAD`: clippy
`--all-targets -D warnings` and `cargo test` both pass on a clean checkout.

## 2026-09-11 — The Disk column was zero for half the process list

User report: `BackgroundDownload.exe` showed `0 MB/s` in the Disk column while
native Task Manager showed about 200 KB/s for it. Measured with
`\Prozess(*)\E/A-Datenbytes/s`: 205 KB/s, real.

Same root cause as the image-path bug earlier today. `disk_read_bps` /
`disk_write_bps` came from sysinfo's `disk_usage()`, which is
`GetProcessIoCounters` and needs a process HANDLE — so every SYSTEM or
elevated process reported a flat, measured-looking ZERO. The
`SYSTEM_PROCESS_INFORMATION` table `cpu_load.rs` already reads every tick
carries `ReadTransferCount`/`WriteTransferCount` for every process; the Disk
column now takes them from there and keeps sysinfo only as a fallback.
Coverage went from roughly half the list to 191/241. `OtherTransferCount` is
deliberately excluded — native Task Manager leaves ioctl payloads out of its
Disk column too.

`format_rate_mb` also rounded anything under 51 KB/s to "0,0 MB/s", which is
indistinguishable from idle — the exact thing the column exists to tell apart.
It now prints "<0,1 MB/s", the convention the Network column already used.

What the two disk columns mean, for the record: **Disk** is I/O BYTES the
process requested (cache hits, pipes and sockets included — this is what
native TM shows), **Disk activity** is its share of the time the disks were
really busy (ETW). A process can top one and not the other; that is the point
of having both.

## 2026-09-11 — Draggable Processes columns (and the crash that came with them)

The Processes page's numeric columns can now be dragged into any order in the
header, persisted under `[columns.processes.order]`. `tablekit` gained an
opt-in gesture (`TmTable::reorderable(range)` + `take_reorder`) so the page
owns its ordering; the drag source lives in egui context memory because the
table is rebuilt every frame while the pointer is down, and the drop slot is
CLAMPED into the reorderable range rather than rejected, so dragging left past
Name parks at the first movable slot.

Name and Status are pinned deliberately: `heat_cells` paints the blue band as
one contiguous span and the Name cell owns the tree chevron.

The important internal rule: `RowData::values`/`heat` stay in a fixed LOGICAL
order and `State::sort_col` is a logical index. Only the UI layer knows the
user's permutation (`State::value_order`), so dragging a column never
re-sorts the table and never disturbs the aggregation, caching or tests.

Two defects surfaced while wiring it:

* `sort_entries` matched columns 1..=5 by hand, so sorting by Disk activity or
  GPU — added after that match was written — silently fell through to sorting
  by NAME. Replaced by an arm over every value column.
* Widening `Aggregates::strings` to six machine totals CRASHED the Users page:
  its auto-fit loop wrote `fit[i + 2]` per total, and Users has four numeric
  columns in a six-column table. Both tabs now zip against
  `TmTable::numeric_indices`, which cannot overrun in either direction.

## 2026-09-11 — Identity of the processes that will not open

User report: Process Properties showed `Path: —` for `BackgroundDownload.exe`,
the SYSTEM process they had just identified as the disk hog. Session ID and
Platform were blank too, while Image type and mitigations were filled in — the
tell that the broker's identity-bound reads worked and the local ones did not.

Every ordinary path source needs a HANDLE: sysinfo, `QueryFullProcessImageNameW`,
the PEB. An unelevated session cannot open a SYSTEM or elevated process at all,
which is roughly half a Windows process list — measured here, only 50 % of
processes had a path. `NtQuerySystemInformation(SystemProcessIdInformation)`
(class 88) answers for any PID without a handle; it returns an NT device path,
translated back to a drive letter via `QueryDosDeviceW`. Coverage went to
270/273, the remainder being kernel pseudo-processes that genuinely have no
image. Pinned by two live tests (our own path must match `current_exe`, and
`wininit.exe`/`services.exe` must resolve) plus an integration threshold that
catches a regression to the handle-only era.

Session ID had the same shape and a sillier cause: the kernel-table fallback
`cpu_load::session_id_of` already existed and was only ever used to infer a
user name, never assigned to `ProcessEntry::session_id`. Platform (`wow64`)
followed for free once the path resolves, since it reads the PE header.

Command line still requires a handle and stays "—" for those processes.

## 2026-09-11 — Disk attribution, cursor-anchored graph readout, byte units

User report, five parts: only the CPU core tiles showed a hover value and its
position was unreliable; the CPU graphs looked blurry; Ethernet was quoted in
kbps; the Ethernet readout did not say which series was send and which
receive; and nothing on Processes/Details identified the process behind the
Performance page's disk Active time.

**Readout.** `Response::on_hover_text` anchors its tooltip to the WIDGET rect,
so on a 700 px chart it lands near a corner — and at a different corner per
chart, which is what made it read as "only some graphs have this".
`chart.rs::readout` paints on the tooltip layer at the pointer instead, with a
colour swatch + name per series, the hovered sample's age and a vertical
marker. Pinned headlessly by
`chart::tests::hovering_paints_a_readout_next_to_the_cursor`, which asserts a
new shape appears within 40 px of the cursor.

**Blur.** Chart rects come out of egui layout at fractional point
coordinates — the per-core grid's cell size is `(width - gaps) / columns` — so
a 1 pt border straddled two device-pixel rows and `painter_at` clipped it at a
fractional boundary. Frames are now `round_to_pixels`, hairlines
`round_to_pixel_center`, and every hairline is exactly `1 / pixels_per_point`
wide.

**Disk attribution.** `IO_COUNTERS` cannot answer it (cache hits, sockets,
named pipes in; paging I/O out), so `win/disk_etw.rs` enables
`Microsoft-Windows-Kernel-Disk` and sums `HighResResponseTime` per process.
Attribution is by `IssuingThreadId`, because disk events complete in whatever
context the DPC ran in and their header PID is usually System; the session
therefore also enables `Microsoft-Windows-Kernel-Process` thread events
(keyword `0x20`, verified with `wevtutil gp`) and seeds a tid->pid map from a
ToolHelp snapshot. Unmappable requests go to an unattributed remainder that
stays in the share denominator. The provider's time unit is undocumented, so
only ratios are ever published. Hosted by the broker at protocol v4, exactly
like the network trace; `win/etw.rs` now owns the session plumbing both use.

Free alongside it: `IO_COUNTERS` operation counts and `HardFaultCount` from
the kernel table `cpu_load.rs` already reads every tick, exposed as
`I/O operations/s` and `Hard faults/s` on Details. Offsets pinned against the
`windows` crate's declared layout AND against a live table
(`live_kernel_table_yields_plausible_io_counters`).

**Wrong provider, found the same day.** The first cut enabled
`Microsoft-Windows-Kernel-Disk` and decoded 52-byte records ending in
`IssuingThreadId`. That field belongs to the CLASSIC kernel `DiskIo` record;
the manifest provider's template is `DiskNumber, IrpFlags, TransferSize,
Reserved, ByteOffset, FileObject, IORequestPacket, HighResResponseTime` and
stops there — confirmed by reading the `WEVT_TEMPLATE` resource out of
`Microsoft-Windows-System-Events.dll`, since `wevtutil` does not print
templates. Every record was therefore rejected, nothing was attributed, and
the column reported 0 % for every process while C: sat at 100 % — a fabricated
measurement. Two fixes: the events now come from `SystemIoProviderGuid` +
`SystemProcessProviderGuid` on a SYSTEM-LOGGER session (the documented way to
reach the kernel providers without seizing the global "NT Kernel Logger"),
where the classic layout the decoder already implements is the right one; and
a window with records but zero decodes is reported as UNKNOWN, never as zero,
with a rate-limited warning naming the rejected payload length. `DiskWindow`
carries `events_seen`/`events_decoded` through the broker (protocol v5) and
`--selfcheck` prints them, so this failure mode is diagnosable from one
headless run instead of a debugger.

Open: the `Kernel-Disk` payload offsets are proven only by
`integration::disk_trace_attributes_real_requests_to_the_issuing_process`,
which needs elevation. `--selfcheck` reports `process_disk_readings` and
`process_disk_busiest_pct` so an elevated headless run shows whether
attribution worked.

**Hover index.** Drawing a marker on the sample the readout describes exposed
a second bug: the index came from `t0 as f32 + frac * span as f32`, and
timestamps are epoch milliseconds (~1.8e12) where one f32 step is ~131 s. The
query time rounded to a fixed point regardless of the cursor, so the readout
described a sample far from the pointer and its age just grew as newer samples
arrived. `nearest_sample` does it in u64/f64 and rounds to the closer
neighbour; verified on the real window (left edge of a 40 s history "vor 40 s",
right edge "vor 8 s").

**Link speed was 8x too high.** `NetworkInfo::link_bps` is BITS per second
(`TransmitLinkSpeed`, Linux `sysfs` `speed`), but `format_mbit` multiplied by
eight to convert bytes, so a gigabit adapter read "8000 MBit/s".
`format_link_speed` takes bits.

Also in this pass: Ethernet throughput moved to KB/s / MB/s everywhere except
the negotiated link speed (now Gbps-aware); byte-rate charts scale to a
rounded maximum instead of the raw peak, which used to rescale the whole curve
every tick; and the Performance captions stopped hardcoding "60 seconds" while
the graph window is a setting.

## 2026-09-09 — Hidden UWP hosts left Apps for Background

User report: `SystemSettings.exe` with no visible window and
`TextInputHost.exe` showed under Apps. Root cause in `windows_enum.rs`: both
UWP window classes were exempt from the `DWMWA_CLOAKED` filter, so ANY visible
`Windows.UI.Core.CoreWindow` counted as an App window. Measured on this
machine (`EnumWindows` + `DwmGetWindowAttribute` probes):

| state | frame | app's CoreWindow |
| --- | --- | --- |
| open | uncloaked, hosts the CoreWindow as a child | child of the frame |
| minimized | uncloaked, iconic, no child | top-level, cloaked (2 = shell) |
| closed but resident | cloaked (2), no child | top-level, cloaked (2) |
| `TextInputHost.exe` | none | top-level, cloaked (2), permanently |

So a cloaked `CoreWindow` proves nothing on its own, and the minimized case
cannot be recovered from the frame alone (it belongs to the shared
`ApplicationFrameHost.exe`, and attributing it there put the broker into Apps).
Both halves do carry the same application user model id — the frame's through
`SHGetPropertyStoreForWindow` + `PKEY_AppUserModel_ID` (~43 µs measured), the
process's through `GetApplicationUserModelId` — so the enumeration now sorts
each window into a `WindowRole` (unit-tested, no Win32) and pairs detached
frames with parked CoreWindows by that id. The shell property store needs a COM
apartment, which the sampling thread now opens once per thread.

Verified live after the change: `TextInputHost.exe` → Background,
`ApplicationFrameHost.exe` → Background, Settings open or minimized →
`SystemSettings.exe` in Apps.

## 2026-09-09 — TaskMan v0.1.4 published

GitHub release `v0.1.4` (tag `906cdd9`) ships Windows x86_64, Windows ARM64,
Linux x86_64 and Linux ARM64 archives with SHA-256 checksums. Highlights:
native-aligned process classification and service-host names, exact user
identity (SID column, protected-service account inheritance), UWP app
attribution, and always-on-top above the Start menu via window band 16.
`python build.py --audit` (cargo-audit + gitleaks) was clean before publishing.
ARM64 artifacts are cross-built and build-verified (PE/ELF machine headers),
not run on ARM64 hardware here. `--all-targets` builds all four and is
documented in `build.md`.

## 2026-09-09 — Always-on-top vs the Start menu: fixed with window band 16

User report: the Start menu still appears above an always-on-top TaskMan
window. Measured on this machine with `GetWindowBand`:

- TaskMan (egui/winit `Window Class`): band 1 (`ZBID_DESKTOP`), `WS_EX_TOPMOST`.
- Taskbar (`Shell_TrayWnd`): band 1, `WS_EX_TOPMOST`.
- Start menu/search (`Windows.UI.Core.CoreWindow`, "Suche", SearchHost): band 6
  (`ZBID_IMMERSIVE_MOBILE`), `WS_EX_TOPMOST`.
- Native Task Manager (`TaskManagerWindow`): **band 16**, `WS_EX_TOPMOST`.

A controlled A/B capture (magenta topmost window, with and without the menu)
proved the acrylic is above band-1 topmost windows, and that a late
`SetWindowPos(HWND_TOPMOST)` does not help. The answer is what Task Manager
does: `Taskmgr.exe` contains the `CreateWindowInBand` string and resolves it
dynamically (it is not in the user32 import library).

Band behaviour measured by creating windows in each band: bands 0/1 are
normal, bands 2–14/17/18 are denied (`ERROR_ACCESS_DENIED`), 15/19/20 are
invalid, and **band 16 is allowed, implicitly `WS_EX_TOPMOST`, and cannot be
demoted** (`SetWindowBand` fails, `SetWindowPos(HWND_NOTOPMOST)` and clearing
the exstyle are both ignored). `SetWindowBand` also cannot promote an existing
window into band 16.

Fix: a one-change vendored winit patch (`vendor/winit`, `TASKMAN_WINDOW_BAND`)
creates the window with `CreateWindowInBand` when the persisted
`always_on_top` is enabled at startup. Because band 16 is permanently topmost,
the band is startup-only; runtime toggling keeps ordinary band-1 topmost and
the settings dialog shows the existing "Takes effect at the next start." hint.
Verified live: `always_on_top=on` → band 16 and the app stays above the open
Start menu (pixel-identical overlap before/after); `always_on_top=off` → band
1, normal stacking. `tools/check-fork.ps1` now also gates `vendor/winit`
(clippy + tests; fmt is skipped because upstream's tree is not formatted with
this nightly rustfmt).

## 2026-09-09 — Native-aligned classification, service-host names, exact user identity

A side-by-side comparison with native Windows 11 Task Manager (screenshot)
showed the classifier was over-broad and several native conveniences were
missing.

1. **"Microsoft-signed under %SystemRoot%" was the wrong entry ticket.** The
   2026-09-07 positive-ownership rule fixed third-party services but pushed
   `WmiPrvSE`, SmartScreen, `fontdrvhost`, `TextInputHost`, `WUDFHost`, the
   shell brokers and windowless PowerShell/cmd into the Windows group; native
   keeps all of them in Background. `classify.rs` now mirrors the documented
   native rule: kernel pseudo-names, core OS images or `IsProcessCritical` →
   System, visible window → App, else Background. The Microsoft/path test
   survives only as a spoof guard (`windows_owned_evidence`: wrong location →
   `Some(false)`, missing metadata → `None` so protected core images are not
   rejected). The core-image list moved into
   `tm_core::classify::is_core_os_image`; the sampler's tree boundaries and
   the Processes page share it, removing three drifting copies. The sampler
   queries `IsProcessCritical` in the 10 s attribute cache, and the platform
   no longer marks a System subtree as App during propagation.
2. **Service hosts are named without spamming the list.** `ServiceCatalog`
   gained `names_by_pid` (hosted service display names) and `accounts_by_pid`;
   `ProcessEntry.service_name` is finally populated. `svchost.exe` rows render
   `Service Host: <service>`, the collapsed run row is `Service Host [N]` with
   every hosted service in its tooltip, and expanded children stay
   distinguishable. Search and Process Properties already consumed the field.
3. **Exact user identity.** `token_identity` returns the string SID with the
   account name; `well_known_sid_name` canonicalizes S-1-5-18/19/20 to English
   names on localized systems, and `well_known_sid_for_account` supplies the
   SID for session-0 hosts whose token cannot be opened. The fallback chain
   now uses the per-PID service account BEFORE the blanket session-0 →
   "SYSTEM" guess, so NETWORK SERVICE/LOCAL SERVICE hosts no longer all read
   "SYSTEM". Details has an optional User SID column and Process Properties a
   User SID row. Protected processes (`csrss`, `dwm`, `winlogon`, NVIDIA's
   session container) refuse `OpenProcess` and even `WTSEnumerateProcessesEx`
   returns a null SID for them; `inherit_same_image_service_accounts` fills a
   windowless same-image child from its catalogued service parent, which is
   how the session-1 `NVDisplay.Container.exe` now reports SYSTEM/S-1-5-18.
4. **UWP apps are attributed to the app, not the broker.** A visible
   `ApplicationFrameWindow` is attributed to the process owning its hosted
   `Windows.UI.Core.CoreWindow`; a cloaked frame without a hosted child is a
   ghost of a suspended app and is ignored, while the suspended app's own
   top-level cloaked CoreWindow keeps it in Apps with status Suspended.
   `ApplicationFrameHost.exe` no longer shows as an App row.
5. **Services → Go to details** (reverse of the existing Processes → Go to
   service(s)).
6. Fixed pre-existing rustfmt drift in `app_ui.rs`/`explorer_restart.rs` that
   would have failed `build.py --check`.

Tests: classifier unit tests including the screenshot-derived Background set
and spoof/critical cases; the sampler classification test now expects WmiPrvSE
and windowless PowerShell in Background; live integration invariants (core
images System, Microsoft background machinery never System unless critical, at
least one service name present); service catalog asserts per-PID names and
accounts; svchost display-name regression test; Details column sort test
covers UserSid. Verified live: `svchost` hosts show SYSTEM/LOCAL SERVICE/
NETWORK SERVICE/user accounts with SIDs, suspended Settings appears as an App
with status Suspended, and ApplicationFrameHost/RuntimeBroker/taskhostw are
Background. `python build.py --check` green (fmt, clippy, workspace tests,
fork gate, release + Linux packaging); `taskman --selfcheck` sane.

## 2026-09-08 — Linux parity fixes and the first GUI-capable Linux release

Validating the v0.1.2 Linux artifact under WSLg surfaced three issues:

1. **Threads were listed as processes.** sysinfo 0.39 keeps `tasks` enabled
   even in `ProcessRefreshKind::nothing()`, so every Linux task was inserted
   into the process map. The Processes page showed `tm-engine`,
   `dconf worker`, `gmain`, ... each repeating the parent's memory, and the
   selfcheck counted 61 "processes" on a 39-process / 54-thread system. The
   collector now skips `thread_kind().is_some()` entries; `p.tasks()` still
   feeds the Details thread count, and the leader is added back so it matches
   Windows.
2. **The musl artifact could not run the GUI.** A fully static musl binary
   has no `dlopen` at all (`Dynamic loading not supported`), and winit needs
   it to load Wayland/X11. `build.py` now warns when it falls back to that
   path; `cargo-zigbuild` produces a GUI-capable glibc artifact.
3. **Sub-pixel text on Linux.** The fork's LCD path was already there behind
   `TASKMAN_SUBPIXEL=1`; `text_rendering::query` now reads fontconfig's
   `rgba` (rgb/bgr only, grayscale for unknown/none/vertical orders), so the
   app follows the desktop's own setting. Verified under WSLg at scale 1 and
   at app-level 150% (`WINIT_X11_SCALE_FACTOR=1.5`): text chroma 0 -> ~156
   with balanced red/blue fringes. WSLg itself is Weston/RDP, not
   Plasma/GNOME; its limits (no fractional scaling, `[WARN:COPY MODE]`
   shared-memory bug, no GPU) are documented in `debug-tools.md`.

v0.1.3 ships the glibc artifact and these fixes; the v0.1.2 Linux asset was
musl and GUI-incapable.

## 2026-09-08 — Scroll anchoring and deterministic process ordering

Two independent jumpiness sources on the Processes/Details pages:

1. **Raw pixel scroll offsets across model rebuilds.** The display model is
   rebuilt on every sample; a process spawning/exiting above the viewport (or
   a tree node expanding) shifted every visible row while the offset stayed
   put. `tablekit::scrolled_rows` now takes an optional `ScrollAnchor`
   (`model_changed`, `prefer_key`, stable per-row `key_of`) and re-derives
   the vertical offset from the identities of the previously visible rows,
   preferring the selected row while it is on screen (a spawn between the
   viewport top and the selection must not push the row the user is tracking
   out of view), then falling back to the top row and the next surviving one.
   A row that moved further than a screenful is treated as a reorder
   (sort/search) and left alone, so anchoring can never teleport the
   viewport. `focus_row` still wins.
   Wired for Processes (`pid`, `start_epoch_s`, aggregate flag, group-header
   section) and Details (`pid`, `start_epoch_s`); other tabs pass `None`.
   The Processes key includes the aggregate flag because an expanded family
   renders its virtual head and the concrete representative with the same
   pid/start; without it anchoring could pin the wrong row and shift the
   list by one.
2. **Snapshot-order-dependent sorting.** sysinfo hands the sampler a hash-map
   order that changes between ticks. Processes' stable sorts had no
   tie-breakers, so equal-valued (usually 0% CPU) and same-named rows swapped
   places every sample. `build_display_rows` now sorts the snapshot by
   `(start_epoch_s, pid)` once, and `sort_entries`/`sort_blocks_globally`
   tie-break by pid.

Tests: `insertion/removal_above_the_viewport_keeps_the_same_row_pinned`,
`vanished_top_row_falls_back_to_the_next_visible_row`,
`insertion_between_top_and_selection_keeps_the_selection_in_view`,
`large_reorder_is_not_followed`, `fully_replaced_model_leaves_the_offset_alone`,
`equal_value_rows_keep_a_stable_order_across_snapshot_permutations`,
`expanded_family_aggregate_and_concrete_rows_have_distinct_anchor_keys`.

## 2026-09-08 — Security audit pass (broker, FFI alignment, hardening gate)

Full-repository security review. Fixed and verified in this pass:

1. **Broker SID authorization (medium).** `--core-service-user=<sid>` accepted
   any well-formed SID, so a crafted elevated helper invocation could name a
   group/alias (`S-1-5-32-545`, `S-1-1-0`) and widen the pipe ACE. `install`
   now requires `LookupAccountSidW` to classify the SID as `SidTypeUser`; the
   GUI's own token SID is unaffected. Test: `only_user_account_sids_may_be_authorized`.
2. **Service log-directory DoS (medium).** `prepare_service_log_dir` returned
   `Err` for any unexpected entry under `%ProgramData%\TaskMan\logs`, and the
   service refused to run the broker on that error. A standard user can plant
   such an entry before the first install (ProgramData is Users-writable), so
   the LocalSystem control plane could be disabled until an admin cleaned it.
   Verification is now a `None` result that disables file logging only; the
   broker always starts. Tests: `foreign_log_entries_disable_file_logging_without_failing`.
3. **Misaligned Win32 scratch buffers (low, UB).** `Vec<u8>` (align 1) was
   cast to `ENUM_SERVICE_STATUS_PROCESSW`, `QUERY_SERVICE_CONFIGW`,
   `SERVICE_DESCRIPTIONW`, `SERVICE_STATUS_PROCESS`,
   `PDH_FMT_COUNTERVALUE_ITEM_W` and `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX`.
   New `win/aligned.rs` backs every such buffer; `net_info` already did this
   with `Vec<u64>` and now uses the shared type.
4. **Binary hardening.** Windows release builds are now CET-compatible
   (`/CETCOMPAT`) in addition to CFG/GS/ASLR/NX; verified with `dumpbin`.
   Linux musl artifact remains static PIE + full RELRO/BIND_NOW + NX stack.
5. **Gate/tooling.** `python build.py --audit` runs `cargo audit` and
   `gitleaks detect` (findings fail; missing scanners warn). `tm-core` now
   denies `unsafe_code`; `tm-platform`/`tm-app` deny `unsafe_op_in_unsafe_fn`.
   Added deterministic no-panic tests for the broker frame/JSON parser, the
   SMBIOS walker and the PDH instance parser.

Not changed (documented residual/coverage items): same-user GUI injection can
borrow broker authority (needs signing + CIG), synchronous broker I/O can be
stalled by an already-authenticated client, no fuzzing harness, and the
Windows ARM64 / macOS / Linux ARM64 targets are not built on this host.

## 2026-09-08 — Dual-target release build (Windows + Linux) out of the box

1. **`build.py` no longer skips Linux.** Resolution order: `cross`, then
   `cargo-zigbuild` (glibc, existing behavior), then a self-contained
   `x86_64-unknown-linux-musl` build linked by the toolchain's `rust-lld`.
   The fallback needs only the rustup std component (installed on demand) and
   produces a static PIE; artifact name gains a `-musl` suffix.
2. **Root cause of the never-working cross link found:**
   `crates/tm-app/build.rs` gated the Windows `app.res` link argument on the
   HOST (`cfg!(target_os = "windows")`), so a Windows host always attached it
   to Linux links. Now keyed on `CARGO_CFG_TARGET_OS` (the real target).
3. **`libloading` emits `-ldl` on musl**, where dlopen lives in libc;
   build.py creates an empty `target/cross-stubs/libdl.a` to satisfy the
   linker lookup without defining symbols.
4. **Verified:** `python build.py` produces both archives; the Linux binary
   reports `ok:true` from `--selfcheck` under WSL2 (72 processes, linux
   backend) and exits cleanly when no display is present.

## 2026-09-08 — Full-repository audit: non-Windows build fix and gate hardening

1. **Both non-Windows backends were broken and invisible to the gate.**
   `cargo check --target x86_64-unknown-linux-gnu` failed in `tm-app`
   (`sync_title_bar` used the Windows-only `raw_window_handle` dep;
   `dispatch_core_service_*` referenced a Windows-only field) and
   `--target aarch64-apple-darwin` failed in `tm-platform` (missing
   `kernel_pct` / `per_core_kernel_pct` in the macOS `CpuInfo`). Fixed by
   gating the Windows-only code and supplying the honest unknown defaults.
2. **The gate can now see platform code.** `build.py --check` runs
   `cargo check --workspace --target <non-host>` for both targets when their
   std is installed, and `.github/workflows/ci.yml` installs both targets.
3. **MSRV was wrong.** `let`-chains, `slice::as_chunks` and
   `is_multiple_of` require Rust 1.88, not the declared 1.85; Cargo.toml,
   README and codestyle now say 1.88.
4. **Release artifacts leaked the checkout path.** `--remap-path-prefix`
   stripped `C:\Users\<user>` but left `Programme\build\tmproject\target\...`
   strings from generated bindings; the checkout root is now remapped too.
5. **Bounded config/history reads** (`config.ini`, legacy `settings.json`,
   app-history JSON) and **word-aligned ETW `EVENT_TRACE_PROPERTIES`**
   (a `Vec<u8>` cast to an 8-byte-aligned struct was technically UB).

## 2026-09-08 — Agent instructions and audit-tooling template alignment

1. **Security-audit inventory generalized.** `llm-wiki/debug-tools-security-audit.md`
   now matches the current upstream template's generic core rules, tool/path
   precedence, crash-dump/symbol guidance, runtime-tracing rules, coverage-gap
   reporting, and project-specific-additions guidance. The captureengine-era
   DX12/hook-DLL content and cross-project paths are gone.
2. **TaskMan audit facts added.** Verified local tool paths, the release-symbol
   policy (`strip = "symbols"`; dev/test keep line tables), broker invariants,
   sensitive artifacts, and the non-mutating `taskman-service.exe --selfcheck`.
3. **Agent rules merged.** `AGENTS.md`/`CLAUDE.md` gained the missing upstream
   rules: large-output context hygiene, exit-status-is-not-success,
   compatibility/contract preservation, focused behavioral diffs, low-value-test
   guidance, binary-analysis mutation rules, and the fuller llm-wiki workflow.
   `CLAUDE.md` is now byte-identical (LF) to `AGENTS.md`.
4. **Wiki hygiene.** `codestyle.md` placeholders were replaced with tool-backed
   rules, and `index.md` now lists `module-unload.md`, `render-pipeline.md`, and
   `debug-tools-security-audit.md`.

## 2026-09-08 — CI gate red on main; blind-spot fix

Main CI (quality gate) failed on several consecutive bot-merge commits:
missing `cargo fmt` across four files, a test still calling the removed
`Subtree::values()` accessor (E0599 in
`crates/tm-app/src/tabs/processes.rs`), and clippy
`redundant_closure_call` in `crates/tm-platform/src/win/process_ops.rs`. Fixed by
formatting, switching the test to direct map indexing (`st.values[&1][0]`;
asserted pids always have rollups, so no defaulting is lost), and replacing the
IIFE with a plain block (no early returns). Root cause of the landings:
branch CI runs were seconds-long no-ops that still reported success —
see build.md § CI. Commit `c218a97`; CI green after.

## 2026-09-08 — Process groups use virtual aggregate parents

1. **Group totals are no longer disguised as a real process.** Every expandable
   Apps/Background/Windows family has a presentation-only parent row whose CPU,
   memory, disk and network values are the sum of its represented members.
2. **Expansion reveals every concrete process.** The process that previously
   doubled as the group header is now the first real child; all real rows show
   only their own resource values. App descendants retain hierarchy indentation,
   while flat Background/Windows families remain one level deep.
3. **Search is unambiguously per-process.** Search results are flat concrete rows
   and therefore sort/render by each process's own metrics rather than a hidden
   subtree aggregate.
4. Regression coverage pins aggregate-vs-root resource values, full expanded
   membership (including svchost groups), hierarchy depth, resource-sorted block
   attachment and collapsed End-task membership.

## 2026-09-08 — Strict topmost and native Task Manager escape hatch

1. **Always-on-top now wins against shell topmost surfaces.** The toolkit's
   one-shot window level is still set, but Windows also installs out-of-context
   WinEvent hooks for foreground, top-level show and z-order reorder events.
   While enabled and visible, TaskMan reinserts itself at `HWND_TOPMOST` with
   `SWP_NOACTIVATE`, preventing band-1 shell surfaces (the taskbar) from
   remaining above it without stealing input focus. No polling or timing retry
   is involved. Correction (2026-09-09): the Start menu/search lives in window
   band 6 and is always above every normal window regardless of topmost; see
   the 2026-09-09 entry.
2. **The built-in Task Manager remains explicitly reachable.** Every tab's top
   command bar has a Windows Task Manager action. It starts the System32
   `Taskmgr.exe` with `DEBUG_ONLY_THIS_PROCESS`, which deliberately bypasses
   that image's IFEO Debugger registration, and immediately calls
   `DebugActiveProcessStop`; TaskMan's replacement registration never has to be
   removed or temporarily weakened.
3. **Detach failure is fail-closed.** If Windows cannot detach the debug-created
   Task Manager, the just-created process is terminated instead of being left
   suspended on a long-lived action-executor debugger connection.

## 2026-09-07 — Minimized windows cannot overwrite restore placement

1. **Ignore iconic placement samples.** While `remember_window` is enabled, the
   native shell no longer updates the saved position or maximized flag from a
   minimized viewport. Windows may report iconic/off-screen geometry for a
   minimized window while `maximized` is false; persisting that value can make a
   later taskbar restore appear broken because the window reopens off-screen.
2. **Normal/maximized semantics are unchanged.** Normal windows still update the
   remembered desktop position; maximized windows still preserve the last normal
   position while updating only the maximized flag.

## 2026-09-07 — Windows-process classification requires OS ownership

1. **Session 0 is not Windows ownership.** The sampler no longer classifies every
   Session-0 process or every descendant of `services.exe`/another system process
   as a Windows process. Third-party services such as Battle.net Update Agent and
   Steam helpers now remain Background unless they independently qualify as Apps.
2. **Positive first-party evidence.** Core system image names remain System. Other
   Windows components require Microsoft file-version metadata plus a Windows-owned
   executable path (`%SystemRoot%`, with Defender's first-party ProgramData/Program
   Files locations covered explicitly). A vendor binary in System32 is not enough.
3. **Foreground visibility is preserved.** A visible non-Windows executable launched
   below a system/service process is classified as an App rather than being hidden in
   the Windows section. Regression coverage includes Battle.net, Steam WebHelper,
   TaskMan itself, WMI Provider Host, Defender/path ownership, and vendor-in-System32.

    ## 2026-09-07 — Processes grouping favors visibility and groups service hosts

    1. **Service-host clutter is collapsible.** Repeated `svchost.exe` siblings under
       `services.exe` now use the existing repeat-run grouping path, yielding one
       expandable aggregate row instead of dozens of indistinguishable top-level rows.
    2. **Publisher is evidence, not ownership.** Different-image background processes
       only fold on a same-publisher match when the child also looks like an actual
       helper/renderer/service component. Arbitrary idle programs from the same vendor
       remain visible.
    3. **Foreground apps fail open to visibility.** Different visible executables no
       longer merge when publisher metadata is missing. Common app/game launchers keep
       their UI/helper processes but launched titles (including a same-publisher game
       such as Fortnite under Epic Games Launcher) become independent top-level App rows.
    4. Regression coverage pins service-host collapse/expansion, same-publisher
       non-helper separation, launcher/game separation, missing-publisher separation,
       and the existing Steam helper behavior.

    ## 2026-09-07 — Bulk process suspend/resume, toolbar controls, and visual indicators

1. **Bulk suspend/resume execution:** Previously in `details.rs`, the context menu
   suspend action only targeted `p.pid`, ignoring any active multi-selection. Added
   `TaskManApp::set_suspended_batch` and updated `details.rs` and `processes.rs`
   context menus to route all selected processes through a single refreshing action,
   displaying dynamic counts (e.g. `Suspend (N)` / `Resume (N)`).
2. **Dedicated Resume / Suspend toolbar controls:** Added command buttons in both
   the Processes and Details tab headers next to "End task", dynamically toggling
   between `Icon::Play` ("Resume") and `Icon::Pause` ("Suspend") according to the
   primary selected process's state (`primary_suspended`).
3. **Suspended process detection root-cause fix:** Unelevated sessions often receive
   `p.start_time() == 0` from sysinfo. In `crates/tm-platform/src/win/sampler.rs`,
   `is_suspended` was called before `entry.start_epoch_s` was resolved against the
   kernel process table fallback (`start_epoch_of`), passing `Some(0)` which always
   failed identity verification against native start times. Fixed by resolving
   `entry.start_epoch_s` first and tolerating 1-second second-boundary truncation
   skew in `CpuLoadAccountant::is_suspended`.
4. **Visual indicators on Details and Processes pages:**
   - On the Details page, the Status column now renders `Icon::Pause` with
     `pal.warn_orange` (and `Icon::Leaf` for efficiency mode) with status text styled
     in `pal.warn_orange`, making suspended processes instantly recognizable.
   - On the Processes page, group headers (application families and repeat runs) now
     roll up child process status (`Subtree` and `emit_flat_with_family_groups`),
     ensuring collapsed rows display the orange pause glyph whenever descendants
     are suspended.

## 2026-09-07 — End-task dialog spatial layout and Tab focus navigation fix

1. **End-task dialog Tab focus navigation:** The dialog previously compared
   `ctx.memory(|m| m.focused())` against manually generated IDs (`cancel_id` and
   `end_id`) that never matched the button responses' internal widget IDs.
   Consequently, every frame without an active Tab press evaluated focus to `None`,
   instantly resetting selection back to `Some(true)` (End task) and making Tab
   appear broken/frozen. The dialog now persists selection in `ctx.data` temp
   storage (`Id::new("end_task_dialog_focus_end")`), evaluates `Shift+Tab` before
   `Tab` (per egui's modifier matching rules), supports Left/Right arrow
   directionality, and clears temp state when the dialog closes.
2. **End-task dialog space utilization and layout polish:**
   - Previously `ScrollArea::vertical()` used default `auto_shrink([true, true])`,
     shrinking the scroll area to the length of the shortest process text and
     leaving the scrollbar stranded at x ~ 125px with ~280px of blank space to its
     right.
   - The process list is now housed in a framed container (`auto_shrink([false, true])`)
     with a distinct sunken background and border. Process names are left-aligned
     and PIDs are right-aligned in muted text (`pal.text_dim`), with the scrollbar
     cleanly docked at the container's right edge.
   - Max height adjusted to 168px to prevent half-clipped rows at default line height.
   - Buttons standardized to 85x24 min-size and right-aligned at the bottom right
     with high-contrast focus strokes (crisp white focus border on the accent End
     task button, accent-colored stroke on Cancel).
3. **Diagnostics:** Added `TASKMAN_DIALOG=end_task` for headless UI test captures,
   and added `--single-instance-handoff` to `tools/capture_exact.ps1`.

## 2026-09-07 — Keyboard context menu fix (`PopupAnchor::Position` memory persistence)

1. **Context menu via Menu key / Shift+F10 opens and stays open.** The previous
   implementation opened the popup on frame 1 using `Popup::at_position(...)`, but
   `Popup::show` only recorded the position in egui memory (`open_popup_at`) for
   `PopupAnchor::PointerFixed`. For `PopupAnchor::Position(pos)`, it fell back to
   `Popup::open_id` which saved `None` as the position. On frame 2, when
   `keyboard_open` was false and `context_menu_kb` defaulted back to
   `Popup::context_menu(resp)` (`PointerFixed`), `Popup::position_of_id` returned
   `None`, causing the popup to drop its anchor rect and fail to render, closing
   instantly. `Popup::show` now stores `Some(pos)` for `PopupAnchor::Position(pos)`,
   allowing keyboard-anchored menus to remain open and render properly.
2. **Gate keyboard menu requests:** `menu::keyboard_menu_requested` now guards
   with `!ctx.egui_wants_keyboard_input()`, ensuring text inputs (e.g. search fields)
   do not inadvertently trigger table row context menus.

## 2026-09-07 — CPU renderer and application pipeline optimizations for lowest CPU load

1. **`egui_software` rasterizer optimizations:**
   - **Gamma table lookups hoisted:** added `linear_u16` and `blend_channel_fast`
     so text blitting computes source linear luminance once per glyph instead of
     per pixel.
   - **Text blitter scanline slicing:** hoisted horizontal bounds clamping
     once per scanline and replaced per-pixel `get()` and option unwraps with
     direct slice zipping (`src_slice.iter().zip(dst_slice.iter_mut())`).
   - **Solid-glyph interior fast-bypass:** when glyph coverage channels are all 255
     and glyph alpha is 255, writes packed RGB directly, skipping blending and LUT lookups.
   - **Uniform triangle rasterization fast paths:** uniform untextured geometry
     (chart area fills, line strokes, polygons) skips barycentrics and float shading;
     opaque triangles write directly, and translucent triangles hoist color math out
     of the pixel loop. Edge testing evaluates all three edge signs with a single
     branch via `(w[0] | w[1] | w[2]) >= 0`.
   - **Recursive `Shape::Vec` flattening:** container frames (`egui::Frame`) wrap
     backgrounds in `Shape::Vec`; flattening them enables `span::fast_rect` rather
     than tessellating into Gouraud meshes.
   - **Target memset clear:** `Target::fill_rect` delegates full-target fills to
     `slice::fill` (vectorized memset).
   - **Buffer reuse:** reused batch vectors across flushes in `paint_shapes` with
     `.drain(..)` instead of allocating new vectors.

2. **Taskman application pipeline optimizations:**
   - **Processes tab row borrow:** borrowed cached rows (`&cache.rows`) instead of
     cloning hundreds of `DisplayRow` instances with owned strings on every frame.
   - **History deque bulk drain:** replaced O(N^2) `history.remove(0)` loop with
     O(N) `drain(..excess)`. Removed duplicate `poll_engine` call in `ui()`.
   - **IconCache O(1) lookup:** replaced per-lookup hashmap `retain` scan with lazy
     TTL check on failed entries; moved general retain to `drain_results`. Removed
     redundant manual premultiplication loop before `from_rgba_unmultiplied`.

## 2026-09-06 (later still yet) — the Menu key works; Tab cycles the End-task dialog; advapi32's 64 references are real

1. **The keyboard Menu/Application key now opens the selected row's context
   menu.** It never reached the app at all: egui's `Key` enum has no entry
   for it and egui-winit dropped it in BOTH key translations, so the press
   died in the backend. Fork divergence #5: `Key::ContextMenu` in egui
   (variant + `Key::ALL` + name mapping) and both `NamedKey::ContextMenu`
   and `KeyCode::ContextMenu` mapped in egui-winit. In the app,
   `menu::keyboard_menu_requested` (Menu key, or Shift+F10) plus
   `menu::context_menu_kb` force the selected row's OWN popup open, anchored
   to the row (`Popup::at_position`) — the keyboard counterpart of a right
   click, wired into Processes, Details, Users, Services, Startup and the
   Modules dialog. Because row popups are identity-keyed, the keyboard menu
   is bound to the selection, not a slot.
2. **Tab in the End-task dialog moved egui's focus, not our selection.** The
   dialog toggled its own focus variable on Tab, but the button ALSO held
   real egui focus (request_focus), so pressing Tab moved egui's built-in
   navigation to a different widget entirely; the memory-derived selection
   read `None`, defaulted back to End task, and the ring looked frozen. The
   dialog now CONSUMES Tab/Shift+Tab/ArrowLeft/ArrowRight/Enter/Space/Escape
   (`InputState::consume_key`) and decides inside the window with its own
   focus state — egui's navigation and focused-button Enter activation can
   no longer race it.
3. **"Released 64 references, but advapi32.dll is still in use" is the
   feature working, correctly bounded.** Every statically-importing module
   holds one loader reference; mspaint's module graph references advapi32
   from far more than 64 modules, so the refcount never reaches zero — and
   should not: the DLL is load-bearing. The budget stays at 64 on purpose;
   pushing further turns a protected process into a guaranteed crash.
   Repeated attempts are harmless while references remain (nothing unmaps
   below zero), so the only cost of the bound is honesty about futility.

## 2026-09-06 (later yet) — unload repeats FreeLibrary until the module actually leaves

Live test showed the honest-outcome change was not enough: unloading
`AcGenral.DLL` (the AppCompat shim DLL Windows injects) reported "reference
released, but still in use". That is the correct description of ONE
FreeLibrary call — it drops exactly one loader reference, and injected or
statically-imported DLLs are referenced several times, so a single call
almost never unmaps anything. "Forced unload" now means what it says: the
platform repeats the remote FreeLibrary — re-validating process identity and
the exact module base/path on every attempt — until the module is gone or
`MAX_FREE_LIBRARY_CALLS` (64) is spent. The outcome carries the honest count
(`ModuleUnloadOutcome { still_mapped, released }`, over the broker as
`BrokerValue::ModuleUnload { still_mapped, released }`), and the still-mapped
toast says how many references were dropped ("Released 12 references, but X
is still in use…") so a futile attempt is distinguishable from a pinned
module the target refuses to let go (FreeLibrary returning FALSE still fails
loudly).

`module_unload_releases_every_reference_and_reports_the_count` pins the
semantics end-to-end on the real loader: a spawned child is made to load
`WTSAPI32.dll` three times through remote `LoadLibraryW` calls (the exact
mirror of the unload's remote FreeLibrary), and one unload request must
release exactly 3 references and remove the module. The test drives the
LOCAL `WinActions` surface on purpose — it tests loader semantics, not the
broker transport (and the installed service generation lags the workspace
build; its `ModuleUnload` answer lacks `released`, which the new client
reports as an undecidable error until the service is upgraded through the
normal repair/upgrade flow).

## 2026-09-06 (later still) — row context menus are bound to the row's owner, not its slot

User report: right-clicking a process on Details opened a menu that changed
to a DIFFERENT process when the list re-sorted (a start brought the menu's
"process" out from under it). Root cause: `TmTable::row` derived its response
id from egui's auto-id stream — effectively the row's position — and
`egui::Popup::context_menu` keys the open popup to the response id. While a
menu is open, the closure is re-run every frame for the row now occupying
that id; in a re-sorting list that is a different process. The same defect
existed on Processes, Users, Services, Startup, Modules and App history.

Fix at the root: `TmTable::row` now takes a `key` identifying the row's
OWNER — `(pid, start_epoch_s)` on the process tables, module base address,
service name, startup item id, session id (users' per-user app rows key as
`(session, name)`, which is why `URow::App` now carries the session) — and
allocates the row response through `ui.interact(rect, Id::new(table.id).with(key), …)`.
The id follows the process through re-sorts and re-insertions, so an open
menu keeps showing the process it was opened on (native menus freeze their
contents; ours keeps live values for the same process — both read as
"sticking with the click"). If the row's owner exits or scrolls out of the
virtualization window, the menu goes away with it instead of describing a
stranger. Table ids are prefixed per table, so keys only need to be unique
WITHIN one table.

## 2026-09-06 (later) — unload is the user's call; the outcome crosses the pipe as data; tray menu opens above the taskbar

Follow-up to the same-day unload/tray work, from live-testing feedback:

1. **No protected-module concept (product decision).** The user rejected the
   remaining gate outright: WHICH module to unload is their choice. The
   `unloadable` flag is gone from `ProcessModule`, `module_is_unloadable` and
   `is_windows_owned_path(_under)` are deleted, the unload button is enabled
   for every selected module (only the platform capability and a busy action
   grey it out), and `ModuleProtected` is retired from i18n. What deliberately
   REMAINS is technical or process-level, not module policy: cross-architecture
   refusal (a 64-bit FreeLibrary address cannot enter a 32-bit process),
   the broker's critical/system/requesting-GUI target rules, TaskMan not
   acting on itself, exact identity + base/path revalidation at action time,
   and the confirmation dialog with its crash warning. Attempting advapi32
   now runs — and will honestly report StillMapped while mspaint holds its
   static imports.
2. **The still-mapped outcome became data, not an error.** Reporting it as a
   red "platform API failure: core service: platform API failure: FreeLibrary:
   …" read as a malfunction, but a released reference with the module still
   loaded is the EXPECTED result for implicitly-linked DLLs. The platform
   trait now returns `Result<ModuleUnloadOutcome>` (`Unmapped` |
   `StillMapped`); the broker answers the new `BrokerValue::ModuleUnload
   { still_mapped }` variant and the client decodes it (an older service's
   `Unit` decodes to an honest "undecidable" error — no fabricated success;
   PROTOCOL_VERSION stays 2, so the mixed pair still handshakes). The UI
   words the states apart: "Module unloaded: X" (then refreshes the list)
   vs. the new neutral `ModuleStillMappedMsg` (list untouched — it is
   already accurate).
3. **Tray menu position.** `TPM_BOTTOMALIGN` anchors the popup's bottom edge
   at the cursor — which sits inside the taskbar — so the menu grows upward
   over the taskbar instead of overlapping it (topmost/focus contention the
   user reported).

## 2026-09-06 — the tray owns a thread; unload stops lying; two tofu glyphs

1. **Tray menu freezes — the modal loop left the UI thread.** The tray icon's
   window was created on the UI thread (that is where `TrayShell::new` ran),
   so the right-click handler — and with it `TrackPopupMenuEx` — executed
   inside the egui/winit dispatch. A popup menu pumps a nested modal message
   loop; running that loop inside the frame pipeline re-entered winit/egui
   with repaints, input and tray messages in orders the framework is not
   built for: the "cursed" freezes. The tray now lives on its own thread
   (`tray_thread_main`): icon creation, the event handler, the menu and a
   plain `GetMessageW` loop all run there; the UI side (`TrayShell`) is only
   atomics and `PostThreadMessageW`. Visibility handoff protocol: the UI
   stores the desired state BEFORE reading the thread id; the thread
   publishes its id BEFORE its first read; both SeqCst — the two overlap
   windows are mutually exclusive, and a lost post (queue not up yet) is
   covered by the thread's initial apply. `TrayShell::shutdown` posts
   `WM_QUIT` so the thread drops the icon on its own thread — the only
   thread allowed to `DestroyWindow` it — instead of leaving a ghost icon.
   `MAIN_HWND` (used only as the old menu's hwnd fallback) is gone. Note for
   live testing: menu behavior is GUI-only and cannot be verified headlessly.
2. **Module unload stopped claiming false success.** `FreeLibrary` releases
   ONE loader reference and returns TRUE even when remaining references keep
   the module mapped — which is the norm for implicitly-linked DLLs. The old
   code toasted "module unloaded" anyway, then re-listed and showed the
   module still sitting there: the feature read as broken. Now the platform
   (`unload_process_module`) re-enumerates after the call and returns an
   honest error ("still in use and remains loaded") when it is; the UI keeps
   its existing list in that case instead of refreshing. Two related UI
   fixes: a failed re-list after a SUCCESSFUL unload no longer throws the
   dialog into its error state (unelevated GUIs cannot list an elevated
   target's modules at all — the list just stays), and a selection whose
   module vanished falls back to the first unloadable so the button does not
   dead-end right after a success.
3. **Module unload refuses Windows-owned locations again — precisely.**
   Commit 607c9a3 had removed the `\windows\` path check (case-sensitive
   substring) to unblock non-core DLLs; the side effect was that any
   `C:\Windows\System32\*.dll` passed the unloadability gate, and FreeLibrary
   actually unmapping one can tear the target down. The replacement
   (`is_windows_owned_path_under`) refuses the Windows root directory and
   the `system32\` (incl. DriverStore), `syswow64\` and `winsxs\` trees —
   case-insensitive, separator-normalized, and not fooled by a prefix string
   (`C:\Windows-esque\` stays allowed). `ext-ms-*` proxies are refused by
   name next to `api-ms-win-*`. Everything outside those roots (app plugins,
   hooks, overlays) remains unloadable, keeping the intent of the removal.
4. **The GPU caption's dropdown marker was a tofu box.** `"{title} ▾, {window}"`
   typed U+25BE, which Segoe UI Variable has no glyph for — the placeholder
   square in the user's screenshot. The marker is now hand-painted
   (`caption_dropdown`), the same policy as `menu.rs`'s tick: never rely on
   font coverage for an affordance. The Details filter chip's `✕` (U+2715)
   had the same latent problem and became `×` (U+00D7, Latin-1, in every
   font).

Verified: `python build.py --check` (fmt, clippy `-D warnings`, all
workspace tests incl. Windows integration, fork gate) plus release build and
`--selfcheck` (`"ok":true`). Menu, restore and unload outcome are GUI-runtime
behavior and await user confirmation.

## 2026-09-06 — ServiceCatalog, DriverStore paths, multi-session process user/elevation & platform resolution

Comprehensive resolution of platform (32-bit vs 64-bit), user name, elevation, and UAC virtualization for protected processes and service helpers across sessions (Session 0 and interactive sessions):

1. **Service catalog & DriverStore path resolution**:
   - Replaced PID-only service paths with `ServiceCatalog` (`paths_by_pid`, `paths_by_name`, `accounts_by_name`).
   - SCM queries for active services retrieve full binary paths (including driver repositories like `System32\DriverStore\FileRepository\...\NVDisplay.Container.exe`) and service accounts (`LocalSystem` -> `SYSTEM`, `LocalService`, `NetworkService`).
   - Seeded `known_paths_by_name` with `service_catalog` and all paths discovered by `sysinfo`. Secondary / session-helper instances (such as `NVDisplay.Container.exe` in Session 1 spawned by Session 0) now resolve their exact executable path on disk, enabling `pe_is_wow64` and `version::query`.
2. **Multi-session process user name attribution**:
   - `csrss.exe` and `winlogon.exe` always run as `SYSTEM` in all sessions.
   - `dwm.exe` runs as `DWM-<session_id>` (e.g. `DWM-1`).
   - `fontdrvhost.exe` runs as `UMFD-<session_id>` (e.g. `UMFD-0`, `UMFD-1`).
   - Service helpers in non-zero sessions (`GameInputSvc.exe`, `NVDisplay.Container.exe`) resolve account names via `service_catalog.accounts_by_name`.
3. **Elevation & UAC virtualization inference**:
   - Service accounts (`SYSTEM`, `LOCAL SERVICE`, `NETWORK SERVICE`, `DWM-*`, `UMFD-*`) and kernel/session subsystem processes are reliably recognized as elevated (`Some(true)`) with `UacVirtualization::NotAllowed`, removing "Unknown" fields in Details.
4. **Platform (wow64) detection**:
   - Inspects PE header of resolved executables on disk via `pe_is_wow64(exe)`. Falls back to known 64-bit subsystem rules (`is_kernel_or_system`), ensuring both 32-bit services (e.g. `steamservice.exe`, `MicrosoftEdgeUpdate.exe`) and 64-bit drivers (`NVDisplay.Container.exe`, `GameInputSvc.exe`) report correctly.

## 2026-09-06 — Tray focus & dismiss, GPU graph right-click, dialog keyboard nav, service platforms & module unloading

Five follow-up fixes addressing tray menu focus, GPU engine switching, dialog keyboard navigation, platform detection for protected/service processes, and module unloading:

1. **Tray context menu stuck / no hover highlights**:
   - `TrackPopupMenuEx` was previously passing `MAIN_HWND`. When minimized to tray, `MAIN_HWND` is hidden (`IsWindowVisible == false`), causing `SetForegroundWindow` to fail. Explorer only grants foreground rights to the window registered with the tray icon.
   - Stored `TRAY_HWND` (`icon.window_handle() as isize`). Updated `show_native_tray_menu()` to call `ReleaseCapture()` before `TrackPopupMenuEx`, pass `TRAY_HWND` to `SetForegroundWindow` and `TrackPopupMenuEx`, omit `TPM_NONOTIFY` so notifications route correctly to the tray window, and finalize with `PostMessageW(TRAY_HWND, WM_NULL)`. Menu now closes properly when clicking outside and highlights entries on hover.
2. **GPU usage graph context menu**:
   - `chart_multi` and `core_chart` allocated their canvas using `egui::Sense::hover()`, which silently ignores click events in egui. Changed allocation to `Sense::click()`.
   - Exposed context menu both on secondary-click over the GPU chart and via the caption dropdown indicator (`"{title} ▾, {window}"`), allowing selection of Total GPU load, 3D, Video Encode, Video Decode, Compute, etc.
3. **Delete confirmation dialog keyboard & mouse navigation**:
   - Added explicit keyboard navigation in `end_task_dialog`: `Tab` / `Shift+Tab` / `Left` / `Right` cycles selection between "End task" and "Cancel"; `Escape` cancels; `Enter` or `Space` executes the currently focused button.
   - Added mouse drag selection: holding the primary mouse button down while hovering over a button updates visual focus without triggering early; only click releases confirm.
   - Added distinct visual focus rings around the selected button.
4. **Details page platform resolution (32-bit vs 64-bit)**:
   - Protected processes and Session 0 services (`WmiPrvSE.exe`, `MicrosoftEdgeUpdate.exe`, `NVDisplay.Container.exe`, `GameInputSvc.exe`, `csrss.exe`, `winlogon.exe`, `fontdrvhost.exe`, `dwm.exe`) returned Access Denied on `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`.
   - Added `service_exe_paths()` querying SCM for service binary paths and `resolve_candidate_path()` searching `System32`, `System32\wbem`, `SysWOW64`, `Windows`, EdgeUpdate, and GameInput directories.
   - Normalizes process names by stripping `.exe` and matching stems. Hardcoded native 64-bit (`Some(false)`) attribution for known 64-bit OS core subsystem binaries (`csrss`, `winlogon`, `fontdrvhost`, `dwm`, etc.).
5. **Details page module unloading**:
   - `LoadState::Ready` pre-selects the first unloadable module so the "Unload Module" button is not grayed out on dialog open.
   - Broadened `module_is_unloadable` to allow `.mui`, `.ocx`, `.cpl`, `.ime`, `.node` while rejecting main image binaries (`.exe`) and core NT subsystem binaries (`ntdll`, `kernel32`, `kernelbase`, `wow64*`, `api-ms-win-*`).
   - `core_service.rs` uses `creation_epoch_of(pid)` dynamically when start epoch is unknown so requests route to the elevated broker instead of failing locally with Access Denied.
   - Treated `FreeLibrary` reference decrements where remaining references keep the module in memory as non-fatal success.

## 2026-09-06 — UI polish, system process telemetry, tray responsiveness & app icon

Seven targeted fixes and polish items across `tm-app` and `tm-platform`:

1. **Tray context menu responsiveness**: Replaced `tray-icon`'s internal menu and 15ms `Shell_NotifyIconGetRect` timer with native Win32 `TrackPopupMenuEx(TPM_RETURNCMD | TPM_RIGHTBUTTON)` and `PostMessageW(WM_NULL)`, eliminating cursor hover lag and slow opening.
2. **Delete confirmation dialog**: Styled "End task" button with accent fill and requested default focus so it is both visually and interactively preselected.
3. **Protected/system process telemetry on Details page**:
   - `cpu_load.rs`: Extracted `working_set`, `peak_working_set`, `commit`, `handle_count`, and `thread_count` from `SYSTEM_PROCESS_INFORMATION`, which queries all processes including PID 0, PID 4, and protected processes without opening handles.
   - `sampler.rs`: Falls back to kernel process table when `sysinfo` reports 0 for memory, commit, handles, and threads.
   - `process_ops.rs`: Added `pe_is_wow64` inspecting executable PE `Machine` header for 32 vs 64-bit detection when handles cannot be opened; native 64-bit kernel processes (PID 0, 4, etc.) report `Some(false)`.
   - Enabled `SeDebugPrivilege` at startup and attributed kernel/Session 0/SYSTEM service processes as elevated.
4. **Performance graph separation**: Styled performance charts and core charts with `pal.card_bg`, 4px corner radius, outer border stroke, and clipped painters.
5. **GPU engine selection**: Standard engines (`3D`, `Copy`, `VideoEncode`, `VideoDecode`, `Compute`) are always included in the GPU graph dropdown and context menu, allowing monitoring of idle/spiking encoders.
6. **Module unload button**: Removed overly restrictive `\windows\` path check from `module_is_unloadable`, allowing non-core DLLs to be unloaded with proper user confirmation.
7. **Application icon**: Generated Fluent-style Windows 11 task manager icon and embedded multi-resolution `.ico` and `app.res` into `taskman.exe`.

## 2026-09-02 — publish preparation: untracked captures, scrubbed history

Preparing the repository for publication. `shots/` and `taskmanpngs/`
(development, final, and native-reference window captures) are no longer
tracked — they show the developer's real user name and installed software,
and the `.gitignore` `*.png` rule now actually covers them. Personal-path
and hostname strings in tracked docs were reworded
(`hardening/core-service/context.md` and two entries below), README,
LICENSE and CI were added, and the full git history was rewritten with
git-filter-repo to purge every historical capture and personal-path/
hostname string. Commit SHAs cited in docs written before this entry are
pre-rewrite provenance and no longer resolve.

## 2026-09-02 — full-repository audit: what the smoke test never looked at

A whole-tree audit (source, tests, gates, release artifacts). The workspace
was already clean under `python build.py --check` and the shipped binaries
already carry ASLR/DEP/CFG with no build-machine paths in them, so the
findings are about coverage and lifetime, not about broken features.

### `--selfcheck` was sampling with the Processes page's demand

`selfcheck::run` built a collector and never called `set_demand`, so it ran at
the sampler's default `TelemetryDemand::core()` — CORE_PROCESS,
NET_ADAPTER_RATE, TOKEN_SECURITY. Everything else is demand-gated, and DXGI
enumeration is skipped outright until `demand.any_gpu()` (`sampler.rs`), so the
documented headless smoke test never touched the GPU, disk-rate, per-process
network or CPU-speed providers — the four most fragile collectors in the tree.
Worse, it *printed* the result: `"gpus":[]` on a machine with an RTX 5070,
which reads as "no GPU found" rather than "never asked". That is the
fabricate-nothing invariant leaking out of the UI and into the diagnostics.

Now `TelemetryDemand::all()` (new, with a test pinning that it covers every
declared bit, so a future provider cannot silently drop out of it), four ticks
instead of three because the PDH groups are two-sample counters that also open
lazily, and `freq_mhz` + `process_net_readings` in the summary so the CPU-speed
and ETW paths are visible rather than merely exercised. Verified on this
machine: `"gpus":["NVIDIA GeForce RTX 5070","Microsoft Basic Render Driver"]`,
`freq_mhz: 4136.3`.

### ShellExecuteEx handles were leaked on every non-waiting launch

`process_ops::shell_execute` always sets `SEE_MASK_NOCLOSEPROCESS`, but closed
`info.hProcess` only inside `if wait`. Four of the five call sites pass
`wait = false`: "Run new task", "Open file location", "Open URL" and
`relaunch_elevated`. Each one leaked a process handle for the app's lifetime,
which also keeps the launched process's kernel object alive after it exits and
pins its pid. Closed unconditionally now.

### The engine dropped every non-`Unsupported` sampling error on the floor

`run_loop` matched only `Err(TmError::Unsupported(_))`. Any other collector
failure was discarded with no log and no state change, so a collector failing
every tick presented as a frozen UI with a silent log. Now counted and reported
through a 30 s rate-limited `warn!`. While there: `sample_and_publish`'s
`count_tick` parameter had two byte-identical branches — removed, with the
reason the counter always advances written down instead.

### chart_multi indexed its timestamps by series index

`timestamps_ms.unwrap()[i]`, where `i` runs over a *series*. Every caller
happens to build both from the same window, so it is safe today — but that
exact desynchronization already happened once
(`performance::tests::series_extractors_stay_aligned_with_window`), and in the
paint path the consequence is not a shifted curve, it is a panic in the middle
of a frame. Now `.get(i)` with an even-spacing fallback, pinned by
`a_series_longer_than_its_timestamps_degrades_instead_of_panicking`.

### `bench/logs/.gitignore` never matched anything

The file contained `bench/logs/*.log`. A pattern with a slash is anchored to
the directory holding the `.gitignore`, so it resolved to
`bench/logs/bench/logs/*.log`. That is how four cargo build logs carrying the
build machine's home path came to be tracked, in a repo whose build driver goes
out of its way to `--remap-path-prefix` that same string out of the shipped
binaries. Pattern fixed to `*.log`, logs untracked (kept on disk).

### `implement.md` is gone but 30 comments still cite it

Deleted in `fc4ecb7c`; `repo-map.md` still listed it as a live path and
`AGENTS.md` still cited `§31`. The `§` numbers in source comments are now
documented as historical provenance rather than a resolvable reference.

Also: four tests waited on a spawned child with a fixed `sleep` — the thing
AGENTS.md forbids — replaced with bounded `poll_for`/`wait_until_visible`
loops; a stray `eprintln!` on the GUI startup path became `tracing::info!`;
and the `TextSmoothing`/`RenderMode` doc comments no longer claim that
sub-pixel text is impossible and that `Software` means WARP.

## 2026-09-02 — the Task Manager hotkey has to work when nothing else does

Audit of the Ctrl+Shift+Esc path (IFEO `Debugger` on taskmgr.exe → our exe).
Six ways a press could produce nothing, and what each needed:

### A minimized instance stayed minimized

`restore_window` sent `Visible(true)` + `Focus`. winit's `focus_window` is a
documented no-op while `is_minimized`, and `ShowWindow(SW_SHOW)` does not
un-minimize either, so a hotkey press on a minimized task manager did exactly
nothing. The restore now sends `Minimized(false)` between the two. The cloak
that hides the first unpainted frame is now applied only when the window was
genuinely hidden to the tray — a minimized window still holds its last frame,
so cloaking it only added a blink.

### The window came back behind everything

The restore ran in the OLD process, which has no foreground right; Windows
answers `SetForegroundWindow` from a background process with a taskbar flash.
The right belongs to the process the shell just launched, so the LAUNCH now
calls `AllowSetForegroundWindow(primary_pid)` before it signals, and the
instance it wakes can take the foreground.

### A wedged instance swallowed every press

The second launch set the show event and exited unconditionally. If the
running instance was hung — the exact situation one reaches for a task
manager in — the press produced nothing at all, forever. There is now an
acknowledgement event, set by the UI thread that actually processed the
restore. No acknowledgement inside the deadline means the launch opens its
own window instead of exiting. `Local\TaskMan.Primary.v2` publishes the
primary's pid and HWND so the launch can tell the cases apart: a dead pid
gives up immediately, a window that times out on `WM_NULL`
(`SMTO_ABORTIFHUNG`, the shell's own "not responding" question) gives up
after ~2 s, anything else keeps its request for the extended deadline. A
denied `SendMessageTimeout` is inconclusive, not wedged: UIPI refuses the
message when an unelevated launch probes an elevated instance, and only
`ERROR_TIMEOUT` may cost an instance its request.

Verified live: a second launch defers in ~96 ms; with the first instance
suspended (`NtSuspendProcess`), the second one has its own window in ~2.1 s.

### An elevated instance could not be reached at all

The coordination objects were created with default security. An instance
started elevated labels them high integrity, so the medium-integrity launch
the shell starts on Ctrl+Shift+Esc was denied every access and silently
started a SECOND task manager. All four objects now carry `S:(ML;;NW;;;LW)`
plus a DACL for this user, Administrators and SYSTEM. The names moved to
`.v2`: an old instance would take the show event without ever acknowledging
it, and mixed generations only exist across an upgrade.

### Raising an open window asked for consent

With "always start elevated" on, every press re-execed through UAC before it
discovered that the window it wanted was already open. The handoff now runs
FIRST in `run_gui` — before locale, settings and the elevation policy — so
showing an existing window costs nothing.

### Registrations that cannot be launched

Windows runs the `Debugger` command INSTEAD of taskmgr.exe; if that command
cannot start, the hotkey opens nothing at all — not even the built-in Task
Manager. `set_direct_for_exe` therefore refuses to register a path that is
not a file, cannot be quoted, or is itself named taskmgr.exe (which would
re-enter its own registration forever). A registration that has since gone
dangling is detected at startup and repaired wherever that needs no consent
prompt (elevated session, or the core service broker, which re-points at the
protected GUI); otherwise the settings dialog says the hotkey currently opens
nothing and offers a one-click Repair — the old advice was to toggle the
checkbox off and on, which costs two UAC prompts.

Single-instance coordination moved out of `tm-app/src/main.rs` into
`tm-platform/src/win/instance.rs`; the app now only supplies the wake
callback, publishes its HWND, and acknowledges. `build.py --check` passed.

## 2026-09-01 — process owners, multi-select, GPU engines, window chrome

Ten reported gaps, fixed together. The ones with a root cause worth keeping:

### The User column was empty for most of the process list

sysinfo resolves a process owner through its own token query, which asks for
more access than an identity read needs and fails for roughly half the list —
all of session 0 unelevated. The old fallback ("session id 0 → SYSTEM") needed
`session_id_of`, which needs `OpenProcess`, so it did not fire for exactly the
processes that had triggered it.

`process_ops::token_user` opens the token through
`PROCESS_QUERY_LIMITED_INFORMATION` (granted for almost every process,
protected ones included) and resolves `TokenUser` → `LookupAccountSidW`.
Answers are memoized per SID string for the life of the process: a
domain-joined machine runs hundreds of processes under a handful of accounts,
and `LookupAccountSidW` can reach a domain controller. The resolved name is
also carried forward across the attribute cache's TTL refresh — a process's
owner cannot change while it lives.

The kernel process table now also yields `session_id` (offset 100 on 64-bit,
80 on 32-bit, pinned against the `windows` crate's struct), so the session-0
fallback works even for the processes no handle opens at all. The domain is
dropped for the NT AUTHORITY pseudo-domain **in every locale spelling** —
matching only the English one left "NT-AUTORITÄT\SYSTEM" in a 120 px column
on a German system.

### Dumps were not debuggable

`MiniDumpWriteDump` was called with `MINIDUMP_TYPE(0)` — `MiniDumpNormal`:
stacks and module headers, no memory. WinDbg opens it and then answers almost
every question with "memory access error". Worse, without
`IgnoreInaccessibleMemory` a single unreadable region (guard page, driver-locked
memory) fails the whole write.

`DUMP_TYPE_FULL` is now the `procdump -ma` set minus token information (SIDs
and privileges are not needed to debug, and a dump is user data). A target that
refuses its whole address space is retried once at `DUMP_TYPE_REDUCED` — after
rewinding the file, because `MiniDumpWriteDump` writes from the current
position and the failed attempt left bytes behind.

### Grouping rejected a family for one foreign child

`same_image_family` returned `None` the moment any descendant had a different
image, so a browser with twenty renderers and one `crashpad_handler` rendered
as twenty-one flat rows. `application_family` keeps the members that belong and
leaves the rest where they are — which is why the group aggregate had to become
the members' own values (`family_cells`, now returning `CellValues`) rather than the
subtree's: a descendant shown as its own row must not also be counted inside the group.

Two rules group now, and the difference in strength between them is the design:
same image joins unconditionally (that is what keeps a 40 % renderer inside its
browser row), same PUBLISHER under a different image joins only while windowless
and idle and never across a system or launch boundary. Plus repeat runs of one
image under one parent (`sibling_run_key`), which the family walk cannot see
because the only process connecting them has a different image. `svchost.exe` is
excluded from run grouping on purpose — see `known-debt.md`.

### Dragging by the strip below the caption

`StartDrag` was sent from egui's `drag_started()`, which only fires once the
pointer has passed egui's drag threshold. Every pixel before that was movement
the window did not follow, so it jumped to catch up. It goes on the button
press now, like the real caption. Double-click-to-maximize had to be detected
by hand (time + distance since the last press in the region): handing the press
to the window manager ends egui's view of it, so its own click bookkeeping
never completes.

### The white flash restoring from the tray

`software_integration.rs` skips painting entirely while the window is hidden
(upstream documents an invisible window burning a whole core, emilk/egui#7776,
and forced repaints into one grow the stack until the process dies). A hidden
window also receives no `WM_PAINT`, so there is no way to have a frame ready
before it appears: `ShowWindow` composes the empty window and the app's first
frame lands a beat later.

Restores go through `NativeApp::restore_window` now, which sets `DWMWA_CLOAK`
BEFORE `Visible(true)`. A cloaked window is "visible" to Windows —
`window.is_visible()` returns true, so painting resumes — but DWM does not
display it. `finish_restore` uncloaks two frames later.

Two frames, and the countdown runs at the START of a frame, not the end: the
`Visible(true)` viewport command is applied AFTER the frame that issued it, so
the first frame that can present into a visible window is the next one, and
the one after that is safe to reveal. Counting at the end of a frame reaches
zero before anything has been presented, which is the flash again. It also
runs unconditionally every frame rather than from a one-shot callback, so no
path can leave the window invisible.

Cloaking is deliberately NOT the tray-hide mechanism: a cloaked window keeps
its taskbar button.

### The rest

- **Search** matched name/display/publisher/PID only. It now also covers
  description, owning user, service name, image path and command line,
  cheapest field first so the kilobyte-long command line is only scanned when
  nothing else matched. Startup and Services route through the same `Query`.
- **Multi-select** (`selection.rs`) backs both process tables with the native
  list-view gesture set. Rows are held as identities, never indexes — the list
  re-sorts on every tick. Fan-out is limited to the repeatable commands; the
  single-target ones follow a separate `primary`. More than one target always
  goes through the confirmation, which lists every one by name and pid.
- **GPU engines**: `HistoryPoint.gpu_engines` plus a "change graph to" menu
  (Overall / All engines / each engine). The menu's engine list comes from the
  history window, not the snapshot — the snapshot's list is sorted by
  utilization, so an engine that just went idle would drop out exactly when the
  user wanted to look at what it had been doing. The collector no longer
  truncates to the six busiest for the same reason.
- **Window chrome** (`win/window_chrome.rs`): caption/text/border colours plus
  `IMMERSIVE_DARK_MODE`, pushed only when the theme changes (each attribute
  recomposes the frame). What is NOT reachable, and why, is in `known-debt.md`.
- **Search box** gained a clear button; Escape clears it too.
- **Row names split by page.** Details is the diagnostic page and shows the
  IMAGE NAME only (`svchost.exe`); the description is available there as its
  own optional column. Processes is the app list and shows
  `Microsoft Edge (msedge.exe)` — description first, image name behind it,
  bracket dropped when it would only repeat the name. `ColumnId::Name` on
  Details sorts by image name, matching what it renders.
- **Process counts moved to square brackets**: `Microsoft Edge (msedge.exe)
  [24]`, and the group headers with them (`Apps [7]`). Round brackets now mean
  an image name on that page, so a count in round brackets would read as one.
- **Scroll fades off.** egui paints a 20 px background-coloured ramp at the
  top and bottom of every scroll area (`ScrollFadeStyle`, strength 0.5). Over
  a dense table it reads as a shadow lying on the list — a second, moving edge
  beside the header and the window frame. `strength: 0.0` in `theme.rs`.
- `ROW_H_DENSE` 22 → 20 px. That is the floor: 13 px row text needs a ~17 px
  line box and `icon_cell` derives its glyph side from `row_h - 6`.

## 2026-08-31 — tray polish, and the fabricated start time behind "no priority"

### Half the process list had no identity

Reported as "the priority tick is missing for some processes". It was 130 of
261, and the priority was only the visible half of it.

sysinfo reads a process's creation time through a process HANDLE and returns
**0** when it cannot open one — which unelevated is every svchost, every
protected service, System, Registry, Secure System. `sampler.rs` stored that
verbatim as `start_epoch_s = Some(0)`: a fabricated identity that no
`creation_epoch_from_handle` check can ever match, quietly poisoning every
PID-reuse guard for those processes. `GetPriorityClass` failed for exactly the
same set, leaving `PriorityClass::Unknown`.

Both now come from the kernel process table, which reports a creation time AND
a base priority for every process without opening anything:

- `cpu_load::start_epoch_of` fills a missing start time (and leaves it `None`
  when even the kernel table has none — never `Some(0)`).
- `cpu_load::base_priority` + `process_ops::priority_class_from_base` resolve
  the class from the base priority (4/6/8/10/13/24 → Idle…Realtime, compared
  as RANGES because a foreground normal process commonly reads 9).
  `GetPriorityClass` still wins where a handle opens; this is the fallback.

Both accessors read the retained raw table, NOT `LoadSample`: a load sample
needs two ticks to exist, and the first snapshot is the one the UI shows.
Result: unknown priorities went 130 → 1 (pid 0, which the kernel table
excludes by design). `hand_written_offsets_match_the_declared_layout` pins the
`BasePriority` offset against the `windows` crate's own struct, and
`unopenable_processes_still_report_an_identity_and_a_priority` pins the
end-to-end behavior including "no process may carry `Some(0)`".

### The Details tree is now a sort state, not a mode

The flat/tree switch is gone from settings and from the overflow menu's View
submenu. The tree IS `SortOrder::Hierarchical`, reachable only from the Name
column: click it a third time. Clicking any other column lands on a plain
direction, which is what leaves the tree — the user asked for an ordering by
THAT column, and a tree would keep children pinned under their parents. The
overflow menu keeps one "Process tree (Name column)" tick as the discoverable
way in and out.

`details_tree_view` (and the older `process_tree_view`) migrate into
`details_tree_hierarchical`, and the restore path runs even when no `[sort]`
entry exists — a migrated config has exactly that shape.

### Tray icon

- A single left click restores the window; double click still works.
- The notification-area menu follows the app's effective light/dark theme.
  There is no supported API: Windows themes popup menus from a process-wide
  preference set by two unnamed uxtheme exports (ordinal 135
  `SetPreferredAppMode`, 136 `FlushMenuThemes`). muda's `MenuTheme` is not a
  substitute — it documents itself as affecting a window's menu BAR only.
  Both lookups fail soft.

## 2026-08-31 — menus, scroll bars, stale process attributes, hierarchical tree

Four user-reported UI defects, three of which had a shared shape: the fix was
never in the tab that showed the symptom.

### Context menus were not menus

egui's `menu_style` sets `button_padding = (2, 0)` and then lets the global
`item_spacing.y` (6 px) separate the entries. The result was a column of
text-height labels with dead gaps between them — the gaps neither highlight
nor activate the entry under the cursor.

`widgets/menu.rs` now paints every entry itself: one uniform 28 px full-width
row, `item_spacing.y = 0`, a left check gutter so ticked and unticked labels
share a left edge, and a right gutter for submenu arrows. `menu::context_menu`
installs the style on the popup, and submenus inherit it through
`MenuConfig`. Two details that are easy to get wrong:

- Use `allocate_at_least`, NOT `allocate_exact_size`. Menus lay out
  top-down-JUSTIFIED and the "exact" variant re-aligns the desired size back
  inside the justified frame, leaving each row only as wide as its own label.
- The tick is a hand-painted polyline. `✓` is not in every installed UI font
  and a missing glyph renders as a tofu BOX — which is what the user was
  seeing and reported as "the checkbox looks ugly". The same reasoning
  retires `controls::checkbox` from inside menus (it drew a real 18×18 box
  next to menu text).

`entries_are_uniform_full_width_and_gapless` pins height, width and the
absence of gaps.

### Priority changes took up to ten seconds to appear

`win/sampler.rs` caches slow-changing per-PID attributes (priority, EcoQoS,
UAC virtualization) behind `ATTR_REFRESH_TTL` (10 s). Nothing invalidated
that cache when WE changed one of those attributes, so the menu kept ticking
the old priority until the TTL expired.

Two halves, both needed:

- `process_ops::note_attrs_changed` / `take_changed_attrs` — a process-global
  invalidation list drained by the sampler at the top of every tick. The
  broker path bypasses `process_ops`, so `core_service.rs` records it too
  (`noting_attrs`).
- `TaskManApp::run_action_refreshing` — refresh AFTER the action completes.
  `toggle_efficiency_mode` used to call `engine.request_refresh()` beside the
  dispatch, which races the executor's worker thread and samples the
  still-unchanged process.

No optimistic UI echo, deliberately: Windows silently downgrades a Realtime
request to High without `SeIncreaseBasePriority`, so echoing the requested
class would tick a value the OS never applied.

### Scroll bars painted over content

`ScrollStyle.floating_allocated_width` was 0, so the bars covered the last
~14 px of every table row, Performance card and dialog. It is now 14
(`bar_width` + `bar_outer_margin`), which moves the bar just outside the
content rect while keeping the thin-idle/expand-on-hover look.

`floating` stays TRUE on purpose. egui measures "is the content too large"
against the OUTER rect for floating bars and against the shrunken INNER rect
for solid ones; with solid bars, content whose height depends on its width
can flip the bar on and off every frame.

Consequence for `tablekit`: header and body are two independent scroll areas
sharing one horizontal offset. The body now reserves a bar lane and the
header (bars hidden) does not, so the header is fed the body's previous-frame
reservation via `prev_bar_use`/`store_bar_use`. Without it the two clamp the
shared offset at different maxima. `BODY_PAD_RIGHT`/`BODY_PAD_BOTTOM` dropped
to 6/4 — they are breathing room now, not bar clearance.

### The Details tree was a mix of hierarchy and alphabet

The tree sorted siblings by the active column, so it was never a literal
hierarchy. `details::SortOrder` adds a third state: clicking the sorted
column a third time (tree only) reaches `Hierarchical`, which ignores the
sort column entirely and orders siblings by CREATION time — System
Informer's cycle. It is also reachable from View ▸ Strict hierarchy.

Creation order, not snapshot order: `sys.processes()` is a hash map, so
"unsorted" would reshuffle the whole tree every tick. `start_epoch_s` then
PID is stable and is the order the OS actually created the children in.

Persistence: the shared `[sort]` line format is `column,ascending` and has no
room for a third state, so the flag rides in `[general]` as
`details_tree_hierarchical` next to `details_tree_view`.

## 2026-08-31 — per-process network without elevating the GUI (broker v2)

The GUI needed administrator rights to show the Network column, which defeats
the point of having a LocalSystem broker. Protocol v2 adds
`ProcessNetworkCounters`: the service hosts the ETW session and answers a
read-only, bounded query, so an ordinary unelevated GUI gets real numbers.
This deliberately reverses the "no telemetry endpoint" invariant — the
reasoning is recorded in `core-service.md`.

Version bumped rather than adding a variant to v1 on purpose: an older service
then fails the HANDSHAKE, which the client can tell apart from a REJECTION and
therefore fall back on. Slipping the variant into v1 would have made
"unsupported" indistinguishable from "denied", and the no-fallback-on-rejection
rule depends on that distinction. Cost: a one-time service reinstall.

### The bug this uncovered: leaked ETW sessions

First end-to-end run showed 0 KB/s everywhere despite a live 50 MB download.
The service HAD started its trace (log confirmed) and the GUI's requests were
accepted, so the counters had to be arriving empty. `network_trace_raw_vs_pruned`
separated the two candidate causes and reported `raw entries=0, live pids=273`
— the trace was receiving no events at all, so pruning was innocent.

Root cause: the session name included the pid. `Drop` stops the session, but a
force-killed or crashed process never runs `Drop`, and the next start picked a
DIFFERENT name — so orphans accumulated instead of being reclaimed. Four had
piled up from processes killed during development, and once enough sessions
have one provider enabled Windows stops delivering events to them. The module
doc even claimed stale sessions were reclaimed by name; that was never true
with a pid in it.

Fix: fixed, role-scoped names (`TaskMan-Net-Service`, `TaskMan-Net-App`) so
each host reclaims its own orphan through the existing
`ERROR_ALREADY_EXISTS` → stop → restart path, and never the other's.
`session_names_are_fixed_per_role_and_never_contain_the_pid` pins it. Also
hardened `totals_pruned`: an EMPTY live-pid set now means "the caller could not
enumerate", not "nothing is alive" — pruning against it would have wiped every
counter and produced the same silent all-zero symptom.

Verified: after cleanup, `raw entries=9, busiest = pid 23092 recv 50,075,955`
(exactly the 50 MB download), and the unelevated installed GUI sorted by
Network shows `codex.exe 633,1 KB/s` at the top. One session exists, and
force-killing plus restarting the GUI no longer adds any.

## 2026-08-31 — engine dropped pre-start demand (why the Network column stayed empty)

User report: the Network column still showed "—" after the ETW work landed.
The ETW session, the sampler wiring and the display model were all correct;
the bug was one line in `engine::run_loop`.

Root cause: while a lazily spawned engine parks waiting for `Start`, the
command loop matched `Ok(_) => {}` and **silently discarded every other
command**. The UI computes its telemetry demand on its FIRST frame — which is
deliberately before the engine is started — and `update_demand` only re-sends
when the bitmask changes. So `PROCESS_NET` was requested exactly once, into
the void, and the collector never learned it was wanted. The ETW session was
therefore never started, and `net_*` stayed `None` forever.

This was latent before: every other demand bit is only added when leaving the
default start page, and a tab switch re-sends. `PROCESS_NET` is the first bit
set on the DEFAULT page, so it is the first one that could be lost for good.
`SetInterval` had the same hole (an interval set before start was ignored).

Fix: remember demand while parked and apply it right after the factory runs;
apply `SetInterval` immediately, since the sampling loop reads the interval
from shared state anyway. Pause/Resume/Refresh remain meaningless before
`Start`. Two regression tests
(`demand_sent_before_start_reaches_the_collector`,
`interval_sent_before_start_is_honored`) fail against the old code.

Diagnosis path worth remembering: an engine-level integration test that
reproduces the UI's exact call order (`spawn_lazy` → `set_demand` → `start`)
separated "platform layer broken" from "app layer broken" in one run — the
platform test passed 235/235 while the GUI showed nothing, which pointed
straight at the plumbing between them.

### Network column now reads in bytes

Native TM fixes this column to Mbit/s, where realistic per-process traffic (a
few KB/s) renders as "0,0" and the column looks broken. It now uses the same
1024-based KB/s / MB/s units and one decimal as the neighbouring Disk column
(`format::format_process_net_rate`), so a browser at 3 KB/s is visible and the
two rate columns read consistently. Deliberate deviation from TM parity.

## 2026-08-31 — per-process network via ETW

Implemented on request, replacing the honest-but-empty "—" column.
`win/net_etw.rs` runs a private real-time ETW session on
`Microsoft-Windows-Kernel-Network` and accumulates the `size` field of the
TCP/UDP data events per PID.

Details that matter:
- **The PID comes from the event PAYLOAD, not `EventHeader.ProcessId`.**
  Kernel network events fire in arbitrary (usually System) context, so the
  header PID is not the traffic owner. All eight data events — TCP/UDP ×
  v4/v6 × sent/received — begin with `PID: u32, size: u32`, and that prefix is
  the only thing parsed.
- Only the *data* event ids (10/26/42/58 sent, 11/27/43/59 received) are
  counted. Connect/disconnect/retransmit/ACK events are ignored, or
  retransmitted bytes would be billed twice.
- **Administrator rights are required** to start an ETW session. Without them
  the monitor stays inactive and every process keeps `None`, which renders as
  "—" — never a fabricated zero. Availability is all-or-nothing and pinned by
  `per_process_network_is_unknown_or_measured_never_fabricated`. A failed
  start is remembered so an unelevated session does not retry a
  permanently-denied API every tick.
- Demand-gated on `TelemetryDemand::PROCESS_NET` (the bit was already
  reserved): the session runs only while Processes or App History is on
  screen, and `Drop` stops it and joins the consumer thread.
- Rates are deltas of cumulative counters over the tick interval, keyed by
  `(pid, start_epoch_s)` so a recycled PID cannot inherit a dead process's
  totals; the map is pruned to live PIDs each tick to bound memory.

Verified elevated against live traffic — EpicGamesLauncher/python/claude all
attributed with sane recv/sent, and the two ends of a localhost pair showing
mirrored counters. Measured overhead with the session running: 4.0 % of one
core vs ~3 % without it. The Network cells now explain themselves on hover
when unavailable ("needs administrator rights") instead of showing a bare
dash.

## 2026-08-31 — text rendering limits, graphics mode, and two measured findings

### ClearType is not reachable from this side (measured, not assumed)

User report: "fonts don't seem to have coloured sub-pixels, they look blurry
and fat". Confirmed by measurement: across a text region of our own window the
maximum per-pixel RGB channel spread is **0** — pure grayscale coverage. The
same measurement on the reference Windows Task Manager capture
(`taskmanpngs/1.png`) shows orange/blue fringes, i.e. real sub-pixel AA.

Why it cannot be fixed here: epaint stores every glyph in a SINGLE-channel
coverage atlas and tints it in the shader, and the renderers blend with one
scalar alpha. Per-channel coverage would need a 3-channel atlas plus either
dual-source blending or per-channel colour write masks in BOTH the wgpu and
glow backends — a fork of epaint + egui-wgpu + egui_glow. Upstream tracks it
as emilk/egui#2639. Recorded in `known-debt.md`.

What DID improve, and why:
- **Segoe UI Variable** (`SegUIVar.ttf`, the real Win11 UI face) is now
  preferred over the Win10 static `segoeui.ttf`, pinned to `wght=400`,
  `opsz=10.5` through `FontTweak::coords`.
- **Horizontal grid-fitting.** epaint's default `SmoothHinting` sets
  `preserve_linear_metrics: true` AND `symmetric_rendering: true`, both of
  which switch x-direction grid-fitting OFF, so vertical stems straddle two
  grey columns. The `Sharp` profile turns both off. Measured on a stem:
  `237 252 187 92` → `220 255 220 114` (a fully-lit column appears).
- **Coverage ramp.** egui's dark-mode default `2c − c²` lifts every partially
  covered pixel (0.5 → 0.75) — that is the "fat" look. `Sharp` uses raw
  coverage; measured ink over a fixed text region drops 277 → 225 (−19 %).
- All three are one user setting, `text_smoothing = sharp|standard|smooth`
  (default `sharp`), applied live; `TASKMAN_TEXT_SMOOTHING` overrides it for
  A/B comparisons.

### Software rendering is not viable on this stack (measured)

`render_mode` replaces the short-lived `gpu_acceleration` bool with
`auto | compatibility | software`. Continuous-repaint measurements on this
machine (Ryzen 7 5700X, 16 logical CPUs, 2400x1350 window):

| mode | backend | cost |
| --- | --- | --- |
| auto | wgpu D3D12, GPU | **0.2–0.3 cores** |
| compatibility | glow/OpenGL, GPU | **1.0–1.1 cores** |
| software | wgpu D3D12, WARP | **14 cores at 2.9 fps** |

WARP's cost is FIXED per frame, not fill rate: identical at 500x320 and
2000x1200 (10.5 vs 14.0 cores), identical for a near-empty paused window and a
full process list, and unchanged by present mode or frame latency. Nothing
this app draws can bring it down. Even at the normal 1 Hz sampling tick,
software mode sits at ~10 cores. It is therefore shipped with an explicit
warning in the settings dialog, and "no GPU trouble" is served by
`compatibility` (OpenGL — a different driver stack, still real-time).

### Per-process network is still not implemented

Checked on request: no Windows collector ever writes `net_recv_bps` /
`net_sent_bps` / `net_recv_total` / `net_sent_total` (the only writers are in
an `app_history` unit test), so the Processes and App History network columns
render "—" for every row. That is the intended honest-unavailable behavior,
not a regression; the ETW work is listed in `known-debt.md`.

## 2026-08-31 — Processes/Details table parity: heat map, status glyphs, type-ahead, tree

Seven user-reported gaps against native Task Manager and System Informer,
plus the root cause behind two of them.

Root cause found (efficiency mode never showed): `GetProcessInformation`
with `ProcessPowerThrottling` treats `PROCESS_POWER_THROTTLING_STATE.Version`
as an INPUT field. `efficiency_mode_state` passed a zeroed struct, so the
call failed with `ERROR_INVALID_PARAMETER` (87) for EVERY pid and
`power_throttled` was `None` system-wide — the leaf could never appear.
Verified out-of-band with a P/Invoke probe before and after (Version 0: 87
for all 235 processes; Version 1: Brave/Edge renderers report
ControlMask/StateMask `EXECUTION_SPEED`). Regression test:
`efficiency_mode_state_is_known_for_own_process`. Efficiency mode also moved
to its own 2 s sub-TTL (`POWER_THROTTLE_REFRESH_TTL`) inside the 10 s
attribute cache: it is a live status column, and one
OpenProcess/GetProcessInformation pair per process is cheap.

UI changes:
- **Heat map** (`theme::heat_blue` + `TmTable::heat_cells`): every numeric
  cell is now filled from a continuous gradient whose FLOOR is `heat_base`;
  the old model painted a flat band only for rows with a non-zero value and
  a single binary top-consumer highlight, so idle processes had unpainted
  holes. Curve is ease-OUT (`sqrt`) — intensities are normalized against the
  column maximum, so the old ease-in curve collapsed everything but the top
  consumer onto the base tint. `heat_low`/`heat_top` are gone.
- **Hover reaches the value columns**: the heat band is opaque and is painted
  after the row fill, so hovering only lit the name area. `TmTable::row`
  records its selection/hover fill in `row_overlay`; `heat_cells` re-applies
  it over the band. Light mode gets a dark wash (`row_hover_fill`) — a white
  one over a light background was invisible.
- **Status column glyphs** (Processes): orange pause for suspended, green
  leaf for efficiency mode, words moved into the row tooltip; only
  "not responding" stays spelled out. The glyphs deliberately do NOT create
  their own hover widgets — that would steal the row's hover state and make
  the highlight flicker.
- **Group rows summarize efficiency mode** (`Subtree::efficiency`): a
  collapsed `Brave Browser (24)` row already aggregates CPU/memory, so it now
  aggregates the power state too. That is where native TM shows the leaf, and
  it is what the user actually reported missing.
- **Type-ahead** (`search::list_type_ahead`): typed characters accumulate
  into a word for 1 s, so "svc" lands on svchost.exe instead of jumping to
  whatever starts with "c". One letter — or the same letter repeated — still
  cycles. All text events in a frame are consumed in order (fast typing
  delivers several per frame); buffers are keyed per list.
- **Dense rows** (`ROW_H_DENSE = 22`, `TmTable::row_h`): Details, Services and
  Modules pack their rows like native TM's Details tab. Processes/Users/
  Startup/App history keep the airy 32 px app-list spacing. `scrolled_rows`
  virtualizes on the table's own height; page-up/down counts match.
- **Details tree is expanded by default**: `State.collapsed` replaces
  `State.expanded`, so the tree always shows the COMPLETE hierarchy —
  including subtrees whose parents started after the page was opened, which
  the one-shot `ensure_tree_initialized` left collapsed. Parent links whose
  parent started AFTER the child are rejected (`is_plausible_parent`),
  matching System Informer's PID-reuse guard; unknown timestamps never
  reject. Indent tightened to 18 px.

Verified visually against live captures (leaf on Brave/Claude/Codex, pause on
a deliberately suspended process, sampled cell fills monotone
`#2E6FC4 > #2962AB > #2960A9 > #1C3D68 > #162C4A`).

## 2026-08-31 — foreign-session UX: repair now hands over to the installed copy

User report: the state "somewhat randomly" showed ForeignClient. Root cause:
not a bug in the state machine — the installed generation and the dev-tree
build had diverged (the final fmt/gate rebuild changed the hash after the
install), so dev-tree launches stopped hash-matching the installed copy and
the startup redirect declined by design; the service log confirmed the
rejected client paths were all `target\release\taskman.exe`. Launching the
installed copy showed Active — hence the perceived randomness across
launches.

UX fixes: repair from a ForeignClient session now installs this build AND
hands the session over to the installed copy (`dispatch_core_service_repair_and_switch`,
reusing `switch_to_installed_gui`), closing the loop in one click; the
ForeignClient text explains the rebuild/portable scenario and names both
buttons. The installed generation was refreshed to the current release build.

## 2026-08-31 — response-delivery race: state display flapped Running/Degraded

User report: the Advanced state alternated between "Active" and "broker
authentication failed". `handle_client` called `DisconnectNamedPipe`
immediately after writing the response; npfs discards queued outbound bytes
on disconnect, so the client's read raced the teardown — measured 24/40
delivered (drop: 40/40, flush+disconnect: 40/40). Lost pings surfaced as the
generic degraded message while the SCM still reported Running. Became visible
only after the DACL/identity fixes let non-elevated pings reach the response
stage at all.

Fix: broker drops its handle instead of disconnecting, in `handle_client` and
`reject_client` alike; the client drains the response and releases the
instance when its end closes. Also empirically validated
`USER_PIPE_ACCESS`/npfs requirements with a self-made-pipe bisection
(see tools history): grants without FILE_READ_ATTRIBUTES deny pipe client
opens regardless of requested mask.

## 2026-08-31 — real root cause: pipe DACL missing FILE_READ_ATTRIBUTES

Follow-up to the ForeignClient fix: the installed (non-elevated) GUI still
reported "broker authentication failed". Empirical ACL bisection on self-made
pipes proved npfs requires `DesiredAccess | SYNCHRONIZE |
FILE_READ_ATTRIBUTES` for pipe client ends; the broker's user ACE granted
only `0x00100083`'s predecessor `0x00100003` (no attributes), so every
non-elevated client was denied at open and elevated ones only worked via the
Administrators generic-all ACE. Second bug: the client's server-identity
check opened the LocalSystem service process, which non-elevated tokens
cannot do, so non-elevated GUIs could never complete the handshake.

Fixes: user ACE + client request now share `USER_PIPE_ACCESS = 0x00100083`
(data + attributes + synchronize); `verify_pipe_server` falls back to the SCM
view (pipe server PID == `ServiceStatus.process_id`, configured image ==
protected path, quotes stripped because windows-service keeps them) when the
direct image check is denied; the switch action is allowed from elevated
sessions (user-initiated, elevation inherited intentionally); ForeignClient
state keeps a secondary Repair button so a newer dev build can still upgrade
the protected generation. Verified live: non-elevated open + identity + ping
delivery against the reinstalled service; live test
`live_service_identity_verifies_without_elevation` added.

## 2026-08-31 — ForeignClient state: honest GUI↔service connection reporting

User report: the GUI said the core service "does not work" and repair "fails".
Diagnosis against the live machine showed the service, manifest, and pipe DACL
all healthy; the service log proved the running GUI had been launched from
`target\release\taskman.exe`, which the broker's path-based client
authorization rejects by design. The install behind the Repair button had
actually succeeded (fresh manifest + service restart), but the foreign session
kept being rejected forever and the generic "broker authentication failed"
detail made a successful repair look broken.

Fix: `service_state` classifies a healthy service + non-installed client image
as `CoreServiceState::ForeignClient` (new enum variant, unit-tested helper
`foreign_client_session`); the Advanced section shows an explanatory text and
a "Switch to installed copy" button backed by
`core_service::relaunch_into_installed_gui` (spawns the installed GUI with
`--single-instance-handoff`, then programmatic-exits the foreign session;
elevated sessions refuse). i18n keys: `CoreServiceForeignClient`,
`CoreServiceSwitchRequested`, `SwitchToInstalledCoreService`.

## 2026-08-31 — protected core service, persistent Details controls, overload resilience

Implemented the requested split architecture: the ordinary GUI owns all
telemetry/UI/user-path work, while a new delayed-auto LocalSystem
`taskman-service.exe` owns only versioned allowlisted control requests.

- **Service boundary:** local/remote-rejecting first-instance named pipe;
  one-user protected DACL; kernel client/server PID plus protected image-path
  binding; 64 KiB framed request/response caps; unknown-field rejection; two
  workers, queue cap 16, and pipe-instance cap 19. A protected ProgramData
  manifest pins schema, protocol, SID, paths, and SHA-256 hashes. Explicit
  broker rejection—and any post-authentication transport failure with an
  unknown outcome—never falls back to the GUI token.
- **Action safety:** brokered process actions require a positive sampled
  creation time, reject system/service/requesting-GUI/critical targets, then
  repeat exact identity and critical checks on the handle used by the action.
  Tree kill refuses unidentified descendants. Module unload stays narrowly
  allowlisted and re-enumerates exact base/path; module inventory and dumps
  remain local. UAC virtualization is a similarly narrow token operation with
  current-state menu marker, allowed-state check, and warning dialog.
- **Filesystem/SCM:** Program Files binaries are protected System/Admin-full,
  Users-read/execute; ProgramData manifest/logs are System/Admin-only with
  protected Administrator ownership. Directory/file handles are pinned against
  conflicting mutation while owner/group/DACL are assigned. Log startup
  accepts only the exact daily service-log name shape and rejects
  reparse/nested/non-file/hard-linked entries,
  and retains at most 14 daily files. The elevated helper never opens the
  interactive user's file log or mutates per-user redirect state. Install
  rejects reparse points, pins source and existing-destination handles against
  mutation, rejects hard-linked installed binaries, hashes pinned content,
  uses synchronized/write-through staging + atomic move, and verifies the
  destination. Upgrade waits for the old service process. SCM is
  delayed-auto LocalSystem with service SID, only `SeDebugPrivilege`, and
  restart actions at 5/15/60 seconds.
- **GUI handoff:** the successful one-time UAC install writes a per-user marker
  only after the helper's SCM start request succeeds; SCM reports readiness
  independently once the pipe is listening. Matching package/portable launches
  redirect before any window to the protected GUI, with Windows-safe argument
  quoting; a differing package hash remains local for repair/upgrade. Existing
  autostart and owned Task Manager replacement entries are migrated. Uninstall
  removes SCM capability and the marker while leaving protected files.
- **Parity/state:** literal PPID tree is on Details (not Processes); current
  priority and UAC states are marked; priority/affinity can be persisted per
  executable; sort state persists across all process/list tables; Process
  status reports suspended/not-responding/efficiency; modules can be unloaded;
  Delete confirms termination; close-to-tray and HKCU autostart are optional.
- **Resilience/startup:** two independent bounded 32-job GUI action lanes,
  no renderer-thread fallback, explicit overload feedback, above-normal (not high/realtime) control-plane
  priority, single-instance restore signaling, bounded ownership handoff for
  explicit elevation, condition-variable-coordinated SCM listener wakeup, lazy
  tray, background affinity and advanced-settings probes. Autostart migration
  rewrites only commands proven to be TaskMan-owned; settings input is capped
  at 4 MiB before parsing. A broker-worker panic aborts service mode so SCM
  recovery restarts a clean process rather than retaining degraded capacity.
  Windows WGPU remains D3D12-only with Glow fallback.

Final headless verification passed format, Clippy with warnings denied, all
166 workspace tests (71 app, 50 core, 40 platform library, 5 Windows
integration), the host release/package build, and the service protocol
self-check. The ZIP contains the 13,873,664-byte GUI and 1,378,816-byte service.
Linux cross packaging was skipped because neither supported cross toolchain is
installed. No GUI, UAC helper, ACL mutation, or service install/start occurred.

The earlier 2026-08-28 kill-path note below is historical: the current code
uses exact same-second creation identity (no ±2-second tolerance) and refuses
tree descendants whose creation identity could not be captured (no unverified
fallback).

## 2026-08-31 — GUI parity, literal process tree, Modules inspector, D3D12 trim

Broad parity/ergonomics pass against current Windows 11 Task Manager plus
selected System Informer diagnostics. No GUI/capture executable was launched
during verification so the active desktop remained undisturbed.

- **Process interaction:** native grouped ownership stays on Processes, while
  Details offers a persisted literal PPID tree; hierarchy-preserving search
  and sibling sorting; expand/collapse controls;
  arrow/Home/End/Page navigation; Delete opens an identity-bound end-process
  confirmation. Processes/Details menus now consistently expose copy, online
  search, file location, properties, dumps, and modules where supported.
- **Modules:** new async on-demand name/path/base/size inspector. Unload is a
  confirmation-gated diagnostic action restricted to same-architecture
  third-party DLLs. ToolHelp enumeration handles transient `ERROR_BAD_LENGTH`,
  surfaces unexpected iteration errors, and revalidates the exact process
  creation FILETIME plus module base/path before remote `FreeLibrary`; main,
  Windows, critical-loader, cross-bitness, and self targets fail closed.
- **Tables/settings:** Details gains description, publisher, parent PID,
  session ID, image path, page faults/sec, and I/O read/write columns;
  Startup/App History/Users/Services sort by headers; quiet column guides,
  keyboard list movement, and a Reset column widths setting were added.
  Settings is now resizable/scrollable and exposes the default page/process
  presentation. Registry startup publishers are resolved best-effort.
- **Performance/data:** lighter/resource-colored charts, graph-context CPU
  controls, responsive logical-CPU grids, combined network throughput, and
  cached native IPv4/IPv6/SSID/signal details. Unsupported App History network
  is `—` rather than a fabricated zero; the UI labels history as local-only.
  History disk writes are coalesced to 30 seconds plus shutdown.
- **Renderer/size:** WGPU is built with one native backend per target (D3D12
  on Windows, Vulkan on Linux, Metal on macOS), low-power adapter preference,
  FIFO/one-frame latency; Glow remains the fallback. This removes unused WGPU
  backend dependencies without removing recovery for problematic drivers.

Headless verification: `python build.py --check` passed format, clippy with
warnings denied, and 148 tests (69 app, 47 core, 27 platform, 5 Windows
integration); `python build.py --host-only` refreshed/package-checked the final
artifact. The EXE is 13,470,208 bytes versus the 14,656,000-byte baseline:
1,185,792 bytes / 8.09% smaller despite the added diagnostics. The feature
graph and binary string check contain DX12 but no Vulkan loader/API on Windows.
Linux packaging was skipped because neither `cross` nor `cargo-zigbuild` is
installed, as permitted by the non-`--require-all-targets` gate.

## 2026-08-28 — Security audit: 6 fixes (parser OOB, kill-path identity, hardening)

Full security audit of the workspace (source, deps, secrets, binary
hardening, runtime). Findings implemented:

- **SMBIOS Type-17 OOB panic** (`tm-platform/win/memory_info.rs`): the old
  guard `< 0x15` admitted spec-legal 0x15–0x1A-byte records but indexed up
  to 0x1A — index panic in `Sampler::lazy_init`, fatal because release uses
  `panic = "abort"`. Now every field read is length-guarded via the new
  pure `ram_static_from_table(table)` (probe is a thin wrapper), with
  regression tests for short (0x15) and full (0x22) Type-17 records.
- **Kill-path PID-reuse TOCTOU** (`tm-platform/win/process_ops.rs`):
  identity was only checked UI-side against a possibly-stale snapshot; the
  platform killed a bare pid (tree-kill children had NO identity check).
  `PlatformActions::kill_process` now takes
  `expected_start_epoch_s: Option<i64>`; `open_process_verified` reads the
  creation time THROUGH the freshly opened handle (handle-bound → immune to
  later pid reuse), ±2 s tolerance, fail-closed when the expected time is
  set but unverifiable. Tree-kill captures each child's birth at
  enumeration and re-verifies via the terminate handle; children without a
  captured birth fall back to the old unverified kill (their identity has
  nothing to do with the root's). Linux/macOS use the trait default and
  ignore the hint (documented).
- **Details context-menu identity gates** (`tm-app/tabs/details.rs`):
  priority/suspend/affinity now run the same start-time check against the
  live snapshot that End Task and Efficiency mode already had.
- **Elevated relaunch quoting** (`tm-platform/win/mod.rs`):
  `quote_win_arg` implements the MSVCRT/CommandLineToArgvW quoting rules
  (escaped quotes, doubled backslashes) for
  `relaunch_elevated_with_args`; round-trip tested against the real
  `CommandLineToArgvW`.
- **Sign-out confirmation** (`tm-app/tabs/users.rs` + `app.rs`):
  session Logoff parks in `TaskManApp::pending_session_logoff` and shows a
  confirm dialog (`session_logoff_dialog`, new `K::SignOutConfirm` key);
  Disconnect stays immediate.
- **Binary hardening**: `.cargo/config.toml` adds
  `-C control-flow-guard=yes` for windows targets (verified: Guard CF
  function table 0 → 1391 entries); `build.py` release builds add
  `--remap-path-prefix=<home>=` (strips the build-machine user name from
  panic locations; verified: zero personal-name strings in the shipped exe).
  RUSTFLAGS overrides config rustflags, so build.py restates the CFG flag.
- macOS `launchctl kickstart` target now interpolates `libc::getuid()`
  (the literal `$(id -u)` never resolved — launchctl gets no shell).

Audit evidence (2026-08-28, commit 93c460d): cargo-audit clean (456
deps), gitleaks clean (tree + 75-commit history), clippy -D warnings +
fmt clean, 134+ tests pass, `--selfcheck` green on the hardened release
binary. Offline app (no networking crates at all). Known coverage gap: no
cross/zigbuild on this machine → Linux x86_64 build/ELF inspection not
verifiable locally; ARM64/macOS targets are not built by build.py.

## 2026-08-28 — Settings: always-start-elevated policy + one-shot restart

Windows-only "Administratorrechte" / "Administrator privileges" section in
the settings dialog (inside the existing `Advanced` block, below the Task
Manager replacement):

- **Status line** — whether THIS process is elevated. `TaskManApp::new`
  queries `actions.is_elevated()` exactly once (`is_elevated` field);
  elevation is fixed at process creation, never per frame.
- **"Always start with administrator privileges"** (`start_elevated`,
  `[general] start_elevated` in config.ini): at startup, `run_gui` checks
  the setting BEFORE any window exists and, when this launch is unelevated,
  re-execs via `tm_platform::win::relaunch_elevated_with_args(args)`
  (ShellExecuteExW "runas", CLI args forwarded) and `std::process::exit(0)`.
  The elevated child re-reads the setting, is elevated, and proceeds — no
  loop. A declined UAC prompt logs a warning and degrades to a normal
  unelevated start (retried next launch). Guards: `TASKMAN_CONFIG_DIR`
  override (test/isolated context) never auto-elevates; `--selfcheck` and
  the `--taskmgr-integration` helper exit before the check. Every launch
  therefore shows a UAC consent prompt — inherent for third-party exes
  (Task Manager itself auto-elevates via its system-binary status).
- **"Restart as administrator" button** — one-shot elevation of the
  current session: `PlatformActions::relaunch_elevated()` (no args) on the
  action executor; on success the job sends `ViewportCommand::Close` from
  the executor thread — safe because `Context` is Send+Sync and commands
  queue into the next frame; eframe 0.36 exits the event loop gracefully
  (`should_close`), so `on_exit` still flushes settings + app history. A
  declined prompt surfaces the standard error toast; the single executor
  worker serializes repeat clicks, so two prompts cannot race.

Tooling note: `tools/capture.ps1` now seeds an isolated temp config dir
(`TASKMAN_CONFIG_DIR` + `config.ini`, ASCII on purpose — a UTF-8 BOM would
break the INI parser's first `[general]` header) instead of writing legacy
`settings.json` into the REAL config dir; this also keeps captures working
when `start_elevated` is on (auto-elevation is skipped under the override).

Verified visually via `tools/capture.ps1` with `TASKMAN_DIALOG=settings`;
UAC consent paths not exercisable headlessly. `build.py --check`
(fmt + clippy `-D warnings` + workspace tests, incl. release build)
passed.

## 2026-08-27 — Details column prefs persist; last resize handle grabbable

Two user reports, both on tables:

1. **Column visibility/order was session-only.** The Select-columns dialog
   state (`details::State.visible`/`order`) never reached `config.ini`.
   Fixed with two new settings fields: `col_visible` (`table -> id -> on`,
   ONLY entries differing from the built-in default, so future builds'
   new columns keep their designed default) and `col_order` (`table ->
   [ids]`, stored only while it differs from the built-in order). INI
   schema: `[columns.<table>.visible] <id>=0|1` and
   `[columns.<table>.order] order=<id>,<id>,...` — parsed under the
   existing `columns.*` prefix logic via `rsplit_once('.')`. Applied at
   startup in `TaskManApp::new` (`details::State::apply_saved_prefs`, with
   guards: never empty the table, sort column always visible, unknown ids
   skipped, missing ids keep built-in position); written back by
   `details::persist_column_prefs` on every dialog mutation through the
   usual debounced `save_settings()` path. Hidden GPU columns also lower
   telemetry demand correctly from startup.

2. **Last column's resize handle ungrabbable when the table is wider than
   the window.** egui hit-testing clips widget rects to the scroll area's
   clip rect; the header scroll area had NO content margin while the body
   reserves `BODY_PAD_RIGHT` (10 px), so fully scrolled right the last
   boundary sat flush at the viewport edge — only the inner ~6 px of the
   ±6 px handle were clickable, effectively unreachable. Fix: the header
   gets the same right `content_margin` as the body (both in
   `scrolled_table` and `scrolled_rows`), which also aligns header/body
   far-right geometry. Regression test
   `last_boundary_is_grabbable_when_scrolled_fully_right` drives the real
   `scrolled_rows` path (priming the stored body offset BETWEEN passes —
   egui pass memory starts lazily, and `insert_temp` is type-generic:
   an untyped `10_000.0` literal silently stored as f64 and was never read
   back by the f32 reader). Verified the test fails without the fix.

Tests: settings roundtrip + new-section parsing; details prefs
roundtrip/reorder/guards; tablekit last-handle drag. `build.py --check`
(fmt + clippy `-D warnings` + workspace tests) passed; release build
packaged.

## 2026-08-27 — Performance chart freeze (VecDeque ring wrap)

User report: sometimes the Performance graphs / card sparkline previews
stop updating while the rest of the app stays live. Root cause was NOT the
engine/wakeup path (engine → `request_repaint` → eframe event loop was
verified sound) but `TaskManApp.history`: a `VecDeque` with capacity
`history_cap + 8` that `poll_engine` keeps at `len == history_cap` via
pop-front/push-back. Once the ring wraps (after ~cap ticks — 2 min at
Normal speed), `as_slices()` returns TWO runs and the newest points live in
the SECOND one — which `performance::window()` discarded (`let (full, _)`).
Every frame then rendered a stale front-run: frozen for 119 of every 120
ticks (verified with a standalone ring probe). The one-tick catch-up blip
per cycle explains the "sometimes" flavor.

Fix: history is a plain contiguous `Vec<HistoryPoint>` (always
append-ordered; `push_history_point` extracted for the regression test
`history_retention_keeps_newest_point_visible`). Sibling hardening in the
same symptom class: `visible_slice` now scans backward from the newest
sample instead of `partition_point` (robust against a backward wall-clock
step leaving future-stamped older points), and `chart_multi` computes its
x-span with `saturating_sub` (the old `last - first` wrapped/panicked on
such data). If history ever becomes a deque again, windowing must handle
both slices or call `make_contiguous` — see the field doc in `app.rs`.

Tests: retention-through-wrap (app.rs), backward-clock-step window
(performance.rs); `cargo test -p tm-app` 55 passed, clippy clean, release
build packaged.

## 2026-08-27 — TM-parity resource sorting (flat list, no group sections)

Follow-up to the attribution fix, from a side-by-side screenshot: native
Win11 Task Manager keeps the Apps/Background/Windows sections ONLY when
sorted by Name; any resource sort (CPU/memory/disk/network) flattens the
whole list into ONE globally sorted sequence (family groups like
"Brave (29)" stay collapsible). We kept the sections, burying top
consumers.

Fix in `build_display_rows` (tm-app/tabs/processes.rs): group headers and
collapse are applied only for `sort_col < 2` (Name/Status); for resource
sorts `sort_blocks_globally` reorders the per-section emission: the
emitters produce self-contained BLOCKS (depth-0 head row + its expanded,
nested children), blocks are sorted by the head's representative value
(subtree aggregate for family/tree heads, own values otherwise) and
concatenated. Expanded families therefore stay attached while heads
compete globally. Group-collapse state is ignored in the flat view
(native TM offers no group toggles there either). Do NOT "fix" this back
to per-section grouping for resource sorts.

Also: the "Terminated processes" pseudo-row shows its count only when > 0
(a residual without observed exits — born-and-dead-within-one-window
churn is never sampled alive — must not read "(0)"); new i18n key
`TerminatedProcessesPlain`. NOTE for tests: a busy DIFFERENT-image child
of an app (≥ 1 % cpu) is intentionally promoted to a Background top-level
row by `promote_busy_external_tasks`, so it competes globally in the flat
view — block-attachment tests need same-image children.

Tests: flat ordering across categories (top consumer first, no headers),
name sort keeps sections, expanded same-image family stays attached,
pseudo-row label/tooltip.

## 2026-08-27 — CPU attribution completeness (terminated processes, interrupts)

User report: while compiling in a terminal, the Processes page showed NO
process owning the CPU load even when sorted by CPU. Root cause was in the
time-based accountant (`win/cpu_load.rs::build_sample`), not in grouping:

- **New processes got a fabricated 0 %** on their first sample
  (`.map_or(0.0, ...)` when absent from the previous sample).
- **Processes that terminated during the sampling window contributed their
  whole in-window CPU time to NO row**: the per-process loop iterates the
  CURRENT `SystemProcessInformation` table only, so a `rustc.exe` born and
  dead inside one ~1 s window (typical for small crates) was never seen at
  all. The global number (per-core accumulators) sees everything — hence
  "high load, no responsible process".

Fix (accounting completeness, all in `cpu_load.rs` + `win/sampler.rs`):
1. Processes born inside the window are credited their accumulated time
   since creation (which for them is exactly in-window time); reused pids
   get the same treatment (create_time guard).
2. `LoadSample` now carries `unattributed_pct` (global busy − Σ live-process
   in-window time) plus `exited_count`/`exited_images` (image names parsed
   from the NT table's `ImageName`, remembered from the previous sample).
3. `sampler.rs` splits the residual: measured `% Interrupt Time` (new PDH
   group `interrupt`, gated on CORE_PROCESS, counter path
   `\Processor Information(_Total)\% Interrupt Time`) → "System Interrupts"
   row (System/Windows group, TM parity); the rest → "Terminated processes
   (N)" row (Background) with exited image names as a localized hover
   tooltip. Both are SYNTHETIC `ProcessEntry` rows (`synthetic: bool` on the
   model, sentinel pids `u32::MAX`/`u32::MAX-1`), appended AFTER
   `refine_categories_and_group_apps` so the classifier never touches them;
   they sort/heat-map/search like any row. Rows show only above 0.5 % with
   a 5-tick hold-decay (`HeldPseudoRow`/`PseudoRowHold`) so bursty churn
   does not flicker; a measured-low interrupt value hides immediately (only
   UNKNOWN measurement decays — never read missing as zero).
4. Actions are withheld: no context menu on synthetic rows; the header
   aggregate comes from `snap.cpu.utilization_pct`, so no double counting;
   users tab skips them (no session); details shows them like native TM
   shows "System interrupts" (Del/kill guarded by `identity_is_live`).

KEY EMPIRICAL FINDINGS (pinned by a live-kernel unit test
`live_kernel_table_yields_sane_image_names`):
- `SYSTEM_PROCESS_INFORMATION.ImageName.Buffer` is an **absolute pointer
  into the output buffer** on this Windows build (NT writes the caller's
  buffer in place — matches ReactOS `SpiCurrent->ImageName.Buffer =
  (void*)(Current + CurrentSize)`); the Process-Hacker-style record-relative
  interpretation decoded 0/285 names here. `parse_image_name` therefore
  tries absolute / table-relative / record-relative candidates, all bounds-
  and control-character-validated, empty name on any doubt. The i18n
  `keys!` macro CANNOT take multi-line array entries (`expr` fragment
  matcher breaks on the newline before `,`) — keep entries single-line.

Tests: accountant unit tests (new-process credit, residual → exited
names, buffer conventions, live table), sampler hold/decay + append tests,
Processes-tab presentation tests (pseudo rows in the right groups, sorted
by CPU, tooltip only for synthetic rows).

## 2026-08-27 — command lines, real CPU speed, high-CPU background visibility

Three user-reported bugs fixed:

1. **Details command line always "—" on Windows**: `ProcessEntry.command_line`
   was never populated (only the Linux backend did). Fix:
   `process_ops::command_line_of(pid)` via
   `NtQueryInformationProcess(ProcessCommandLineInformation)`. IMPORTANT
   finding: on this Windows build the correct PROCESSINFOCLASS value is **60**
   (matching windows-rs 0.62's `Wdk_System_Threading` binding) — the older
   "class 92" reference does not work here (STATUS_INFO_LENGTH_MISMATCH with
   any buffer). Works with only `PROCESS_QUERY_LIMITED_INFORMATION` (no
   VM_READ); elevated/protected processes fail to open → None → "—". Wired
   through the 10 s TTL `PidAttrs` cache in `sampler.rs` (new field
   `command_line`); integration + unit tests spawn a child and assert the
   args are retrieved.
2. **Performance CPU speed stuck at base clock**: sysinfo's frequency comes
   from `CallNtPowerInformation(ProcessorInformation)` `CurrentMhz`, which
   reports the *nominal* clock constantly on modern Windows (verified: static
   3401 MHz on a 5700X even under load; WMI CurrentClockSpeed identical).
   Fix, Task-Manager-style: new demand-gated PDH group `cpu` with single
   counter `\Processor Information(_Total)\% Processor Performance`
   (`perfcounters.rs`; new `TelemetryDemand::CPU_SPEED` bit 8, set for
   Tab::Performance). `sampler.rs` computes `freq_mhz = base × pct/100`.
   Fallback ladder: counter warming → 0 (UI renders "—", never fakes data);
   counter permanently unavailable (`cpu_counter_failed`) → sysinfo value.
   Counter needs 2 PDH collections before formatting succeeds (matches
   existing `QueryGroup` warm-up). Verified live: idle 4.2 GHz, under load
   4.4 GHz (base 3.4).
3. **High-CPU background/CLI tasks invisible on Processes page**: TWO root
   causes, both fixed:
   - **Background/Windows groups render as TREES** — a busy build tool under
     a console shell (cmd → cargo → rustc, all Background) was hidden as a
     child row under the unexpanded shell row; only the aggregate leaked
     into the parent. Fix: Task Manager parity — **Background/Windows groups
     are FLAT lists** (every process its own depth-0 row with its OWN values,
     sorted by the current column, no expand handles). Only the Apps group
     keeps the family tree. Verified with a live-system repro test: busy
     powershell under cmd becomes a visible flat row.
   - App-absorbed external tasks: promotion pass in `derive_display_groups`
     (`promote_busy_external_tasks`, `is_external_family_member`,
     `PROMOTE_CPU_PCT = 1.0`): an absorbed non-root process with cpu share
     ≥ 1 % whose image differs from every family ancestor is reclassified to
     Background (with its absorbed descendants, wholesale) and appears as an
     ordinary flat Background row; same-image helpers (Chrome renderers
     etc.) stay folded like TM app children. Two-phase decisions (against
     pre-promotion categories) keep the result iteration-order independent.
     Guards learned from the HitmanPro report: **windowed processes are
     never demoted** (they are foreground apps), and the wholesale descent
     skips windowed children (they surface as their own app roots).
   - **Windowed absorption refined (`plausibly_same_application`)**: a
     windowed process folds into a windowless ancestor's family only when
     they share the image or the publisher (company from version metadata;
     unknown publisher falls back to permissive). Start-menu/COM launches
     are brokered by windowless shell-session processes (sihost,
     RuntimeBroker, dllhost — NOT explorer), which would otherwise adopt
     the launched app (HitmanPro case); those brokers plus browsers are
     launch boundaries now. Boundary check precedes the company check, so
     same-image secondary browser windows/PWAs start their own rows
     (TM shows PWAs separately); non-boundary same-company families
     (steam.exe/steamwebhelper) still absorb.
   - **Background/Windows family collapse (TM parity per user's TM
     screenshot)**: connected same-image families render as one expandable
     `Name (N)` row with the family aggregate ("Dropbox (7)"), expanding to
     member rows; unrelated same-name processes and mixed-image trees stay
     flat (`emit_flat_with_family_groups`, `same_image_family`).
   Existing test fixtures set explicit low `cpu_pct` where promotion would
   otherwise trigger (proc() helper defaults cpu = 1.0×pid). NOTE:
   `cpu_pct` is share of TOTAL machine capacity — a full core on a 16-thread
   machine shows as 6.25, not 100; don't key logic off raw "100%".

## 2026-08-27 — window placement UX, type-ahead scroll fixes, dialog chevrons

Three user-reported issues fixed:

1. **Window size/position not persisted**: root cause on the affected
   machine was `remember_window=false` in `config.ini` — a setting with NO
   settings-dialog UI, so it could not be re-enabled. The Settings dialog
   now has a "Remember window size and position" checkbox (i18n key
   `RememberWindow`, persists via autosave). Additionally, maximized state
   is now part of placement: while maximized, neither the restore size nor
   the position is clobbered with monitor geometry; `window-state.ini`
   gains a `maximized=` key and startup re-maximizes via
   `ViewportBuilder::with_maximized`. See `ui_state.rs` (Placement struct)
   and `NativeApp::ui` in main.rs.
2. **Select-columns dialog arrows**: the →/← text buttons sat under the
   floating vertical scrollbar (right edge) and could not be clicked. They
   are now painted chevron icons (`controls::icon_button`, new
   `icons::Icon::ChevronUp`), moved 16 px left of the scrollbar strip, and
   reordered to ↑/↓ (up = earlier position, down = later).
3. **Type-ahead scroll**: plain-letter navigation (Processes/Details)
   used `Response::scroll_to_me(Some(Center))` on a virtualized row, which
   (a) never fired for rows outside the rendered window (no vertical
   scroll at all) and (b) when it fired, targeted BOTH scroll axes,
   yanking the table horizontally. `tablekit::scrolled_rows` now takes a
   one-shot `focus_row: Option<usize>` and computes a vertical-only,
   minimal-move offset from the last frame's y-offset (`tm-rowsy` temp)
   applied via `ScrollArea::vertical_scroll_offset` on the request frame
   only. Callers pass the index from `scroll_to_pid.take()`; the per-row
   `scroll_to_me` mechanism is gone. Regression test:
   `focus_row_scrolls_vertically_only_even_for_unrendered_rows`.
   `search::cycle_process_initial` was genericized to `cycle_match<T:
   PartialEq + Clone>` and the Performance card column gained the same
   type-ahead (jump + vertical scroll via `scroll_to_me(None)`, which for
   full-width items can never move horizontally).

Also fixed (found by the heavy gate): `cpu_info::base_mhz_from_smbios_table`
returned `max(current, max)` while its tests document current-speed-
preferred-with-max-fallback — pre-existing failing test
`smbios_type4_current_speed_is_preferred`, now green.

Note: HEAD was not fmt-clean under the local rustfmt
(1.10.0-nightly 2026-08-25); `python build.py --check` failed on the
pristine tree. The formatting drift in previously untouched files
(fonts.rs, chart.rs, linux/*, win/mod.rs, taskmgr_replacement.rs) is
mechanical rustfmt output required to keep this machine's gate green.

Validation: `python build.py --check` (fmt, clippy -D warnings, all
workspace tests) + release build/packaging + `--selfcheck --mock` pass.

## 2026-08-27 — Processes app-grouping parity

The Processes page now builds a presentation topology instead of treating
raw PPID as UI ownership. Explorer and common shell launchers are boundaries,
so programs the user starts from Explorer/cmd/PowerShell/Terminal appear as
independent app groups while helpers remain under their app family. Raw
`ProcessEntry.ppid` is unchanged.

- App membership is rebuilt from visible-window ownership while preserving
  System classification; no-window backends retain collector categories.
- Display parent edges are cut across category boundaries and at app roots,
  so Explorer no longer inherits CPU/memory/subtree counts from launched apps.
- `Apps (N)` now counts top-level app groups (matching native `Apps (9)`);
  Background/Windows keep unflattened process counts.
- Cyclic/malformed PPID components stay visible instead of disappearing.
- Regression coverage covers Explorer launches, shell-launched GUI apps,
  app-group totals, aggregate boundaries, and cycle visibility.
- CPU load/accounting code was not changed.

Validation: code was statically reviewed through the GitHub connector. This
environment has no Rust toolchain/Windows runtime, so the requested local
build remains the final compile/runtime/UI check.

## 2026-08-26 — audit.md Phase 1 (correctness) implemented

All 11 Phase-1 items from the 2026 parity audit landed, each with
regression tests:

1. **Table width architecture (P0.1)**: `TmColumn::elastic` and the
   index-0/"width==0 sentinel" fill behavior REMOVED. Every column uses its
   configured/persisted width; unused viewport space stays blank on the
   right like native TM. `TmTable::new`/`make_table` lost the `name_min`
   param; `col_width(i)`/`total_width()` no longer take `avail`; layout is
   width-driven (rebuilt only on mutation). Double-click restores
   `default_w`.
2. **Per-column heat normalization (P0.2)**: `heat_cells` now paints given
   `HeatCell { intensity, text }` values; callers normalize per COLUMN over
   the whole display model BEFORE virtualization (`tablekit::norm`,
   processes' `normalize_heat`, users' `HeatMax`, apphistory maxima).
   "value>0 ⇒ 1.0" binary intensities are gone.
3. **Details GPU demand (P0.3)**: `show_gpu_columns` bool removed;
   `State.visible: BTreeSet<ColumnId>` is the single source of truth, both
   for rendering (dynamic column list) and `requires_gpu_telemetry()`
   demand derivation. Minimal Select-columns dialog added ("…" overflow),
   session-only persistence (see known-debt.md).
4. **Users search fixed**: old condition kept every active user visible;
   now query matches user display name OR any aggregated app name.
5. **Global search + shortcuts**: new `tm-app/src/search.rs` `Query`
   matcher (binary name/display/PID/publisher) used by Processes, Details,
   Startup (+publisher) and App History. Alt+F and Ctrl+F focus the global
   search field (`egui::Id::new("global-search")`).
6. **Performance Refresh now**: actually calls `refresh_all()`.
7. **Startup impact**: disabled items report `None` (win/startup.rs);
   enabled-without-data stays Unknown; real thresholds = later SRUM work.
8. **Group counters (P0.4/P0.5)**: `DisplayRow::GroupHeader(gi, total)`
   carries unflattened classification counts; grouped labels use O(n)
   whole-subtree process counts (`subtree_values_and_counts`). RowData lost
   its now-unread `group` field.
9. **Selection identity (§7)**: `selected_pid` replaced by
   `selected_process: Option<ProcessIdentity>`; `end_selected` validates
   start-time identity against the live snapshot before dispatch
   (`TaskManApp::identity_is_live`); Efficiency toggles validate too.
10. **Efficiency mode from OS state (§8)**: leaf icon/menu derive from
    `ProcessEntry.power_throttled`; `efficiency_pids` HashSet deleted;
    toggle issues one forced refresh so paused mode updates as well.
11. **History capacity (§10)**: `history_cap_for()` recomputes whenever
    `graph_seconds` changes (logic pass), truncating overflow.

Also fixed in passing (§23): services fetch + service-control workers wake
the UI via `Context::request_repaint` (Services page could stick on
"Gathering data" while paused). Stale cpu_load.rs doc rewritten to the 2026
metric split (current pages = time-based; utility survives as Details
"CPU Utility" column; legacy provider = future work).

Gates: fmt+clippy(-D warnings)+workspace tests+release build all green on
Windows (`build.py --check`, then `--host-only`); selfcheck --mock ok.

## 2026-08-26 — Visual parity pass vs real Win11 TM (taskmanpngs/ reference)

Measured the real Task Manager screenshots (taskmanpngs/1..7.png, captured at
133% scaling) pixel-by-pixel and re-derived the design tokens. Reference
logical sizes (Segoe cap≈0.75·font): rows 13, header labels 12, header
aggregates 17, group headers 20–21, sidebar/search/tab-title 15, titlebar 13,
kv rows 13 (pitch 22.5), captions 11, stat values 23, card titles 17,
page title 31. Colors (dark): content 0x191919, sidebar/chrome 0x202020
(sidebar LIGHTER than content), header separators 0x2D2D2D, heat base
(17,36,62), top-consumer cell (8,51,110), heat cell separators (41,50,63).

Changes:
- theme.rs: new palette (window 0x191919, sidebar 0x202020, stroke 0x2D2D2D,
  heat_top/heat_sep added), Body/Button text style 13.
- tablekit.rs: ROW_H 32, HEADER_H 57; `ui.spacing_mut().item_spacing.y = 0`
  before show_rows so rows TOUCH (the 6px default gap striped the heat
  bands); header agg font 17 at top+19, label font 12 at bottom−13;
  heat_cells now draws the flat TM style: base fill + brighter `heat_top`
  cell for each column's top consumer (max intensity) + 1px separators
  between cells. `heat_blue` gradient kept (dead_code) for future use.
- processes.rs: group headers 20px, NO background band (ref has none);
  heat intensities are binary (value>0 ⇒ 1.0) — top consumer per column wins.
- users.rs/apphistory.rs: same binary intensity model.
- app_ui.rs: nav items 15px text, h=38, accent bar 3×18; search box 495px
  wide with 15px font; cmd buttons 13px; toasts 13px.
- performance.rs: page title 31, right detail 17, card titles 17, card value
  lines 13, captions 11.5, big/med stat values 23 with 13px labels
  (56/48px blocks), kv rows 13px pitch 23.
- chart.rs: clippy `chunks_exact(3)` → `as_chunks::<3>()`.

Verified against ref by downscaling our 200%-DPI captures by 2/3 and
comparing crops side by side (shots/ui3-*.png).

## 2026-08-26 — Column/splitter resize ACTUALLY fixed (egui delta semantics)

**Root cause of "columns can't be resized" (persisted across the 2026-08-25
fix):** implement.md §8.1 claimed `Response::drag_delta()` is cumulative from
drag start — FALSE in egui 0.36. It is `pointer.delta()` = movement since the
LAST FRAME; only `total_drag_delta()` is cumulative. The shipped math froze a
drag-start width (`start_w + drag_delta().x`), so every frame reset the width
to ~its starting value: boundaries jiggled sub-pixel and snapped back when
the pointer paused. The 2026-08-25 fix (materializing the elastic Name
column) addressed a real but DIFFERENT failure layered on top; neither made
resizing work.

Fix (tablekit.rs + performance.rs splitter): accumulate each frame's delta
onto the LIVE width, `width = (width + dx).clamp(min,max)`; drop the
drag-start temp-data machinery entirely.

Also fixed in the same pass:
- Resize handles were registered DURING the cell loop, so each next header
  cell covered the right half (±6 px) of its neighbor's handle and won hit
  testing there — grabs landed on the cell and quick clicks even toggled
  sorting. Handles are now ALL created after the cell loop (topmost), full
  ±6 px grabbable; the last column keeps its right-edge handle.
- Double-click-to-default never worked: a `Sense::drag()` widget never
  receives egui click flags, so `double_clicked()` was always false. Now
  detected via `pointer.button_double_clicked(Primary)` while hovered.
- Regression tests drive REAL pointer events through an egui `Context`
  (`ctx.run_ui` + RawInput events; clear `out.textures_delta` or egui panics
  headlessly). Verified the test FAILS against the old math (730 ≠ 760).
  Test-authoring gotchas: egui counts multi-clicks ACROSS sequences within
  0.3 s (space sequences >0.3 s apart); boundary x positions must be derived
  from CURRENT column widths after any mutation.

implement.md §8.1/§14.1 corrected in place.

## 2026-08-25 — UI polish pass + Linux backend repaired & verified under WSLg

**Column resize root cause (tablekit.rs):** the elastic name column absorbed
viewport slack EVERY frame, so a manual drag of any other boundary was
cancelled in the same frame (dragged separator stayed put, Name/Status
divider shifted instead, regime flips around `spare == stored` read as
wobbling). Fix: `name_effective` is elastic ONLY while `width == 0.0`
(virgin sentinel); the first `drag_started` on any table materializes the
name width (value-preserving), after which all columns are explicitly
sized and boundaries track the cursor 1:1. Double-click on the name
separator restores fill mode via the 0.0 sentinel. Also: last column got a
right-edge resize handle; removed the extra stroke box around the Name
header cell; `table_avail` margin 6→16 px; body ScrollAreas got
`.content_margin(right:10, bottom:8)` so FLOATING scroll bars never paint
over the last column/bottom row (floating bars never reserve layout space;
reserving would desync header/body widths).

**Graph rendering root cause (chart.rs):** all area fills used
`Shape::convex_polygon`, but epaint fan-triangulates fills from vertex 0
(`fill_closed_path`) — only valid for CONVEX polygons. Concave series got
straight fan edges cutting across dips: fake linear ramps, cliffs, fills
floating above the line, white gaps (see graphpngs/1-3.png). Fix:
`fill_area_to_baseline()` builds an explicit x-monotone triangle strip
(2 verts + 6 indices per segment) that hugs the polyline exactly; used by
sparkline, core_chart (incl. kernel band) and chart_multi. Also: series
extractors (`disk/net/gpu_series`) now return one value PER window point
(0.0 when the device is absent; no more zero-filtering in net_series) so
series indices stay aligned with `timestamps_ms` — shortened series used
to plot at wrong x positions; chart_multi hover maps pointer time back to
the nearest sample via partition_point.

**Other UI:** checkbox hover theme-aware (accent border over faint tint,
no white flood in dark mode); chart strokes/fills strengthened, kernel
times = darker accent shade (`kernel_color`), per-theme secondary colors
(`pal.ok_green` not hardcoded dark-theme green).

**Linux backend (tm-platform/linux):** was NOT compiling — model additions
from Windows work (`CpuInfo::kernel_pct/per_core_kernel_pct`,
`GpuInfo::luid/shared_used_bytes`) never landed there, plus missing
`use std::sync::Mutex` and 5 clippy lints. Filled with documented "unknown"
values (empty vec / 0 / None) matching model docs & mock. Verified:
- `--selfcheck` real backend ok:true (CPU/mem/disks/networks/processes;
  GPU honestly empty — WSL2 exposes no /dev/dri for DRM).
- GUI runs under WSLg Wayland: wgpu+Vulkan at locked ~60 fps (Fifo), surface
  1100×720; glow renderer starts too. Note: wgpu hides "Microsoft Direct3D12
  (NVIDIA ...)" as not-Vulkan-compliant → renders via llvmpipe software path,
  still vsync'd 60 fps.
- `goto_services_for_pid`: cfg_attr allow(dead_code) on non-Windows (callers
  are cfg(windows)); keep compiling everywhere.

**WSL/Windows dual-host gotcha:** WSL builds produce `target/release/taskman`
(ELF) while the launched binary is `taskman.exe` — a WSL-side
`build.py --host-only` does NOT refresh the exe. Refresh it from WSL via
interop: `cmd.exe /c "... && set PATH=%USERPROFILE%\.cargo\bin;%PATH% &&
py.exe build.py --host-only"` (works; selfcheck via powershell
Start-Process -RedirectStandardOutput since GUI-subsystem console attach
fails through the interop pipe). Consider separate CARGO_TARGET_DIR per
host to avoid cache thrash.

## <YYYY-MM-DD> — Template scaffold created

Initial generic `AGENTS.md` / `llm-wiki` template. No project-specific
history recorded yet.

- 2026-09-08: Process Properties now uses a bounded scroll viewport (fixing the frame-over-frame vertical growth regression) and adds an on-demand Windows Security page. Security telemetry is identity-checked on the queried handle and includes process protection/PPL, critical state, exact image machine and active mitigation policies (DEP, ASLR, dynamic code, strict handles, CFG, Win32k lockdown, signature/font/image-load/child-process restrictions, CET, SEHOP, side-channel and payload restrictions).

- 2026-09-08: Process Properties vertical sizing now follows the user's actual resizable window height while keeping only the inner scroll body bounded. Windows security inspection moved onto PlatformActions and can use the authenticated LocalSystem core-service broker for SYSTEM/service processes; the broker request remains identity-bound and read-only, with local fallback for absent/older services.

- 2026-09-11: Set-affinity dialog gained Select all / Deselect all buttons above the CPU grid. Making the context-menu subject caption read as non-clickable took three rejected attempts: an outlined recessed chip (looked like a text input), a filled band (looked like a selected row), and dimmed caption text (hard to read). What shipped: the caption stays plain full-strength text and the menu separator was made visible — `pal.stroke` is mixed against the window background and lands two values off the popup fill on dark (0x2d on 0x2b), so rules on a popup now derive from the popup surface instead.

- 2026-09-11: Users page Network column was a hardcoded "—" — the tab aggregated CPU/memory/disk per session but never network. It now sums `net_recv_bps + net_sent_bps` per session and per app, tracks whether ANY member measured it, and keeps unknown out of the heat band and at the bottom of the sort. Unknown still renders "—" (with the Processes page's ETW explanation on hover), so a machine without the per-process network trace looks unchanged.

- 2026-09-11: Users page Network stayed "—" even after it started aggregating: the tab never requested `PROCESS_NET`, so the per-process ETW session was not running while it was on screen (demand is derived from the visible tab in `app.rs::update_demand`). Users now requests the same sources Processes does and mirrors its whole numeric block — six columns, draggable order persisted per table, per-column known/unknown, heat and sorting. The shared catalogue moved to `tabs/value_columns.rs`. Two related fixes fell out: the Processes hover explanation looked up the cell by LOGICAL index (wrong cell once columns were dragged), and the Disk activity column explained itself with the NETWORK string.

- 2026-09-11: Released v0.1.5 (tag on `7755950`, bump commit). Followed `build.md` §Publishing: `--check` + `--audit` green, version bump pushed on main, `build.py --all-targets` for all four archives, `sha256` beside each, `gh release create --latest`. Gotcha worth remembering: `gh release create --target <short-sha>` is rejected with `HTTP 422 Release.target_commitish is invalid` — pass the FULL sha. Published archives verified by re-downloading: checksum matches and both binaries pass `--selfcheck`.

- 2026-09-11: Both disk headers on Processes/Users read a flat "0 %" while a row showed a process at 51 % disk activity. `DiskInfo::active_pct` was `f32` and the Windows sampler published `perf.map_or(0.0, …)`, so "the PhysicalDisk PDH group is not collecting" became a measured-looking zero — and only the Performance tab ever requested `DISK_RATE`, so 30 s (the PDH keep-alive) after leaving it the counters shut down and the machine total the two disk columns are read against decayed to zero. Fixed at both ends: `active_pct` is `Option<f32>` on every backend (macOS has no source and says so; Linux keeps its diskstats value), `Aggregates::disk_pct` is `Option<f32>` and renders "—", and `update_demand` was split into the pure `app::demand_for` so a test can pin that every page showing the columns also requests the counters behind them. `--selfcheck` reports `disk_busiest_active_pct` (null = unmeasured). Renamed with it: `Disk` → `Disk I/O` / `Datenträger-E/A` (I/O bytes the process asked for, cache hits included) and `Disk activity` → `Disk active time` / `Aktive Datenträgerzeit` (its share of the time the disks were really busy). Header label widths were measured against the app's own font before shipping the longer German strings — the header clips, it does not ellipsize.

- 2026-09-11: Chart area fills were built with `Color32::from_rgba_premultiplied(r, g, b, 34)` — full-strength components handed over with an alpha claiming they had already been scaled by it, which blends ADDITIVELY. Over the dark card fill a CPU series composited to roughly `#71e7ff`, i.e. the "translucent" infill came out brighter than the `#4cc2ff` line bounding it, so every graph read as a solid slab with no outline. `widgets/chart.rs` now derives fills through `area_fill()` (`from_rgba_unmultiplied`, `FILL_ALPHA = 72`) on all three shapes (sparkline, core tile, `chart_multi`), and the kernel-time band through `kernel_fill()`/`kernel_shade()` — the readout swatch uses the opaque shade, a translucent one was a smudge on the panel fill. Second fix in the same pass: a Performance card lifts onto `pal.card_bg` when selected or hovered, and the mini graph kept painting `card_bg` too, so the cell dissolved into the row exactly when pointed at. `paint_sparkline` now takes the cell background and the card passes the new `Palette::card_bg_sunken` while raised.

- 2026-09-11: Paired chart series were told apart only by transparency. `gamma_multiply(0.62)` scales a `Color32`'s ALPHA along with its components, so disk write, network send, CPU kernel time, memory committed and the GPU engine ramp were all "the primary colour with more background showing through" — and `widgets::chart`'s own translucent area fill then thinned that again. Two fixes: the three genuinely overlaid pairs got opaque partner colours a HUE apart (`Palette::cpu_kernel_graph` indigo, `disk_write_graph` gold, `network_send_graph` teal, each tuned per theme), and the merely subordinate series (memory committed, GPU dedicated memory, the `all engines` brightness ramp) go through the new `theme::toned(pal, color, factor)`, which mixes towards `card_bg` and stays opaque. `core_chart` now takes `kernels: Option<(&[f64], Color32)>` instead of deriving the band colour as `color / 2` internally, so a core tile and the aggregate CPU chart paint kernel time identically. Pinned by `theme::tests::paired_series_are_opaque_and_far_apart`.

- 2026-09-11: Chart hover readouts now LOCK onto the sample they first named. A rolling chart slides a fresh sample under a motionless cursor on every tick, so the readout kept renaming its value and the spike being inspected was gone before it could be read. `widgets/chart.rs::pinned_sample` remembers a `Pin { at_ms, pointer }` in `ctx.data` under `<widget id>.with("readout-pin")` and resolves it back to an index through the new `nearest_at()`; because the marker is drawn from that index it travels left with the sample instead of standing still over changing data, and the existing age line ("12 s ago") counts up so the lock reads as deliberate. Released when the pointer moves more than `PIN_SLACK` (1 px, so sub-pixel jitter does not count), when the pinned sample rolls out of the window, and when the chart stops being hovered (`hover_pos` clears it). Charts with no timestamps, or fewer timestamps than samples, never take a pin and stay on the even-spacing fallback.

- 2026-09-11: Graphs compressed their own history instead of scrolling it. `chart_multi` derived the x axis from the samples themselves (`t0 = first`, `span = last - first`), which pins the oldest sample to the left edge however little history exists: a half-filled window drew 30 s of data across a caption reading 60 s, and each new sample squeezed the older ones slightly further left rather than moving the whole curve. Visible as "the left side is static, only the right edge updates" — for the first `graph_seconds` after launch, and for the full duration again after widening the window setting. `core_chart` had the same defect in its even-spacing form (`i / (n - 1)` over a growing `n`). Both now take `chart::TimeAxis { stamps, window_ms }`, built per page beside `timestamps(win)` from `settings.graph_seconds`: the newest sample sits at the right edge, every other sample is placed by its real age, and the part of the window with no data yet stays empty the way Task Manager's does. Pinned by `the_axis_spans_the_configured_window_not_the_samples_it_has`, which reads the painted polyline back out of the frame.

- 2026-09-11: Released v0.1.6 (tag on `4840c52`, the bump commit). Same `build.md` §Publishing path as v0.1.5 and no new surprises: `--check` + `--audit` green, bump pushed on main, `build.py --all-targets` for all four archives, `sha256` beside each, `gh release create --latest` with the FULL sha as `--target`. One format note worth keeping: `sha256sum` writes `<hash>  *<file>` in binary mode, and the published `.sha256` files are normalised to the documented `<hash>  <file>` so `sha256sum -c` works from the download directory. Verified by re-downloading all four: checksums match, the Windows zip carries `taskman.exe` + `taskman-service.exe` and passes `--selfcheck --mock`, and the Linux x86_64 binary passes a real `--selfcheck` under WSL.

- 2026-09-12: Released v0.1.7 (tag on `c235a64`, the bump commit). Routine run of the `build.md` §Publishing path, nothing new: `--check` + `--audit` green, bump pushed on main, `build.py --all-targets --require-all-targets` for all four archives, `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Small release — the only user-visible change since v0.1.6 is the charts' left-edge lead-in plus the 62x40 → 74x48 mini graphs; the rest is the vendored-winit `*.png` ignore fix and the `array::from_fn` clippy fix. Verified by re-downloading the x86_64 pair: `sha256sum -c` OK, the Windows zip carries `taskman.exe` + `taskman-service.exe` and passes `--selfcheck` on both the mock and the real backend (reporting `version=0.1.7`), and the Linux x86_64 binary passes a real `--selfcheck` under WSL. The two ARM64 artifacts remain unrunnable on this host, so they are build-verified only.

- 2026-09-12: The GUI randomly stopped recognising a healthy core service, and the cause was that the broker was dying. `connect_pipe` mapped `ERROR_NO_DATA` to `Err` and the accept loop propagated it out of `run_broker`, so any client that opened the pipe and dropped the handle before the server reached `ConnectNamedPipe` terminated the LocalSystem service; SCM recovery restarted it 5 / 15 / 60 s later. Reproduced from an ordinary user session: ~17 connect-and-close opens killed it (System event 7024, service-specific error 1, then 7031 + restart). A second defect fed it — the accept loop re-armed its listener only AFTER resolving the accepted client's image, leaving a window with no listening instance, so a single-threaded client saw `ERROR_PIPE_BUSY` on roughly half its opens and the client's single `WaitNamedPipeW` retry regularly lost the follow-up race too. Fixes: `connect_pipe` returns `AcceptOutcome` and a vanished client spends the instance without failing; no per-connection error terminates the broker (16 consecutive failures still do, so a dead listener stays visible); the listener is re-armed before identity resolution (`PIPE_INSTANCE_CAP` 19 → 20); the client retries busy until a 1 s deadline; `service_state` no longer calls an unanswered pipe an authentication failure; and the sampler tolerates 3 consecutive unreachable ticks before demoting a working broker source for 30 s. Pinned by `a_client_that_closes_before_accept_is_not_a_broker_failure`. Note the fix only takes effect once the installed service binary is replaced — Advanced settings → Repair.

- 2026-09-12: Verified the broker fix against the repaired install and closed the follow-up it exposed. Before: ~17 connect-and-close opens killed the service. After: 1400 of them left it RUNNING, and a client mirroring the product's retry loop got 1050/1050 opens with a mean of 0.1-0.34 ms and a WORST case of 2.5 ms even with four threads hammering — so `PIPE_BUSY_RETRY` (1 s) has ~400x headroom and only bites on a genuinely wedged broker. Careful with raw busy counts as a metric: a tight C# loop doing nothing but CreateFile/CloseHandle outruns any single-threaded acceptor and reports ~99% `ERROR_PIPE_BUSY` on the FIXED server, which says nothing about the product path — measure the retry loop's outcome and latency, not the first-attempt rate. Separately, "the GUI picks up a newly installed service but takes several seconds" was the sampler backing off the BROKER and the LOCAL ETW trace together: one `NET_SOURCE_RETRY` (30 s) timer gated both, so a service installed from Advanced settings could wait most of that window. The broker is now re-checked every tick while the source is `Unavailable` (an absent one costs a single failing `CreateFileW`) and the 30 s timer throttles only the local ETW start. The residual delay is inherent and stays: a rate needs two cumulative samples and the first disk window is discarded below `MIN_WINDOW_MS`, so the columns fill about two ticks after the broker answers.

- 2026-09-12: Per-process "Disk active time" was hypersensitive - rows flapping between 0 % and 100 % - because it was a share of the window's disk service time, NOT a share of time. `apply_process_disk` computed `proc_service_time / total_service_time`, so on a nearly idle disk one I/O request made its issuer 100 % of all the disk work that happened: a true statement about a denominator carrying no information. Measured on this machine with repeated `--selfcheck` runs of the installed GUI: `disk_busiest_active_pct=0.00 %` with `process_disk_busiest_pct=91.18 %`, and `0.00 %` with `41.94 %` - a row reading 91 % under a header reading 0 %. The old design was deliberate and documented in `Aggregates::strings` ("the disks are 43 % busy and this process accounts for 100 % of that"), but it has no guard on the denominator and the row is never readable on its own. Rows are now scaled by the machine total (`share x machine_active_pct`), so the column means what its label says - the percentage of WALL TIME the disks were busy for that process - rows sum to the header instead of needing it as context, and the noise collapses in proportion to how little the disks did. An unmeasured machine total leaves rows unknown ("-") rather than fabricating one. The scaling lives in the pure `sampler::disk_active_pct` so `disk_active_time_is_wall_time_not_a_share_of_an_idle_disk` can pin it on the real measured numbers, including that no row ever exceeds the header. Note the dev tree cannot verify this end to end: an unelevated dev-tree binary is a foreign client the broker rejects, so `--selfcheck` reports `process_disk_readings=0` (correctly unknown) - the installed GUI is needed.

- 2026-09-12: The Disk active time column flashed "-" for one tick after restoring a minimized window. `apply_process_disk` rejects a window shorter than `MIN_WINDOW_MS` (100 ms) and returned early, which leaves EVERY row `None` - the whole column blanks at once, which is what makes it visible. Two things produce a short window: the sampler thread being starved while the window is restored, so the next engine tick lands milliseconds after the last one; and `probe_disk_source`, which deliberately threw its sample away. Throwing it away is not free the way it is for network, because the disk answer DRAINS its window: the discarded probe left the next drain covering only the microseconds since it, guaranteeing a rejected window on every probe tick. `probe_disk_source` now returns `(DiskSource, Option<ProcessDiskSample>)` like `probe_net_source` does, and a rejected window carries the previous tick's values forward (`Sampler::last_proc_disk`, pruned to live pids, cleared whenever the source is given up so nothing is inherited across a gap of unknown length) instead of reporting unknown. The carry is identity-checked: a recycled PID gets unknown, never the dead process's numbers. Same convention the CPU path already used ("when a window is too short to be trustworthy we keep the previous sample"). Pinned by `a_window_too_short_to_measure_carries_the_last_reading_forward`.

- 2026-09-12: Released v0.1.8 (tag on `1c5e6a9`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets --require-all-targets` for all four archives, `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Release covers: LocalSystem broker service stability (vanished clients no longer terminate broker, pipe listener race eliminated, faster retry/broker detection), disk active time scaled by machine total to wall time with short-window carry-forward, and table scroll anchoring majority displacement so CPU-sorted lists no longer drift downwards. Verified packaged archives: `taskman.exe` and `taskman-service.exe` pass `--selfcheck` in the Windows zip (reporting `version=0.1.8`), and the Linux x86_64 binary passes real `--selfcheck` under WSL.

- 2026-09-14: Released v0.1.9 (tag on `491427e`, the bump commit). Followed `build.md` §Publishing path: `--check` + `--audit` green, stable clippy green, bump pushed on main, `build.py --all-targets` for all four archives, `sha256` beside each, `gh release create --latest` with the full sha as `--target`. Release covers: configurable process dump types (Minimal, Limited, Normal, Full) via context submenu matching System Informer / Process Hacker, and WH_KEYBOARD_LL low-level keyboard hook interception of Ctrl+Shift+Esc in fullscreen games with forced foreground window activation. Verified packaged archives: `taskman.exe` and `taskman-service.exe` pass `--selfcheck` in the Windows zip (reporting `version=0.1.9`), and the Linux x86_64 binary passes real `--selfcheck` under WSL.

- 2026-09-22: Source-quality audit pass (user-requested "lowest quality aspects" review, then implement the recommendations). Four behavioral fixes: (1) `set_efficiency_mode_batch` returned `Ok(())` unconditionally and toasted success for an all-refused batch — the count/error pattern now lives once in `action_executor::apply_batch` (count successes, `Err(first_error)` only when ZERO succeeded), shared by the efficiency, priority and affinity batches, pinned by `apply_batch_*` unit tests; (2) the Services tab spawned a raw `tm-svc-fetch` thread instead of using the executor, so a failed spawn left `services_fetch` claimed forever ("Gathering data" with no recovery) — it now runs through `run_quiet` with the same queue-full/None fallbacks as Startup/Users; (3) eleven `settings.save()` call sites wrote `config.ini` synchronously on the UI thread, bypassing the coalescing `SettingsWriter` — all now go through `app.save_settings()`, and `Settings::save` (the blocking entry point) is deleted rather than left as a trap; (4) `hotkey_hook`'s `HOOK_CALLBACK.lock().unwrap()` was the last production raw lock — switched to `tm_core::sync::lock` (poison recovery; a poison panic here would abort the process carrying desktop keystrokes). Structural/dedup: `tablekit` gained `cmp_ignore_case` (iterator-based, zero allocation per comparison — every tab used to build two `String`s per `sort_by` comparison), `directed`, and `TmTable::apply_auto_fit`, adopted across all seven table tabs; the module-wide `#[allow(dead_code)]` on `app_ui::original` is gone (the shadowed duplicate `original::tab_header` it existed for was deleted), and the three `dispatch_core_service_*` functions moved from the chrome file into `action_executor.rs` where the lane they dispatch onto lives. New tests: i18n de/en placeholder-parity over every key (macro now emits `ALL_KEYS`), Services sort contracts (case-insensitive, pid-less last in either direction, native status rank), executor queue/toast behavior. `SAFETY:` comments added to the riskiest unsafe sites (FreeLibrary transmute, sampler termination check, hook struct deref, broker handle/SID transfers). Naming: `tabs/apphistory.rs` → `tabs/app_history.rs` (persisted string keys `"apphistory"` deliberately unchanged — config.ini compat). Dead workspace `windows` entry now the single version source (`workspace = true` in tm-app/tm-platform). Deliberately NOT done this pass (assessed, not worth the churn/risk yet): splitting the god-files (`details.rs` 4.8k, `processes.rs` 4.4k, `sampler.rs::sample_inner` ~630 lines) — mechanical but a huge diff; worth doing as a dedicated follow-up.
- 2026-09-24: Targeted source-quality follow-up. `stop_service_for_upgrade`
  now stops and waits through SCM status rather than requiring `SYNCHRONIZE`
  on the LocalSystem process; live upgrade/rollback still needs disposable-VM
  validation. Core-service repair/switch controls clear in-flight state on
  errors. The sampler no longer promotes same-name candidate paths into a
  process identity (and therefore into saved scheduling-rule matching), nor
  infers SYSTEM/SID/elevation from Session 0 or a familiar name alone. App
  History preserves a slow deferred load, merges observations after it
  arrives, skips first-sighting rate overcount, and tracks non-system
  processes on Unix where App classification has no window source. Broker
  network/disk calls run on one
  bounded client worker so a silent service cannot freeze sampling; oversized
  telemetry responses report unknown rather than partial rows as zeros.
  The service-host token unit test now asserts only the current user's readable
  token because this unelevated Windows host denied TOKEN_QUERY for all 84-85
  service hosts; the SCM catalog has its own account coverage. The full gate
  exposed `cargo-zigbuild` installed without `zig`; `build.py` now selects its
  musl fallback in that case. The automated gate passed. Installed-service
  upgrade/rollback and elevated ETW behavior still require disposable-VM
  testing.

- 2026-11-22: GUI-reliability audit implementation (six claims: lost pixels in the CPU
  renderer, restore acknowledged before the window was usable, placement broken on
  mixed-DPI/disconnected displays, fatal/hanging graphics-resource failures, close-to-tray
  without a tray icon, stuck drags plus synchronous file pickers). Claim-by-claim:
  - **Presentation:** `vendor/egui/crates/eframe/src/native/software_integration.rs` no
    longer uses softbuffer on Windows. `platform_surface` owns a `CreateCompatibleDC` +
    top-down `CreateDIBSection` buffer; `present_rects` checks every `BitBlt`, validates
    only the blitted rects and returns `Err` (retried in 50 ms) instead of freezing
    garbage; `os_update_rect()` (`GetUpdateRect`, queried before `DefWindowProcW`
    validates) is merged by `rects_to_present` so a zero-tile `WM_PAINT` still blits; every
    GDI step is fallible (release builds abort on panic); the buffer is bounded to 64
    megapixels. Non-Windows keeps softbuffer behind the same
    `FrameBuffer`/`SurfaceState` shape — and `cargo check --target
    x86_64-unknown-linux-gnu -p eframe --features software` is now part of understanding a
    change here: the previous state did **not** compile for Linux (`age()`/`pixels_mut()`
    do not exist on `softbuffer::Buffer`), which `build.py --check` caught only because it
    cross-builds Linux.
  - **Restore/ack:** `restore_window` no longer calls `acknowledge_show`; `finish_restore`
    acknowledges after a painted frame (`painted_since_restore`, bounded by
    `RESTORE_MAX_TICKS = 8` / `RESTORE_ACK_DEADLINE = 2 s`) and warns when it gives up.
    Uncloaking re-reads `DwmGetWindowAttribute(DWMWA_CLOAKED)`, `ensure_window_on_screen`
    repairs off-screen geometry, `raise_above_topmost` outranks a lingering topmost
    fullscreen game, and `ensure_presentable` covers the hotkey worker's busy outcome.
  - **Placement:** `ui_state` persists `position_px=` (physical pixels) next to the legacy
    logical `position=` (both still parsed and written); startup applies the pixel position
    and fits the rect into the **virtual desktop** (`GetSystemMetrics(SM_*VIRTUALSCREEN)`,
    not the nearest monitor's work area — a window deliberately spanning two monitors must
    not be shrunk, and a degenerate bounds rect returns untouched instead of panicking in
    `clamp`); `ensure_window_on_screen` also runs on every restore and on a monitor-size
    change; `min_inner_size` is clamped to the largest monitor and the window is created at
    `size * ui_zoom` so the first frame's read-back matches (with a warning if the egui
    context is ever already zoomed at creation).
  - **Graphics failures:** GDI failures are `Result`s, no allocator thread to wait on, and
    `egui-wgpu`'s `recreate_surface` creates the replacement before dropping the old
    surface (a failed recreate used to delete the map entry, so the new retry had nothing
    to retry and a paused window stayed stale); zero-size surfaces no longer `expect`.
  - **Tray:** `TRAY_STATE` (starting/ready/failed) gates both close-to-tray and a
    start-minimized launch (`INITIAL_HIDE_TRAY_WAIT = 3 s`); `rescue_window_hidden_without_tray`
    brings back a window hidden to a tray that later failed.
  - **Input/dialogs:** `WM_CAPTURECHANGED` synthesizes button releases, egui clears held
    buttons on focus loss, a release after `CursorLeft` is forwarded at the last known
    position; the dump picker and the Run dialog's Browse run on their own threads and are
    polled; `run_shell_action` moved `open_url`/`open_file_location`/`open_properties` onto
    the action executor; `ActionExecutor::run` drops an empty success message (never an
    error); the Select columns list height is clamped to the viewport.

  Review pass (independent read of the diff, before the commit) caught five real defects
  that were then fixed: (1) the software backend processed viewport commands *before*
  painting, so eframe's first-frame reveal overrode a start-in-tray `Visible(false)` and
  left the window visible — `EpiIntegration::post_rendering` now takes
  `reveal_first_frame` and the backend tracks the app's own visibility request
  (`note_visibility_commands`); (2) the synthesized capture-loss release carried the press
  position, so within 0.6 s it registered a **click** on whatever sat under it — replaced by
  `Event::PointerButtonReleasedOutside` (release with `click: None`), shared with the
  focus-loss arm through `release_all_buttons_without_click`; (3) fitting every window into
  the nearest monitor's work area shrank legitimately monitor-spanning windows — now the
  virtual desktop is the fit target; (4) `fit_rect` could panic on a zero-width bounds rect
  (`clamp` with `min > max`) inside the event loop — it returns the rect untouched; (5) an
  earlier iteration put the empty-toast filter in `toast_from`, which would also have
  swallowed a whitespace-only *error* message — the filter lives only in
  `ActionExecutor::run`'s success path. Also added: a `Drop` guard for
  `pending_deltas` (a hidden window exiting with a pending `TexturesDelta` panicked in debug
  teardown) and an owner HWND for both async pickers (`crates/tm-app/src/dialogs.rs`, via
  the published window), so a system dialog cannot be buried behind the main window.
  Gates: `pwsh tools/check-fork.ps1` green, `python build.py --check` green (fmt, clippy
  `-D warnings`, all workspace tests, Windows release + setup, Linux glibc cross-build),
  `cargo +stable clippy --workspace --all-targets --all-features -- -D warnings` green.
  Still open: the audit asked for the display-change / exclusive-fullscreen / hung-renderer
  scenarios to be reproduced on a real desktop; they cannot be verified headlessly, so the
  manual checks are `tools/test-resize.ps1` and `TASKMAN_FPS_PROBE=1`. Deliberately not
  done: the chat's dialog-window sizing note (settings/properties windows larger than a
  small viewport) — it changes visible layout and needs the user's eyes; the select-columns
  clamp was the safe part.
