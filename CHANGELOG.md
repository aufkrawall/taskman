# Changelog

## Unreleased

### Added

- **Advanced autoruns view, jump to entry (Windows):** Added **Jump to entry…** (`Ctrl+J`, toolbar button, and row context menu, matching Sysinternals Autoruns) to jump straight to where an autorun is registered — opening Registry Editor (`regedit.exe -m`) directly at the exact registry key (including `AutorunsDisabled` keys when disabled and expanded `Wow6432Node` / `AppModel` paths), revealing Startup-folder shortcuts and PowerShell profiles in Explorer, or opening Task Scheduler (`taskschd.msc`) for scheduled tasks.
- **Advanced autoruns view, delete entries (Windows):** Entries in the advanced Startup view can now be permanently deleted — not only disabled — via the toolbar **Delete** button, the row context menu, or the `Delete` key (matching Sysinternals Autoruns). Covers registry Run keys, Startup-folder shortcuts, services/drivers (`DeleteService`), scheduled tasks (`ITaskFolder::DeleteTask`), registry autorun values/subkeys (shell extensions, BHOs, codecs, Office add-ins, Active Setup, Winlogon, etc.), IFEO keys, service failure commands, PowerShell profiles, list values (`AppInit_DLLs`, `BootExecute`, etc.), and `PendingFileRenameOperations`, removing both active and `AutorunsDisabled` copies. Always asks for confirmation (with Cancel focused by default) and keeps required Windows/TaskMan entries, KnownDLLs, Store app tasks, and Winsock providers protected. Machine-wide deletions go through the Windows core service (broker protocol bumped to v21).
- **Live kernel memory dumps & options (Windows):** Right-clicking the `System` process (PID 4) in Details or Processes now offers **Create live kernel memory dump file…** (`NtSystemDebugControl` / `SysDbgGetLiveKernelDump`, requiring administrator privileges), with live bytes-written progress and cooperative cancellation. Settings → Advanced adds the four Windows 11 Task Manager **Live kernel memory dump options**: *Abort if memory is insufficient* (default on), *Capture Hypervisor pages*, *Include non-essential pages* (enabled with Hypervisor pages), and *Capture User pages*.
- **Advanced autoruns view, pending boot file deletions/renames (Windows):** `Boot Execute` now also lists and switches `PendingFileRenameOperations` and `PendingFileRenameOperations2` entries under `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager` (queued via `MoveFileExW(..., MOVEFILE_DELAY_UNTIL_REBOOT)`), showing pending next-boot deletions, renames, and replacements and letting you disable or restore them in order (with confirmation, via the core service when installed).
- **Influences tab, long lists (Windows):** "… and x more" under a finding is now a button that opens the remaining entries; "Show less" closes them again. Both work from the keyboard.
- **Influences tab, more checks (Windows):** Process Properties → Influences now also finds programs that hold a handle with access to the process's memory (how external cheats and memory editors work without a DLL), code of system DLLs that was changed in memory and where it leads, Vulkan layers, environment variables that load code (`COR_PROFILER`, `DOTNET_STARTUP_HOOKS` and others), images that are mapped but missing from the module list, modules whose memory was replaced, and IFEO entries limited to one path (`UseFilter`).
- **Anti-cheat detections in the Influences tab (Windows, Phase 2):** Five new detection sections surface influences that inject no DLL and were previously invisible. **Debugger** checks all available attachment signals — `CheckRemoteDebuggerPresent`, `NtQueryInformationProcess(ProcessDebugPort/ProcessDebugObjectHandle/ProcessDebugFlags)`, PEB `BeingDebugged`/`NtGlobalFlag` read from the target's address space, and hardware breakpoints (DR0–DR3) on every thread via `GetThreadContext`. **Overlay Windows** enumerates top-level windows with `WS_EX_TOPMOST` + (`WS_EX_LAYERED` | `WS_EX_TRANSPARENT`) whose rectangle overlaps the target's windows, reporting the owning process — catches Discord/Steam/OBS overlays and external ESP cheat overlays that inject zero DLLs. **Thread Start Validation** flags any thread whose `Win32StartAddress` lies outside every loaded module (manual-map/shellcode signal). **Unbacked Memory** walks the target's VA space with `VirtualQueryEx` and reports `MEM_PRIVATE`/`MEM_MAPPED` regions with `PAGE_EXECUTE*` protection not backed by any loaded module, including MZ/PE header detection (reflective injection/manual mapping). **Registry checks** add AppCertDlls (DLLs loading into every process), SilentProcessExit (`MonitorProcess`, `LocalDumpFolder`, `ReportingMode`, `DumpType`), and AppCompatFlags Layers shim flags (HKLM + HKCU) to the existing registry section. All detections handle access-denied honestly: a protected process shows "unavailable" with the reason, never a false "clean".
- **Mica title bar (Windows 11):** The title bar can now show the Windows 11 Mica material instead of a solid color, like the native Task Manager. A new "Mica title bar" toggle in Settings → Design controls it (default on). Requires Windows 11 22621+, the user's "Transparency effects" setting enabled, and the `egui-clearcpu` `0.38.1-clearcpu.15` fork, which adds DirectComposition per-pixel-alpha presentation to the CPU renderer. On older Windows, with transparency effects off, or when the transparent surface cannot be created, the title bar keeps its solid theme color. The toggle applies live.
- **Accent color (Windows system & custom):** Highlights, focus rings, selection tints, and the usage heat-map cells in Processes, Users, and App History now follow the Windows system accent color by default — matching Windows 11 Task Manager — and update live when changed in Windows Settings. Settings → Design also offers a Custom accent color picker (defaulting to the built-in blue `#0078D4`, with a one-click reset).
- **Configurable Mica areas (Windows 11):** Three toggles in Settings → Design extend the Mica material below the title bar: "Mica sidebar" (the left navigation, default on), "Mica page header (command bar)" (default on), and "Mica content area" (tables and performance page background, default off), all independent of "Mica title bar" (default on). Every opaque panel covers the material and every transparent one reveals it, so the areas combine freely.
- **Advanced autoruns view (Phases 1–3):** The Startup tab can now switch to an advanced view that scans all major autostart extensibility points, not just the Run keys: Winlogon (Userinit, Shell, Notify, GinaDLL), IFEO (including Debugger hijacks), AppInit DLLs, KnownDLLs, LSA packages, network providers, print monitors/providers, Explorer shell extensions (ShellExecuteHooks, ShellServiceObjects, BHOs, icon overlays, context-menu/drag-drop/copy-hook/property-sheet/column handlers), Scheduled Tasks (XML definitions under System32\Tasks), Services, Drivers, Codecs (Drivers32), and Winsock LSPs (Protocol/Namespace catalogs). Entries are grouped by category with collapsible headers, show Authenticode signature status (color-coded), and can be filtered to hide Microsoft-signed or Windows-directory entries. Toggle via the "Advanced" button in the Startup tab toolbar.
- **External influence detection (Windows):** Process Properties now classifies every loaded module by provenance — System (Microsoft-signed under %SystemRoot%), Application (in the exe's directory tree), Shared runtime (Common Files, WinSxS, driver store), or External/injected. Externally-injected modules are highlighted in purple at the top of the Modules tab (toggleable) with an Origin column explaining why each was flagged (external directory, unsigned, no origin threads, AppInit DLL, suspicious path). A new **Influences** tab consolidates all external factors: injected modules, IFEO registry entries (Debugger, VerifierDlls, GlobalFlag, MitigationOptions), AppInit DLLs, parent process info, and mitigation policies.
- **P-core/E-core execution preference on hybrid CPUs:** The process context menus (Processes and Details) gain a **Processor cores** submenu on hybrid CPUs (Intel 12th gen and newer, AMD Zen 4 and newer) with *Both (default)*, *Performance cores only* and *Efficiency cores only*. The choice uses the Windows CPU Sets API — soft scheduler hints that cooperate with Thread Director — and can be saved per program like priority and affinity. The submenu stays hidden on uniform CPUs.
- **Force-all-cores core type (Windows, hybrid CPUs):** The Processor cores submenu gains a fourth option, *Force all cores*, which pins the process to every P+E core via CPU sets, restores the full system affinity mask, and opts the process out of Windows 11 EcoQoS power throttling. CPU sets alone do not stop Thread Director from relegating minimized or occluded processes to the E-cores — the EcoQoS opt-out is what prevents that. The choice can be saved per program like the other core types; the Windows core-service broker protocol is bumped to v18 for the new preference value.
- **Per-pagefile usage on the Memory page:** `Performance → Memory` now lists each pagefile with its path, actual used/total bytes, percentage used, and a progress bar. Windows reads the kernel's own pagefile table (`NtQuerySystemInformation(SystemPageFileInformation)`), Linux parses `/proc/swaps`. This is the physical backing store's real usage, not the commit charge. Platforms that cannot enumerate pagefiles show "—".
- **Child process priority policy:** The process priority menu can now make future child processes inherit the parent's overridden priority, reset them to Normal, or assign a specific priority class. A child's own saved or manually selected priority still takes precedence.
- **Child process core-type policy:** The Processor cores menu gains a **Child core type** submenu that applies a core-type rule to future child processes: inherit the parent's effective core type, reset children to *Both*, or force a specific core type (including *Force all cores*). A child's own saved or manually selected core type still takes precedence, and the policy applies to direct children only.
- **Sidebar section gap:** A subtle divider now separates the core tabs from the advanced Services and Drivers sections in the left navigation.
- **Advanced autoruns view, redesign:** The advanced Startup view has a category strip (Everything + 17 categories with counts), filter chips, a table in the style of the other pages (icon, entry, status, description, publisher, signature, image path, location) and a detail card for the selected entry. Unsigned entries are marked; everything else stays neutral. Rows are grouped by category or location under collapsible headings, and clicking a column header switches to flat sorted rows. The shown rows can be copied as CSV. The page works from the keyboard: Tab reaches the strip, the filters and the table, arrows choose categories and rows and fold groups, and Enter or the Menu key opens an entry's menu.
- **Advanced autoruns view, every entry can be switched (Windows):** Each entry has a checkbox like in Sysinternals Autoruns (Space on the keyboard; also in the header and the context menu). Services, drivers, scheduled tasks, shell extensions, codecs, print monitors, image options, Winlogon, LSA, network and boot entries can now be switched off and on, not only logon entries. Values, keys and services that are off are stored the way Sysinternals Autoruns stores them, so either program can undo the other's changes, and entries it has disabled are now listed as disabled. Administrator rights are not needed where the TaskMan service is installed. Entries whose loss can stop devices, the network or the sign-in ask first; the few that Windows cannot start without cannot be switched off. KnownDLLs, Winsock protocol providers, group-policy scripts and WMI event consumers stay read-only.
- **Advanced autoruns view, more start locations (Windows):** New are the startup tasks of Store apps (also in the basic view), RunOnce, the policy Run keys, Active Setup, per-user `Load`/`Run`/`Shell` values, logon scripts, the screen saver, Command Processor AutoRun, group-policy scripts, PowerShell profiles, credential providers, Group Policy extensions, BootExecute and its siblings, AppCertDlls, SilentProcessExit and crash debuggers, service failure commands, time providers, netsh helpers, print processors, further LSA and security packages, per-user and 32-bit shell extensions, protocol handlers, per-user COM classes that replace one of the system, media and image codecs, Office add-ins and WMI event consumers. Services inside `svchost.exe` show their own DLL.
- **Advanced autoruns view is the default (Windows):** The first start shows the advanced Startup view. After that the page opens in the view that was used last, basic or advanced; existing settings are kept.
- **Advanced autoruns view, faster start:** Entries appear in a fraction of a second instead of after every signature was verified (measured: 0.2 s instead of 4.8 s). Signatures, descriptions and publishers follow while the page shows "Checking…", and are verified on several threads (1.4 s in total on the same PC).

### Changed

- **Advanced autoruns view, category spacing:** On the "Everything" view, a blank one-row gap now separates adjacent categories so groups read more cleanly; keyboard navigation skips the gaps automatically.
- **Windows 11 Fluent search bar & taller title bar:** Raised the integrated title bar height to 48 px (matching Windows 11 Task Manager), reskinned the search bar to a 4 px rounded Fluent field with a translucent Mica fill and 2 px accent focus underline, and enabled dragging the window by press-dragging the search bar (staying on the default arrow cursor until the field is clicked to focus, and deferring focus until release so dragging never flashes the accent underline while keeping clicks to focus and text selection inside a focused query).
- **Informational toast lifetime:** Routine confirmation and info toasts (such as "Copied", "Started …", "History cleared", or completed actions) now fade out automatically after 4 seconds instead of 30 seconds; warnings and errors still stay visible for 30 seconds.
- **Influences tab, examination on request (Windows):** The checks that open the process or other programs for memory, modules, threads or handles now run once per click on "Examine process" instead of every few seconds, because anti-cheat software can take them for a cheat. Registry entries and overlay windows are still checked automatically. Checks that have not run are listed as such and do not count as clean.
- **Influences tab, new layout (Windows):** The tab opens with a verdict and sorts what it found by how much it says: strong signs, worth a look, usually harmless. Every finding explains what it means and offers the next step (show the module, open the file location, show the other process). Checks without a finding and checks that could not run are listed separately, known overlays are named, and the whole report can be copied. Raw mitigation values are gone from this tab; the Security tab shows them in words.

### Fixed

- **Disk page:** The details below the graphs no longer jump when a disk goes idle. **Average response time** stays in place and shows "—" while there is nothing to measure.
- **Advanced autoruns view, Microsoft/Windows entries leaking past filters (Windows):** Enabling "Hide Microsoft" and "Hide Windows" previously left ~125+ built-in Windows/Microsoft entries visible due to missing path/signature resolution and non-autorun noise: (1) unquoted scheduled-task commands with spaces (Windows Defender `MpCmdRun.exe`, Office `OfficeC2RClient.exe`) truncated at existing directory prefixes instead of resolving to the `.exe`; (2) `scan_services` treated ~65 non-service registry keys without a `Type` value (`.NET CLR Data`, `Winsock`, `WSearchIdxPi`) and `Fs_Rec` recognizer drivers as Win32 services; (3) `scan_ifeo` listed 40+ Windows/Office Exploit Protection `MitigationOptions` and bare `UseFilter` flags that are not autoruns; (4) Store/packaged startup apps (`Microsoft.GamingApp`, `Microsoft.Windows.Photos`, `Microsoft.WindowsTerminal`, `Microsoft.YourPhone`, `MicrosoftWindows.CrossDevice`, and third-party Store apps) now resolve their executable via `AppModel\Repository\Packages` + `AppxManifest.xml` (and verify `AppxSignature.p7x` when the inner `.exe` has no embedded signature); (5) COM scheduled tasks hosted via `AppID\LocalService` (e.g. `StartComponentCleanup` / `TrustedInstaller`) now resolve through their service binary; (6) drivers registered without an `ImagePath` (`exfat`, `ReFS`, `ReFSv1`) resolve to `System32\drivers\<name>.sys`; (7) 32-bit codecs resolve `SysWOW64\` and `PendingFileRenameOperations` strips leading `smss.exe` `*1` flags before `\??\`.
- **Mica backdrop stuck in wrong light/dark theme after switching themes (Windows 11):** Switching Dark → Light → Dark while Mica was active could leave Mica areas (title bar, sidebar, header) compositing the previous light Mica backdrop behind dark-mode text until minimizing and restoring the window. `window_chrome::apply` now bounces `DWMWA_SYSTEMBACKDROP_TYPE` through `DWMSBT_NONE` back to `DWMSBT_MAINWINDOW` and invalidates the client area whenever dark/light polarity flips while Mica is active, and Windows builds disable egui's duplicate `sync_window_theme` hook so `winit` no longer races `window_chrome::apply` with `SetWindowTheme` and undocumented `WCA_USEDARKMODECOLORS`.
- **Intermittent core-service timeouts under high CPU load (Windows):** Per-process network/disk counters and elevated process details could briefly drop to "—" under heavy CPU load. Every pipe call from the unelevated GUI previously ran four synchronous SCM RPCs to `services.exe` to verify the service PID (which stalled past the 250 ms telemetry deadline under load), and both the telemetry pipe worker and the service accept thread ran at normal priority. Pipe server verification now uses the handle-free `SystemProcessIdInformation` kernel query first (falling back to SCM only when needed), the telemetry deadline is raised to 750 ms, and the telemetry client, broker accept, and taskbar UIA worker threads now run at elevated thread priority like the rest of the sampling pipeline.
- **Scrollbar drag getting stuck over the title bar (Windows):** Dragging a scrollbar (or another client control) up over the Close, Maximize, or Minimize buttons in the integrated title bar and releasing the left mouse button there used to swallow `WM_LBUTTONUP`, leaving mouse capture and scrolling stuck. `WM_LBUTTONUP` is now only swallowed when the press itself started on a caption button.
- **Influences tab, small buttons (Windows):** The buttons under a finding are a few pixels taller, so letters such as "p" no longer touch their lower edge.
- **Influences tab, incomplete despite the core service (Windows):** The checks for memory access by other programs, code outside of modules, debuggers, hardware breakpoints, changed system DLLs and environment variables now use the core service where TaskMan's own rights are not enough, so services and elevated programs are covered too. The hint about administrator rights only appears without the service. Protected processes still cannot be looked into.
- **Mica with the D3D12 renderer (Windows 11):** The Mica areas stayed solid when Direct3D 12 was selected, because its frames had no transparency. They now show the material as with the CPU renderer.
- **Influences tab, collapsed while loading (Windows):** The tab opens at its full size again and lists the checks that are running, instead of a single line. The first results also arrive sooner, because signatures are verified in parallel.
- **Influences tab claimed "nothing found" without looking (Windows):** When Windows refused the module list, debugger queries, debug registers, thread start addresses or registry values, the tab could still report no findings. These checks now appear as not fully checked, with the reason.
- **Influences tab, unreadable values (Windows):** Thread start addresses, memory ranges and SilentProcessExit values showed the text `{:#x}` or the wrong number.
- **Influences tab, false alarms (Windows):** Generated code of .NET, Java and browsers, .NET native images, Microsoft framework packages, DLLs in sibling folders of `bin\x64` or `Binaries\Win64`, and the Visual C++ runtime in System32 are no longer shown as suspicious. An unconfirmed signature is no longer called "unsigned".
- **Influences tab, missed findings (Windows):** An unsigned DLL next to a program in System32 is no longer taken for the program's own, `MitigationOptions` stored as binary and `GlobalFlag` stored as text are read, debugger traces are found in 32-bit processes, and AppInit DLLs are shown as without effect while Secure Boot is on.
- **Influences tab, handle leak (Windows):** Every refresh for a process under a debugger left one handle open.
- **Advanced autoruns view, scheduled tasks missing (Windows):** Without administrator rights the Tasks category was empty, because the folder with the task files cannot be read. The tasks now come from the Task Scheduler itself.
- **Startup entries for all users (Windows):** Enabling or disabling a startup entry that applies to every user failed without administrator rights. It now goes through the TaskMan service.
- **Thick window frame and doubled caption buttons with Mica active (Windows 11):** With Mica on, a band as wide as the resize border surrounded the window, and attempts to remove it brought back a second set of Minimize/Maximize/Close buttons behind the app's own. Both are gone: the visible frame ends at the window content again, with rounded corners, shadow and a thin border. Windows only treats the resize border as invisible when the non-client paint message reaches it unmodified, so the app no longer swallows or clips it. The native buttons are kept away by dropping the system-menu window style while Mica is on; the system menu (Alt+Space, right-click on the title bar, Shift+right-click on the taskbar button) is shown by the app instead. Without Mica the clear color is now fully opaque, which removes a partial transparency.
- **Influences tab, audit findings (Windows):** The Influences tab no longer shows "No externally loaded modules detected" when the module list cannot be read (e.g. access denied on anti-cheat-protected processes) — it shows an honest "unavailable" message with the error reason instead. Proxy DLL sideloading is now detected: a non-Microsoft-signed DLL in the game directory whose name shadows a known system DLL (d3d11.dll, dxgi.dll, version.dll, dinput8.dll, winmm.dll, opengl32.dll, …) is flagged as external (ReShade, Special K, ENB). Unsigned DLLs in shared runtime paths (Common Files, WinSxS, driver store) no longer bypass detection. Signed third-party DLLs under %SystemRoot% now show a "Non-Microsoft DLL in system directory" reason instead of a blank badge. IFEO VerifierDlls are cross-referenced against loaded modules. AppInit_DLLs path matching now normalizes 8.3 short paths via GetLongPathNameW and resolves bare DLL names against System32. The NoOriginThreads reason is computed from the same thread evidence as the Modules page. The tab layout no longer collapses to a single spinner line while data is loading — all section headers stay visible with loading placeholders.
- **Mica title bar, caption button ghosting:** With Mica active, the caption buttons left smeared trails after the window was moved. The native window wrapper did not forward the app's transparent clear color to the renderer, so every frame was cleared with an opaque dark gray over the transparent title bar strip. The clear color is now forwarded, and the DWM backdrop shows through cleanly.
- **Mica title bar, ghost native caption buttons:** With Mica active, light ghost boxes could show behind the transparent title bar strip at the Minimize/Maximize/Close buttons: the window advertised native caption buttons to Windows and let it paint the non-client area, so DWM drew its own button chrome behind the egui-painted buttons. Non-client painting is now suppressed, and Minimize/Close no longer advertise native caption hit-test codes — Maximize keeps its own because the Windows 11 Snap Layouts flyout needs it. All three buttons stay clickable and hoverable as before.
- **Phantom pagefile on systems without one:** The Memory page could show an empty pagefile entry on machines with no pagefile configured. Windows reports success with zero bytes written in that case; the parser now respects the reported length instead of reading the zeroed buffer as one record.
- **Child process rules skipped when the path arrives late:** A child process whose executable path was not yet known when it first appeared could have a parent's child-priority policy applied permanently, hiding the child's own saved rules. Rule application now waits until the path is known, and a recycled parent PID no longer matches a child that started before it.
- **Core-type reset left affinity restricted:** Switching a process back to "Both" core types cleared the CPU-set hints but did not restore a previously applied affinity mask. The full system affinity mask is now restored as well, and the process handle is opened with the access rights both mechanisms need.
- **Mica backdrop applied to non-transparent surfaces:** The DWM Mica backdrop attribute was set even when the presentation path fell back to a non-transparent surface that cannot composite it. The backdrop request is now gated on the surface actually supporting per-pixel alpha.
- **Core-type radio checkmark stale while paused:** The Processor cores submenu's radio button did not update while the update speed was paused, because query results were only drained on snapshot ticks. Results are now drained on every repaint.
- **Signature cache grew without bound:** The Authenticode signature verification cache had no size limit; long-running sessions accumulated entries for every file ever seen. It is now capped at 4096 entries with simple eviction.
- **Advanced autoruns view, code review findings:** Fixed a syntax error in the Scheduled Tasks location formatting, a duplicate `ColPath` i18n key, and a missing `Default` derive on `AutorunCategory`. The Winsock catalog parser now uses the correct `PackedCatalogItem` byte offsets (ANSI `LibraryPath` at offset 0, `WSAPROTOCOL_INFOW` at offset 260 with `szProtocol` at struct offset 116) and scans both 32-bit and 64-bit catalogs. The Scheduled Tasks scanner now finds tasks (files have no `.xml` extension and are UTF-16LE with BOM, not UTF-8). CLSIDs are normalized to `{...}` form before registry lookup, and shellex subkeys read the CLSID from the (Default) value when the subkey name is a friendly name. Services and IFEO enumeration caps raised to 2048 and 1024. KnownDLLs false positives fixed (bare DLL names resolve into System32; `DllDirectory` values skipped). Network provider keys now read from `Services\<provider>\NetworkProvider`. Service `\SystemRoot\` image paths resolve correctly. UI: text columns clip instead of overflowing, tooltips build lazily on hover, and the Windows-directory filter no longer matches `C:\WindowsApps`.
- **Modules page freeze (Windows):** Process Properties → Modules no longer freezes the GUI. Verifying the Authenticode signatures of the 150–300 loaded DLLs ran on the UI thread on every frame; it now runs on the background refresh thread when the module list completes, and the page only reads the cached results. A module whose verification is still pending shows "—" rather than a guessed status.
- **External-influence false positives (Windows):** Microsoft DLLs under %SystemRoot% are no longer flagged as external/injected when the path case differs — %SystemRoot% is commonly `C:\WINDOWS` while module paths read `C:\Windows\System32\...`; path prefix checks now compare case-insensitively, component by component. The "no origin threads" reason is also no longer raised when thread start addresses are only partially readable, because an unreadable start address might lie inside the module.
- **AppInit DLL detection (Windows):** AppInit_DLLs is read as the REG_SZ value it actually is (comma/whitespace-separated paths) instead of as REG_MULTI_SZ, honors the LoadAppInit_DLLs gate (DLLs load only when it is 1), and checks the 32-bit WOW6432Node registry view as well. Before, the AppInit DLL influence reason could never fire.
- **IFEO entries (Windows):** MitigationOptions is read as the REG_QWORD bitmask it is (displayed in hex, like GlobalFlag) instead of as text, subkeys with none of the tracked values are no longer listed as entries, and executable names containing path separators are rejected so they cannot escape the IFEO registry key.
- **Injected-module highlighting:** The purple row tint for externally-injected modules is now translucent, so the selection and hover highlight stay visible on those rows.
- **Modules page freeze, round 2 (Windows):** The signature-cache mutex was still held across the entire verification loop on the background refresh thread, so the UI thread blocked on its cache reads every frame until all 150–300 WinVerifyTrust calls finished. The fresh status map is now built without holding the lock and swapped in under the lock in a single step.
- **Autoruns Windows-directory filter, round 2:** The %SystemRoot% prefix check still lacked the trailing backslash, so entries under `C:\WindowsApps` were hidden as if they lived under `C:\Windows`. Both the %SystemRoot% and the fallback prefix now end in a backslash, and the advanced view's column clip rectangles are clamped so a very narrow window cannot produce inverted clip rects.
- **Advanced autoruns view, re-review findings:** The Winsock namespace catalog (`NameSpace_Catalog5`) is now read the way Windows actually stores it — `LibraryPath`, `DisplayString` and `Enabled` values on each numbered subkey — instead of searching for a `PackedCatalogItem` blob that only the protocol catalog carries, so namespace providers appear again. KnownDLLs outside System32 are flagged reliably (the prefix check now includes the trailing backslash, so a `System32Evil` directory no longer counts as inside), Explorer shellex entries no longer share one ID when two subkeys reference the same CLSID, and IFEO `MitigationOptions` is read as the REG_QWORD bitmask it is, displayed in hex. Also fixed a compile-breaking comment delimiter, doubled-backslash expectations in the Winsock and UNC unit tests, a locale-dependent scheduled-task author test, the `AutorunsDescIfeoDebugger` key typo, and added defensive buffer-length clamps to the pagefile and CPU-set readers.

### Security

- **Advanced autoruns view, UNC/SMB probe guard:** Every `Path::exists()` call in the autoruns scanner is now guarded by `authenticode::is_local_path()`, so a UNC path (`\\attacker\share\evil.dll`) in any registry value can no longer trigger an outbound SMB connection. A regression test confirms UNC paths never reach the filesystem.

## 0.1.49 - 2026-12-29

### Improved

- **Smoother motion with the CPU renderer, Windows (`egui-clearcpu` `0.38.1-clearcpu.14`):** Scrolling, dragging and animations draw exactly one frame per refresh of the monitor the window is on. Before, they could stutter, mostly on fast displays, and animations could keep a CPU core busy.
- **Mouse wheel:** Scrolling glides evenly while the wheel turns instead of jumping ahead with every notch, and looks the same at every refresh rate.
- **CPU renderer, large windows:** Up to four threads paint a frame in which much has changed, for example a scrolled list. In a window that fills a 4K display, painting takes about half as long.

### Fixed

- **CPU renderer, tearing on Windows:** Scrolling no longer shows parts of the old and the new picture together, in windows of every size and also right after a window was hidden or covered. A window that fills a 4K display takes about 65 MB more memory for this.

## 0.1.48 - 2026-12-27

### Added

- **Disk temperature, identity, and NVMe S.M.A.R.T. health on Windows:** `Performance → Disk` now queries drives without kernel drivers or administrator privileges (`IOCTL_STORAGE_QUERY_PROPERTY`, `dwDesiredAccess = 0` with `GENERIC_READ` fallback) only while the Performance page is visible (`TelemetryDemand::DISK_HEALTH`). Shows disk temperature on the sidebar card and detail view, preserves drive model names even when temperature/health are unavailable, displays essential health/power-on hours/total writes above the fold, and provides a keyboard-accessible expandable section with drive details (including serial number) and all 15 NVMe SMART/Health log attributes.

### Improved

- **Memory safety:** The parts of the app, service, setup and Linux backend that bypass Rust's memory checks are down by almost two thirds. Calls to Windows and Linux now go through a small reviewed layer that checks its inputs, and every remaining exception states why it is sound, which the build enforces.

### Changed

- **Row spacing:** All list pages are now compact by default, and **App history**, **Startup**, **Users**, **Services** and **Drivers** have the **Row spacing** option in their "…" menu too. On **Processes**, choose **Normal** again if you prefer it: that was the old default, so the setting is not carried over.
- **Details:** The page now opens as a process tree. If you have sorted it by a column before, it keeps that order. The tree is in the "…" menu, or click the **Name** column until its arrow disappears.

### Fixed

- **Resizable dialogs:** The resize grip in the lower right corner no longer lies on top of the button there. Dialogs still resize at every edge and corner.
- **Graphs:** A line at the very top or bottom, for example at 100 %, is as thick as everywhere else. Its outer half was cut off before.
- **Data read from Windows and Linux:** Process, CPU, token, version and tracing data is read with checked sizes and alignment. In several places an unusual answer could have led to reading past it, among them setup's check of who started it, CPU topology and file version details. Copying a program's icon and closing the app during a second launch could also touch objects that were already in use or closed.
- **CPU renderer, Windows (`egui-clearcpu` `0.38.1-clearcpu.10`):** Painting waits until Windows has finished presenting the previous frame, so a queued present can no longer show parts of the next one.

### Security

- **System DLLs:** The title bar, taskbar monitor and tray menu theme load their Windows DLLs from the system folder only.
- **D-Bus library (Linux):** Another program could cut TaskMan off from D-Bus, and so from screen readers, with a single unusual message (RUSTSEC-2026-0724). TaskMan's own connections use `zbus` 6.9.0 with the fix. The screen-reader bridge still needs version 5.19.0, which has no fixed release, so TaskMan includes a copy with the fix added.
- **Linux service, approval through polkit:** Starting, stopping or restarting a systemd service, and changing processes that are not your own, now needs polkit's approval, usually your administrator password once every few minutes. Before, any program running as an authorized user could do this through the core service without being asked, including starting services that open a root shell. Your own processes work as before. The packages now depend on `polkit`.
- **Linux process dumps:** Where the kernel keeps your programs from reading each other's memory (`kernel.yama.ptrace_scope`), a dump through the service asks for your password. The service also refuses dumps that do not fit on the disk and ends one that takes longer than two minutes.
- **Windows service, data folder:** The service only trusts `%ProgramData%\TaskMan` if an administrator created it. Before, a user who created that folder ahead of the first installation could later authorize another account. Setup moves such a folder out of the way.
- **Windows service, callers:** The service checks the account behind each connection, refuses sandboxed programs, and lets standard users change only their own processes and session. Administrators see no difference. A program that stops talking in the middle of a request no longer blocks the service.
- **Task Manager replacement:** Only the installed program can replace the Windows Task Manager. A portable copy could be exchanged by any program, and would then have run for every user.
- **Setup shortcuts:** Setup creates and removes shortcuts with the rights of the desktop user instead of its own administrator rights.
- **DLL search:** The app and the service load the Windows DLLs they are linked to from the system folder only, never from their own folder.

## 0.1.47 - 2026-12-25

### Improved

- **Faster CPU rendering, text layout, and GPU startup (`egui-clearcpu` `0.38.1-clearcpu.7`):** scrolling, live updates, resizing, and tab switches repaint significantly faster on the CPU renderer (up to 5× faster scrolling on Details and 2–2.8× faster scrolling/updates on Processes in release benchmarks) thanks to min-waste dirty-region coalescing, dedicated fast paths for lines, icons, and rounded/stroked rectangles, leading-opaque clear elision, 4-pixel SWAR blending, and hoisted/achromatic text blitting. Text layout cache hits and glyph rasterization also allocate far less (lowering idle allocations by 33–64% across pages), AccessKit checks skip locking while disabled, and Direct3D 12/Vulkan shader compilation parallelizes `egui.wgsl` with the LCD pipeline while deferring `clear.wgsl`.
- **Details, Processes, Performance, and secondary pages use less CPU and memory churn:** Details now formats cells lazily for visible rows and columns (cutting tick CPU time by roughly 2.7× and tick allocations by ~90% on a 300-process table), Performance caches card data and lays out ellipsized labels in one pass, and Users, App History, Startup, Services, and Drivers cache their filtered/sorted row models between refreshes. Table heat bands also batch fills, separators, and text in separate passes, and table/Performance AccessKit calls skip work when no screen reader is active.
- **Lower Windows and Linux sampling overhead:** Windows caches executable version strings per process generation behind a read-write lock and buckets per-process GPU engine/memory records in one pass instead of rescanning every record per process. Linux replaces `sysinfo`'s multi-file process refresh and pre-refresh `/proc/<pid>/stat` bracket with a single-pass `/proc` walk that reads `/proc/<pid>/stat` once per process, caches UID and executable metadata per generation (refreshing on `execve` `comm` changes and staggered UID TTLs to reflect privilege drops), skips `readlink("/proc/<pid>/exe")` on kernel threads and non-dumpable processes, and drops PIDs that exit or recycle mid-read.

### Changed

- **Font smoothing:** the default is **Sharp** again, matching the thinner look used before 0.1.46 while keeping the even quarter-pixel spacing and native blend improvements. **Standard** remains available in Settings.

### Fixed

- **Driver signature verification:** catalog-signed Windows 10/11 drivers that only store SHA-256 hashes (or appear in multiple catalogs) are now verified properly instead of being flagged as **Unsigned** or **Unknown**.
- **Integrated title bar hover:** hovering over an overlapping foreground window no longer highlights caption buttons behind it, and hovering the top resize strip on a restored window no longer lights up caption buttons while the resize cursor is active.
- **Drivers tab controls, contrast, and accessibility:** **Start** now uses the shared service-control queue (consistent completion toasts and concurrency gating alongside **Stop** and **Restart**), status and signature colors stay readable in Light theme (with **Unsigned** in red rather than blue heat-cell tint), the context menu labels path copying as **Copy path**, and rows expose AccessKit metadata.
- **Font file validation and Linux NVML:** unparseable font candidates are no longer leaked before validation, and non-NVIDIA Linux hosts no longer spawn the background NVML loader thread.
- **CPU renderer damage history, additive blending, and Linux/Details cache correctness (`egui-clearcpu` `0.38.1-clearcpu.7`):** fixes dropped oldest-frame damage deltas on `MAX_BUFFER_AGE` swapchain buffers, preserves additive premultiplied blending (`a == 0` with non-zero RGB), caps pairwise dirty-rect merging against cubic blowup, synchronizes AccessKit atomic mirrors under the context write lock, refreshes Linux cached process metadata across `execve()` and `setuid()` privilege drops, avoids emitting mixed-generation rows when a PID recycles mid-read, and keys Details formatted-cell cache reuse on exact `Arc<Snapshot>` identity.
- **UI framework reliability, macOS CPU presentation, and input/focus edge cases (`egui-clearcpu` `0.38.1-clearcpu.8`):** updates `egui-clearcpu` to `0.38.1-clearcpu.8`, fixing all-black macOS CPU-renderer frames (presenting the exact painted `softbuffer` buffer), stale damage after failed CPU presents, dropped additive uniform fills, text curve-cache eviction across mixed upright/italic spans, Frame 1 paint-error reveal/retry handling, desktop mouse-drag tracking and pointer-frame pacing, nested modal Tab/Shift+Tab focus clamping, AccessKit reparenting without orphaning, WGPU texture-snapshot sync across early returns, and unnecessary font-atlas rebuilds on RGB/BGR or blend-only text option changes.

## 0.1.46 - 2026-12-25

### Improved

- **Text looks like in newer Windows apps:** letters are now spaced evenly. Before, each one was moved to a whole pixel, so gaps were up to a pixel too wide or too narrow. With the font smoothing **Standard**, strokes also have the weight they have in newer Windows apps, with ClearType and with grayscale smoothing, at every scaling. Older parts of Windows, such as the process list of its Task Manager, draw thinner text; **Sharp** comes closer to that.
- **Text on Linux:** letters are spaced evenly there too, and the weight now matches programs that draw with FreeType and cairo. Before, text was too heavy in the dark theme and too thin in the light theme.
- **Text with Direct3D 12 and Vulkan:** it now looks the same as with the CPU renderer on every background.
- **Menus, dialogs and tooltips appear at once:** they no longer fade in over 0.2 seconds. That also saves work: opening the settings took 412 ms of CPU time with the CPU renderer and now takes 7 ms.
- **Pages and sorting:** switching the page or clicking a column header is done after two frames instead of 0.2 seconds of repainting.
- **Open dialogs:** with the CPU renderer, the page behind an open dialog was redrawn on every frame, 11 ms each time in a large window. Now it is left alone until something changes.
- **First data after the start:** the first readings no longer wait for the graphics driver, which took a third of a second on one PC. In that test they arrive after 140 ms instead of 550 ms. On Linux with an NVIDIA card they no longer wait for the driver library either. Only the GPU card of the **Performance** page still waits.
- **Values that need two readings:** right after the start, after the window comes back from the tray and after switching to a page that needs more data, the next reading follows after 0.3 seconds instead of a full interval. CPU, disk and network show real numbers sooner.
- **Opening from the tray or the taskbar display (Direct3D 12):** after more than 10 seconds in the background, this took about a quarter of a second, because the program gives its graphics memory back there. Getting it again now takes about half as long and starts when the mouse button goes down, so the window follows the click almost at once. The program still uses as little memory in the background as before. The first start is about 0.1 seconds faster too.
- **Less background load on Windows:** a reading takes about a quarter less time, mostly because the network adapters are listed once instead of twice.
- **Less memory:** the Windows system fonts are no longer copied into the program's own memory, which saves about 4.5 MB.
- **CPU renderer on Windows:** resizing the window takes less work per step (about 1.5 ms less in a large window). In the background, the picture buffer is released after 10 seconds, which saves about 15 MB for a window of that size.
- **Greyed-out text:** disabled entries, for example in an open menu, are no longer redrawn while nothing changes.

### Changed

- **Font smoothing:** the default is now **Standard**, which matches the text of newer Windows apps. **Sharp**, the default until now, stays as the thinner option. Existing installations keep their setting, so choose **Standard** in the settings to get the new default.

### Fixed

- **ClearType tuner:** choosing a strong contrast in Windows' ClearType tuner no longer turns ClearType off in this program.
- **Newly connected drives:** a drive that has just been plugged in no longer shows 100 % active time in its first reading.

## 0.1.45 - 2026-12-23

### New

- **New name:** the program is now called **TRusty Task Man**: in the window title, tray, taskbar menu, setup, Start menu, Settings > Apps and the service's display name. Installing over an older version keeps all settings and replaces the old "Task Manager" shortcuts. The files (`taskman.exe`), folders, packages and the GitHub address keep their names.
- **About section:** the end of the settings shows the version, the copyright and the license, with a button for the full license text and one for the GitHub page.

### Improved

- **Name and version of the program files:** Windows now shows them for `taskman.exe`, the service and the setup, for example in the file properties. Before, there was only the file name.
- **Resizable columns on the I/O page:** the file list of Process Properties → I/O now has the same column headers as the other tables. Drag a separator to resize a column, double-click it to fit the content, or use **Ctrl+Left/Right** and **Ctrl+Enter** on a focused header. The widths are saved, and **Default widths** in Settings resets them too. Text that does not fit ends in "…".

### Fixed

- **Realtime priority:** choosing **Realtime** set **High** but reported success. The service now has the right to set it; without the service and without administrator rights, a message says that Windows refused. **Update the installed service** with the setup for this.
- **Efficiency mode in the static Linux build:** switching it on or off always failed with "Function not implemented".
- **Accounts ending in "$":** processes of managed service accounts, and of any account with such a name, were shown as SYSTEM and elevated.
- **Drivers as start page:** the setting was forgotten at the next start.
- **Services with special names:** services such as `MSSQL$SQLEXPRESS` could not be started, stopped or restarted while the TaskMan service was installed.
- **Network spikes per process:** after a missed reading, a process could show several times its real network speed for a moment.
- **Parent in Process Properties:** when the real parent had exited and Windows had reused its process ID, an unrelated process was named as the parent.
- **File tracking and other tracing tools:** background file tracking could keep the Windows kernel logger occupied, which locks out other tracing tools. Now only an open **I/O** page uses it, and only if there is no other way.
- **Autostart after uninstalling:** the setup now also removes the autostart entry of the installed program.
- **Incomplete driver list:** if the list keeps changing while it is read, the Drivers tab reports an error instead of leaving drivers out.
- **Dialogs in a small window:** where a dialog reached into the title bar, clicks went to the title bar. The dialog's close button dragged the window instead, or hit the program's own Close button.
- **Auto-hide taskbar:** the maximized window could keep a taskbar that hides itself from sliding out. It now leaves two pixels free at the taskbar's edge.
- **Drivers that share a file:** a running driver could be called "Not loaded in the kernel" when another one uses the same `.sys` file. Now all of them show the base address.
- **Driver signature checks stay offline:** opening the Drivers tab could make Windows look up certificates on the internet.
- **Updated driver files:** a driver replaced while the program was running kept its old signature, description and publisher until a restart.
- **Drivers tab:** the sort order is saved like in the other tables, the **Running** and **Stopped** filters are translated, and **Stop** no longer claims that an already stopped driver cannot be stopped.
- **Unplugged drives in the taskbar monitor:** a selected drive that is no longer connected stays in the **Drive** menu, so it can be deselected.
- **Language switch:** the startup types on the Services and Drivers pages change right away, even while updates are paused.
- **Column headers in Process Properties:** **Left** and **Right** move between the column headers of its tables again. Before, only the first column of Threads, Modules and Network could be sorted or resized from the keyboard.
- **Sort arrow:** in tables with a one-line header, the arrow of a sorted number column no longer covers the end of its label.
- **Blank window areas on the CPU renderer:** after the window had been revealed or restored (start, tray restore, Ctrl+Shift+Esc, taskbar click), regions of it — typically the title strip and the sidebar — could stay blank in the app's background colour, recovering only where the cursor happened to hover. A reveal cycle can cost the window its composed content (a cloak suspends composition, and a cloaked window still receives WM_PAINT, whose background erase paints the app's background colour into the lost regions), but the CPU renderer cannot see a cloak — `IsWindowVisible` stays true — so its presents stayed damage-only and never re-blitted what was lost; on an event-driven idle window nothing ever healed it. Releasing the presentation gate now invalidates the whole client area (without erasing), so the next frame repaints everything from the retained frame buffer, and an uncloak nobody here performed (virtual-desktop switch, shell) is watched for and answered the same way. The 64×64 tile-damage painter itself was cleared by a new headless gate (`app::damage_tests`): it drives the real app through scrolling, sorting, hover sweeps and page switches and asserts the incremental repaint is bit-identical to a full repaint after every frame, at 100 % and 150 % display scaling.
- **Driver base addresses:** the Drivers tab's **Base address** column stayed empty for every row, with or without an elevated window. Windows 11 24H2 and later zero the kernel image bases returned by `SystemModuleInformation` and `EnumDeviceDrivers` unless `SeDebugPrivilege` is actively enabled in the calling token — an administrator token merely holds it disabled, and the TaskMan service keeps it disabled while idle, so nothing ever saw the addresses. The enumeration now takes the scoped debug-privilege guard around its own read, and the default window additionally gets the mapped kernel module map from the installed TaskMan service (broker protocol v16, read-only, no target) and joins it onto the locally enumerated drivers: loaded drivers show their base address, unmapped ones keep "—". Whether addresses are real is derived from the map itself (a running kernel is never mapped at 0), so a withheld map reads as unknown instead of "not loaded": the page says so above the table, hovering a "—" names the reason, and an elevated window only skips the service round trip when its own read actually produced addresses. Pinned by the unit tests plus `kernel_driver_base_addresses_follow_the_service`, which skips on a machine without the service. **The installed service must be updated** (installer/repair, with the service option) for the default unelevated window: an older service fails the version handshake and the column then stays "—" with the hint shown.
- **Setup on PCs with UAC turned off:** installing failed with "Setup failed – launch Task Manager: no unelevated desktop token is available" and left nothing installed. With UAC disabled (`EnableLUA=0`) there is no unelevated token at all — the shell already runs as administrator — and setup treated that as fatal. The post-install launch now accepts a desktop token that the system never filtered (`TokenElevationTypeDefault`), while still refusing a UAC-consent/credential-elevated administrator token and a desktop-less deployment token.
- **Post-install launch no longer fails the install:** the optional "Launch Task Manager when setup completes" step runs after program files, the background service, the uninstaller registration and the shortcuts are done, so a launch that is refused or fails is now reported on that step (and in the setup log) instead of turning a complete installation into "Setup failed". The completion page keeps "Completed" and names the reason. Silent installs deployed by a system account (`/S` as LocalSystem, no interactive shell) used to exit with an error for the same reason and now simply skip the launch.

### Changed

- **egui fork in its own repository:** the modified egui that TaskMan draws with now lives in [egui-clearcpu](https://github.com/aufkrawall/egui-clearcpu) instead of `vendor/egui`. Its `FORK.md` lists every difference from upstream egui. Building TaskMan from source now downloads it from GitHub.
- **egui update:** the fork moved from egui 0.36.1 to upstream's state of 2026-12-17 (0.38.1 and newer). TaskMan keeps its look; egui's new rounder and taller controls are not adopted. Selectable text can now also be selected word by word or line by line, by double- or triple-clicking and dragging.
- **Dependencies updated:** all libraries are at their newest usable versions, among them wgpu 31 (the Direct3D 12 renderer), windows 0.101, sysinfo 0.40 and zbus 6 (Linux tray icon and "Open file location"). This also brings the fix for RUSTSEC-2026-0486 in `rustix` (Linux).
- **Unknown uptime:** if the system does not report its uptime, the Performance page now shows "—" instead of a zero.
- **Building from source:** needs Rust 1.95 or newer (was 1.88).
- **Release-bump CI:** metadata-only version-bump commits now carry GitHub's `[skip ci]` and are pushed only after the exact release tree passes the full local gate, avoiding a redundant workflow run on the new SHA. Normal code changes and pull requests still run CI.

### Security

- **Linux process dumps:** the root service could be tricked into writing the memory of a root program into the user's dump file, if the chosen process started that program (such as `su`) at the right moment. It now checks the owner again after stopping the process.

## 0.1.44 - 2026-12-21

### Fixed

- **Integrated title bar caption buttons:** Minimize, Maximize and Close now highlight as soon as the cursor reaches them instead of trailing it until the next unrelated repaint, and a window that comes back on screen (tray restore, taskbar widget, un-minimize) no longer shows a button highlighted that the cursor is nowhere near. The hover is resolved from the cursor's current position rather than from the last shell message, and a change wakes the UI, so a button never lights up late or stays lit after the cursor left it — including when the cursor leaves the window straight from a button, and a half-finished press on a button no longer survives the cursor leaving it.
- **Taskbar drive tooltip:** removed the duplicated drive-letter colon, replaced the default yellow tooltip with the app's light/dark theme colors, and kept it anchored to the widget instead of reactivating it on every cursor movement.
- **Taskbar drive tooltip position:** the hover tooltip no longer appears over the stats widget for a moment before jumping to its place above the taskbar. It was first placed using the size of its previous (or, on the first hover, empty) window; it is now sized while parked off-screen and appears once, at its final position.
- **Confirmations reachable from the keyboard:** pressing **Enter** or **Space** on a command that asks first (Stop or Restart a service, **Unload module**, and other confirmations) no longer cancels the confirmation in the same instant, and opening **Run new task** this way no longer runs the command still in its field.
- **Tab order:** **Tab** from the sidebar's **Settings** now reaches the header commands instead of jumping over them; greyed-out commands are no longer stops; the Performance page's card-width handle and graphs are reached in both directions; and in Process Properties **Tab** continues from a list to the buttons below it instead of losing the focus.
- **Menus and popups:** the **…** menu, the taskbar drive selector and the GPU engine selector can be navigated after opening them with the keyboard. **Escape** on a menu or colour picker inside Settings or Process Properties closes only that popup, focus returns to where it was opened from, and **Shift+Tab** stays inside the picker.
- **Text fields in dialogs:** **Left** and **Right** move the cursor again in the filter fields of Process Properties.
- **Keyboard access to mouse-only actions:** notifications can be reached and dismissed (**F6**, or **Tab** from a list); **Right** and **Left** expand and collapse a session on Users; process groups collapse from **… > Expanded groups**; **Ctrl+Enter** on a column header sizes the column to its content; values in Process Properties and Startup Properties are selected with **Up**/**Down** and copied with **Ctrl+C** or the Menu key; and the file list on the I/O page is one stop with arrow selection, **Ctrl+C** and its row menu.
- **Focus always visible:** the dialog close button, the colour picker button, **Clear all** notifications, the I/O file table headers and a list tabbed to with nothing selected now show where the keyboard is.
- **Keyboard access to page controls:** **Tab** and **Shift+Tab** now pass through the controls above a table (the **Delete usage history** link on App history, the filter's clear button on Details, the Drivers filters) instead of jumping straight from the header commands to the column header, and the focused one is outlined.
- **Confirmation dialog size:** the Stop/Restart, Sign out, Unload module, UAC virtualization and affinity confirmations no longer open far taller than their content; they match the End task dialog.
- **Stop refused by Windows:** stopping a driver or service that Windows will not stop (for example the WireGuard driver) now says so and that it stays active until a restart, instead of showing the raw `ControlService` error. Windows lists a freshly started driver as stoppable and only withdraws that after the first attempt, after which **Stop** is greyed out.
- **Driver signature classification:** the Drivers tab's "Microsoft" badge requires a verified signature whose certificate subject exactly matches known Microsoft publishers (normalized for trademark glyphs and casing); other verified signers show as **Signed**, and a near-miss debug log collects real-world subjects for allowlist extensions. Inconclusive verifications (expired, untrusted root, explicit distrust, revocation, or API failures) show as **Unknown** rather than **Unsigned**; trust-failure HRESULTs are logged, explicit distrust/bad digests/revocations never fall back to a second verification store, terminal inconclusive results are cached, and transient API failures are re-probed at debug level.
- **Driver metadata probing:** driver metadata is only probed for local paths — UNC shares (`\\`, `//`, verbatim and NT-native forms) and `..` traversal yield no metadata and never trigger file access, so a remote ImagePath cannot cause an SMB connection. Verbatim `\\?\` drive paths are canonicalized, and volume-GUID verbatim paths are left for the guard to reject.
- **Localized driver and service statuses:** driver statuses now use the shared status enum and are localized (DE/EN); keyword search matches both the active-language and English status labels, and status sorting follows the same lifecycle order as the Services tab. Services now renders an Unknown status as "Unknown" instead of a blank cell. Startup type labels and the Delayed Start / Trigger Start suffixes are localized in both Services and Drivers (startup-type sorting follows the active locale's label order).
- **Driver list refresh:** the Drivers tab refreshes when a driver Start/Stop/Restart has finished, so the row shows the new state instead of the one from before the action (even with updates paused); confirming a driver Stop/Restart no longer retargets the Services tab's selection, and its confirmation names the driver instead of the raw service name.
- **UI test failures:** a failing UI-test assertion no longer aborts the whole test binary — the vendored egui `TexturesDelta` drop guard skips its debug assert while unwinding, so failures are reported individually (fork divergence #23).

### Improved

- **Drivers toolbar:** the duplicated **Refresh now** button is gone — the drivers list refreshes from the shared **…** menu item, exactly as on every other page. F5 now refreshes it too: the Drivers tab runs its own driver query instead of reading a shared cache, so it had been left out of the global refresh.
- **Services tooltips:** truncated-cell tooltips now appear only when hovering the specific column.
- **Title bar focus cue:** the window title greys out while another window has the foreground and returns to full strength when this one is activated, so it is clear at a glance which window has focus (as in the native Task Manager).
- **Taskbar drive tooltip look:** the tooltip now has Windows 11 small-radius rounded corners (older Windows builds keep square corners) and a little padding between its text and border (6 × 3 px at 100% scaling, scaled with the monitor DPI), like the tray tooltips.

### New

- **Taskbar free-space metrics:** the Windows taskbar monitor can now show multiple selected volumes, with **Free disk space** and independent drive checkboxes in Settings. The system drive is automatic by default. Drives appear as compact cells in the existing two-row layout (`C: 118 GB`, or `C:118G` in compact mode) without the word `free` or a reserved trailing gap; hovering shows each drive's free space, total capacity, and used percentage. Each drive turns red independently at 10% or less free. Per-volume capacities stay separate from physical-disk aggregation, missing volumes render as `—`, and narrow vertical taskbars omit the optional disk grid before disturbing the existing metrics.

- **Kernel Drivers tab:** new tab listing all registered kernel drivers plus loaded core kernel modules (SCM `SERVICE_DRIVER` + `SystemModuleInformation`), with status, startup type, publisher, offline Authenticode/catalog signature verification, base addresses (when elevated), and Start/Stop/Restart behind a confirmation dialog. A hint notes that enumerating kernel drivers may trigger anti-cheat protection in some games. Like the other lists it works from the keyboard: type-to-select, arrow/Home/End/Page movement, Enter in the search box, and **Enter**, the Menu key or **Shift+F10** for the row menu.
- **Services Startup type & Account columns:** the Services tab gains **Startup type** (including Delayed Start / Trigger Start detail) and **Account** columns; widths, order, visibility and sort persist across all seven columns.
- **Integrated title bar:** app icon, window title, global search and the Minimize/Maximize/Close buttons share a single Windows 11-style title bar row; native rounded corners, snap layouts and resize borders are preserved, and caption-button hit-testing follows the UI zoom factor.
- **Settings reorganization:** "Replace Windows Task Manager" moved directly under "Start at system login", with a hint explaining the IFEO registry mechanism and the administrator requirement.

## 0.1.43 - 2026-12-14

### New

- **Configurable per-file I/O tracking mode (Windows & Linux).** Settings now exposes **Per-file I/O tracking** (`file_io_tracking` in `config.ini`) with three modes:
  - **While TaskMan runs** *(default)*: keeps privileged per-file I/O tracing active for the whole time TaskMan is running (including minimized to the tray) via a 25 s GUI session lease, and stops it immediately on clean exit (or after 60 s if the GUI terminates abnormally). On Windows, background starts strictly use the private `SystemFile` ETW session and never claim the exclusive `NT Kernel Logger`.
  - **On demand**: preserves v0.1.41's lowest-footprint behavior — starts per-file tracing only while Process Properties → I/O is open and stops it 60 s after closing, leaving zero active kernel tracing while idle or gaming.
  - **Always (core service)**: persists boot-time tracking in the protected core-service policy (`%ProgramData%\TaskMan\service-policy.json` on Windows, protocol v15; `/var/lib/taskman/service-policy.json` via `StateDirectory=taskman` on Linux, protocol v8) so even cold launches (e.g. `Ctrl+Shift+Esc`) immediately show earlier per-file activity.

## 0.1.42 - 2026-12-11

### Security

- **`serde_json` is updated past three 2026 advisories.** Every crate in the workspace takes `serde_json` from the workspace dependency, and the pinned 1.0.151 was affected by RUSTSEC-2026-0649 (a `RawValue` taken from a `Map<String, Value>` could hold content that is not one valid JSON value, so a nested document could smuggle in a field such as `role`), RUSTSEC-2026-0650 (that same `RawValue` path bypassed the deserializer's 128-level nesting limit, so parsing untrusted input could overflow the stack) and RUSTSEC-2026-0659 (deserializing a JSON object into a map with `bool` keys produced a non-UTF-8 error message, which is undefined behavior, when a key began with a non-ASCII character). The workspace now resolves 1.0.157, which carries the fixes; `python build.py --audit` no longer fails on them, and the remaining findings are the previously recorded warnings (yanked transitive crates, and the `rustix` advisory), which do not fail the run.

## 0.1.41 - 2026-12-11

### Improved

- **Reduced anti-cheat false-positive surface during background monitoring (Windows).**
  - Replaced `sysinfo`-driven Windows process enumeration with the handle-free `NtQuerySystemInformation(SystemProcessInformation)` table (`cpu_load`), eliminating persistent `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ` handles held on every running process (including games and anti-cheat services), resolving executable paths from the kernel (`SystemProcessIdInformation`) before SCM fallback to prevent recycled PIDs from briefly inheriting a stopped service's path, and failing the sampling tick with a warning if the kernel process query fails rather than publishing a stale process list.
  - Scoped `SeDebugPrivilege` and `SeSystemProfilePrivilege` to ref-counted RAII guards instead of enabling `SeDebugPrivilege` globally at GUI and service startup, so idle GUI and LocalSystem service tokens hold neither privilege active; an elevated GUI running without the core service still falls back to scoped `SeDebugPrivilege` for non-PPL other-account token identity and command lines.
  - Added minimal-access Protected Process (PPL) checks before broker identity escalation and before invasive user-triggered actions (`CreateRemoteThread` module unload, `MiniDumpWriteDump`, `DuplicateHandle` file I/O), stopped 60-second background broker retries against permanently refused/PPL targets, and kept transient broker queue-full refusals retryable so User and Elevated columns do not stay blank after backpressure.
  - Rate-limited `SetWindowsHookExW`/`UnhookWindowsHookEx` (`WH_KEYBOARD_LL`) head-of-chain moves on `Ctrl+Shift` presses within the same foreground window (5-second cooldown; immediate on window switch), eliminating rapid crouch+sprint hook churn during gameplay while still recovering if a game or overlay reinstalls its own keyboard hook mid-session or on Alt+Tab.
  - Switched Windows per-file I/O ETW tracing to start lazily on the first Process Properties → I/O request and stop after 60 seconds of inactivity, avoiding a 24/7 kernel file logger (and potential `NT Kernel Logger` fallback) while idle or gaming.
- **Reduced anti-cheat false-positive surface on Linux (including EAC v2 / Proton).**
  - Both the Linux GUI sampler and `taskman-core.service` now detect and respect unprivileged same-UID `PR_SET_DUMPABLE=0` processes via `/proc/<pid>/fd` / `/proc/<pid>/mem` metadata and world-readable `/proc/<pid>/status` without invoking kernel `ptrace_may_access` checks: background sampling skips `/proc/<pid>/{smaps_rollup,io,environ,fd}` reads (avoiding `mmap_lock` stalls and `CAP_SYS_PTRACE` broker bypass) while continuing to serve ordinary user processes, root/system services, and setuid/setgid/file-capability programs (`sudo`, `kwin_wayland`, `gamescope`, `ping`).
  - Switched the Linux `taskman-core.service` eBPF `fexit` VFS file tracer (`vfs_read`/`vfs_write`/`vfs_readv`/`vfs_writev`) to start lazily on demand when Process Properties → I/O is opened and detach all kernel trampolines after 60 seconds of inactivity.

## 0.1.40 - 2026-12-10

### Changed

- **One build command now produces the whole release, from any host.** `python build.py` builds the Windows x86_64 and ARM64 zips with their setup installers, the Linux x86_64 and ARM64 tarballs, the pacman package and both deb/rpm sets, writes a `.sha256` sidecar for each, and then fails, naming what is missing, unless every one of them is in `dist/` — instead of quietly skipping whatever the host could not build. ARM64 is part of every run (`--all-targets` is accepted and ignored), the Windows cross build covers both architectures, and a Windows host stages the pacman package and the deb/rpm payload through `wsl.exe` itself, so no second command is needed. `--allow-missing`, and every narrowing switch (`--host-only`, `--windows-only`, `--linux-only`, `--no-package`, `--no-arm64`, `--no-windows`, `--no-arch-package`, `--no-distro-packages`), still produce a partial `dist/` without failing.

### Fixed

- **The pacman package can be built through WSL from a checkout under `C:\`.** The checkout path reached the distro with its backslashes eaten (`C:Users...`), so the translation failed and the package was skipped as if the distro were missing; the path is now passed with forward slashes.

- **Lower CPU use while moving the mouse, hovering and opening context menus (Linux).** The window asked the filesystem which features this system supports several times per frame, about 40 system calls each time; the answer is now kept for 10 seconds. On Wayland every raw mouse movement also forced a full repaint, bypassing the pointer throttling; TaskMan no longer subscribes to those events.
- **No more uncapped frame rates on X11 with the CPU renderer (Linux).** Dragging a scroll bar or column divider, or a fading scroll bar, redrew as fast as the processor allowed, because an X11 window has nothing that paces it. Frames now start at most once per display refresh.
- **Smoother window resizing with the Vulkan renderer (Linux).** Every size step rebuilt the swapchain even when several arrived between two frames; only the size that is actually drawn is configured now.
- **Started minimized to the tray, TaskMan now really idles (Linux).** On Wayland with the CPU renderer it kept running the whole interface and the foreground update rate until the window was opened for the first time. On X11 it was woken by every mouse movement and key press in any application until its window first got the focus.
- **The Services and Process properties pages no longer load systemd every 5 seconds (Linux).** Each refresh made systemd collect every property of every unit: about 175 ms of CPU time for 105 units. Only units that changed are asked for now, so a refresh took 5 ms instead of 337 ms on the test machine. A startup type changed outside TaskMan can take up to a minute to appear. The Users page starts two `loginctl` processes per refresh instead of one per session.
- **New processes no longer trigger a scan of the whole icon theme (Linux).** The directory listings behind the icon lookup were thrown away two seconds after each use, and every file in them was checked individually. They are now kept for their one-minute lifetime, read without the per-file checks, and shared between the icon threads; the `.desktop` files are read once at startup instead of three times.
- **Per-process network no longer searches every process on every update (Linux).** A busy connection whose owner cannot be found, such as a root daemon's without `taskman-core.service`, made TaskMan read all open files of all processes each time. It now retries after 2 seconds and then less and less often, up to once a minute.
- **`taskman-core.service` costs less in the background (Linux).** The per-file I/O tracer no longer updates one shared counter for every read and write on the system, reads its table in batches, and skips cleaning it up while nothing new was recorded. A table filled by programs that open ever new files, TaskMan's own window among them, now makes room by folding the longest unused files into the process total; before, newly opened files went uncounted from then on. The service is also no longer asked for all hardware sensors every 2 seconds by a window that only needed the memory module details once.
- **Cheaper Process properties pages (Linux).** The I/O, Connections, Threads and Security pages skip reads whose result was never used, such as decoding every connection of the system for a process that has none.

## 0.1.39 - 2026-12-09

### Fixed

- **Core Service no longer spikes CPU during boot or heavy Windows/Office file activity (Windows).** `taskman-service.exe` runs a continuous kernel `FileIo` trace from startup, and several pathologies could pin a core during cold boot or background update/scan bursts — especially on low-core-count CPUs:
  - When a process reached its per-process path cap (8,192 files) or total tracked paths reached the session cap (65,536) while the largest process's paths were still open (or leaked in the open-file map after dropped Close events), eviction rescanned the entire open-file table and that same unevictable process on every new-path completion. Eviction now uses per-PID open-file indices, moves on to the next evictable process when the largest has no closed paths, and backs off until handles actually close.
  - Every `Process/End` (and PID reuse) linearly scanned the entire open-file, pending-IRP, and unresolved maps across all processes, and cleared maps never shrank their bucket capacity. Per-PID reverse indices make process teardown proportional to the exiting process's own objects, and maps shrink back after bursts.
  - Unmatched `OpEnd` completions and non-transfer requests (`QueryInfo`, `SetInfo`, `DirEnum`, etc.) now bypass the state lock and hash table when no Read/Write IRP is in flight; explicit `FILE_DIRECTORY_FILE` opens skip path decoding and open-map insertion; `Create` path translation reuses scratch buffers and stops known kernel pseudo-devices (`\Device\NamedPipe\`, `\Device\Afd`, `\SystemRoot\`, etc.) from triggering periodic 26-drive `QueryDosDeviceW` rescans; and integer-keyed kernel maps use fast SplitMix64 hashing.
  - Background ETW consumer and maintenance threads (`tm-file-etw`, `tm-disk-etw`, `tm-net-etw`, `tm-profile-etw`, `tm-module-etw`, `tm-file-start`, `tm-file-maint`) now run at normal OS priority (base priority 8) instead of inheriting the control plane's `ABOVE_NORMAL` priority, preventing telemetry accounting from preempting boot, updates, or interactive apps while keeping broker control threads responsive.
  - Fixed service shutdown and teardown edge cases: guarded `tm-file-start`/`tm-file-maint` against starting or restarting an ETW session during shutdown, ensured the Windows service panic hook stops live ETW sessions before aborting and flushes logs on exit, dropped profile/module ETW sessions if their idle watchdog thread fails to spawn, moved `disk_etw` thread-table reseeding outside the callback mutex, and cached the normalized installed GUI path across IPC accepts.
- **The static Linux build compiles again.** `libc::sched_param` keeps the deprecated sporadic-server fields on musl, so naming only `sched_priority` stopped that target at compile time — the artifact built when neither `cross` nor `cargo-zigbuild` is available. The struct is now zeroed and its priority set explicitly, which is the same value the kernel reads.

## 0.1.38 - 2026-12-03

### Fixed

- **End task now ends a Linux process that ignores the request.** "End task" sent only `SIGTERM` and reported success, so a process that ignored or trapped it kept running. Termination is now two-phase: every target still running 2 s after `SIGTERM` receives `SIGKILL`; this holds for direct, `taskman-core.service` and pkexec-elevated ends, and for process trees. A zombie counts as ended, and a recycled PID is never signalled.
- **A second launch on Linux no longer opens a second TaskMan window.** The running instance now always acknowledges the handover. On Wayland the second launch forwards its `XDG_ACTIVATION_TOKEN` to the running instance, which uses it to ask the compositor to raise its window; without a token the window is shown and the compositor decides about focus.
- **Processes: Explorer, the shell hosts and WSL's memory process are Windows processes, as in native Task Manager (Windows).** Windows Explorer without a folder window, Shell Infrastructure Host, Windows Shell Experience Host and `vmmem`/`vmmemWSL` were listed under Background processes. They are now Windows processes; Explorer with an open folder window is still an App.
- **Processes: the section headers count rows, like native Task Manager.** "Background processes [130]" counted processes while the section showed far fewer rows; every section now counts the rows it shows, so a WhatsApp row with seven helpers counts once.
- **Process properties opens wide enough for the I/O file list.** The window opened at 900 pt, so the I/O page's Size and Last I/O columns sat behind a horizontal scroll bar; it now opens as wide as that list needs (still limited to the screen).

### New

- **Processes: packaged apps are named and grouped like in native Task Manager (Windows).** A process running under an app package now leads with the app's name and gathers the helpers that inherit its package: the COM surrogate hosting Notepad++'s context-menu handler reads "Notepad++ (dllhost.exe)" instead of an anonymous "COM Surrogate", and SearchHost's or WhatsApp's WebView2 processes sit in "Search" and "WhatsApp" instead of anonymous WebView2 rows. Names come from the package's own resources in the Windows display language; a name that cannot be resolved keeps the file description.
- **Search shows where a match belongs.** A match is listed under its section and the app or group it belongs to (shown dimmed), instead of in one flat list where twenty "Microsoft Edge WebView2" rows could not be told apart. Search now also finds packaged app names and window titles; the search box says what it searches.
- **Switch to (Windows).** The context menu of an app with a window starts with "Switch to", which brings the window to the front and restores it when minimized, minimized Store apps included; an app with several windows lists them by title. Hovering an app's name lists its window titles.
- **Processes: packaged apps show their own logo (Windows).** A row named after a packaged app shows the app's icon instead of the host program's, so "Notepad++ (dllhost.exe)" no longer carries the generic COM Surrogate glyph, and Search, Terminal or WhatsApp show the logo the taskbar shows, in the variant made for the light or dark theme. A package without a usable logo keeps the program's icon.
- **Processes: optional Type, Publisher, PID, Process name and Command line columns.** Right-click a column header (or press the Menu key on it) to show them, as in native Task Manager. They appear between Status and the resource columns, can be sorted (the sections stay), and are remembered. A group row shows only its type and publisher; a long command line shows in full on hover.
- **Details: drag column headers to reorder them.** Like on the Processes page, a Details column can be dragged to a new place; the order is saved, and the Select columns dialog's arrows still do the same from the keyboard.
- **Force kill (Linux).** The `Processes` and `Details` context menus offer `Force kill`, which sends `SIGKILL` immediately without the graceful phase; several selected processes are confirmed first. Windows does not show it, because its End task is already immediate.

## 0.1.37 - 2026-11-30

### New

- **Linux process core dumps (`Create dump file`).** The `Processes` and `Details` context menus now support creating `Minimal`, `Limited`, `Normal`, and `Full` ELF64 `ET_CORE` dumps (`.core`) on Linux. A pure-Rust writer seizes all threads via `PTRACE_SEIZE` + `PTRACE_INTERRUPT` inside an RAII detach guard, emits `NT_PRPSINFO`, `NT_AUXV`, `NT_FILE`, and per-thread `NT_PRSTATUS`/`NT_PRFPREG` notes (`x86_64`/`aarch64`), and streams `PT_LOAD` segments via `process_vm_readv` (with `/proc/<pid>/mem` fallback). When direct `ptrace` is denied (e.g. `yama.ptrace_scope = 1`), the GUI passes an `O_CREAT|O_EXCL` `0600` file descriptor over `SCM_RIGHTS` to `taskman-core.service` (protocol v7), which strictly enforces same-UID + dumpable policy and never dumps foreign-UID or `PR_SET_DUMPABLE=0` targets.
- **Linux Process Properties Security tab.** Enabled the `Security` tab on Linux (`Processes`/`Details` → `Process properties`), displaying UID/GID, effective/bounding/inheritable/ambient Linux capabilities, seccomp mode, LSM label (`/proc/<pid>/attr/current`), namespaces, cgroup, ELF machine architecture, and resource limits via direct procfs or `taskman-core.service`.
- **Linux native Efficiency Mode.** Processes on Linux can now toggle Efficiency Mode (`SCHED_IDLE` CPU scheduling + `IOPRIO_CLASS_IDLE` I/O priority across all threads) from the toolbar and `Details` context menu (direct + brokered via `ActionRequest::SetEfficiencyMode`), with live state read from `/proc/<pid>/stat` policy.
- **Linux SMBIOS RAM hardware details.** Shared the length-guarded SMBIOS Type 16/17 parser across Windows and Linux (`crates/tm-platform/src/smbios.rs`), reading `/sys/firmware/dmi/tables/DMI` directly or via `taskman-core.service`'s `SensorSnapshot` to populate RAM speed, slots used/total, form factor, manufacturer, part number, and hardware-reserved bytes on the Performance → Memory page.
- **Linux desktop & thread navigation parity:**
  - `Open file location` and `File properties` now invoke `org.freedesktop.FileManager1` (`ShowItems` / `ShowItemProperties`) over D-Bus with a 2 s timeout and `xdg-open` fallback; `File properties` and `Go to services` are enabled on Linux.
  - Process descriptions on Linux now resolve friendly `Name=` strings from XDG `.desktop` files.
  - The Process Properties → `Threads` tab displays per-thread `comm` names and kernel `wchan` wait channels (`Sleeping (futex_wait_queue)`).

### Fixed

- **Processes: TaskMan and programs started from a terminal are their own app rows again (Linux).** Started from a Konsole tab, TaskMan was filed inside the collapsed "Konsole" row, so the Processes page seemed not to list it at all unless you searched for it. The cause was twofold. Native Wayland gives a client no list of other clients' windows, so the collector could not tell that TaskMan itself has one. And a terminal's systemd scope also contains everything launched from its shells, so the launched program joined the terminal's app family. TaskMan now tells the collector about its own window: while the window is open, minimized included, TaskMan is an App, and while it sits in the tray it is a Background process, as on Windows. A windowed program that runs in another tab's sub-scope of an app unit (Konsole keeps itself in `main.scope` and each tab in `tab(<pid>).scope`) gets its own App row, even after it has been reparented to `systemd --user`. So does a windowed program started by a shell that is not the unit's own first process (kitty, Alacritty, foot), and its helper processes go with it. Shells and the console programs running in them stay in the terminal's row. A wrapper script that is itself the app's first process keeps its window in the family. Other native-Wayland GUIs started from a terminal remain in the terminal's row, because nothing on Wayland shows that they have a window.
- **Process Properties → I/O: a new file no longer inherits the name and bytes of a deleted one (Linux).** ext4 reuses inode numbers right away — an app that saves by writing a temp file and renaming it over the original alternates between the same two numbers — and the per-file tracer identified a file by its inode number, naming it only the first time it saw it. Every later save was then charged to whichever file first had that number: `app-history.json` showed hundreds of KB written although TaskMan only ever writes its temp file, and all temp saves piled onto the first temp file's row. The tracer now also keys on the inode's generation number, which the filesystem draws fresh for every new file, so each file keeps its own name and bytes; a file the process still holds open takes only the bytes of the file it actually holds. `taskman-core.service` must be updated for this to take effect.
- **Process Properties → I/O: the file rows add up to the file total again (Linux).** A process that touches thousands of files — TaskMan itself reads several `/proc` files of every process it samples — passes the 2 048-row cap of one answer within minutes, and the rows kept were whichever paths the kernel map happened to list first. Its biggest writers then vanished into the "without a name" remainder, so the title read "Written: 1,9 MB" under a line saying 3,0 MB went to files. The cap now keeps open files and then the largest closed files, so only the smallest tail is cut; the page's own 4 096-row retention limit keeps the largest rows the same way; and the "without a name" figure is now exactly what the title's sum is short of the file total, so the two always add up.
- **Linux per-file I/O path capture on modern kernels (6.14+/7.x) and `app-history.json` write churn.** `close(2)` on newer kernels routes through `filp_close_sync` rather than `filp_close`, so the old `fentry/filp_close` probe never fired and thousands of short-lived/closed files fell into `unnamed_creates`. `linux/file_trace.rs` now walks the `dentry` + `vfsmount` chain inline inside the `vfs_*` `fexit` hooks on first map insert and emits a `PathEvent` to the ring buffer (retaining `bpf_d_path` / graceful fallback), eliminating the closed-file attribution gap. Updated `PropIoFileShareUnnamed` wording to remove the contradictory pipe/device claim, and throttled background `app-history.json` persistence from 30 s to 60 s visible / 300 s hidden.

- **Process Properties → Modules: Code samples now measure Linux too.** The two sample columns were Windows-only, so every Linux process page said "Code samples unavailable" whatever the elevation or service state — a dead end, because no privilege can conjure Windows ETW profile events. Linux samples now come from the kernel's own `perf_event_open` clock: one software event per thread of the target, drained from its ring buffer and attributed to the executable mapping the instruction pointer fell in, exactly like the Windows path attributes a sampled IP to a module. Sampling runs in the root `taskman-core.service` (which already holds `CAP_PERFMON`) so it covers other users' processes, and the GUI falls back to its own token when no service answers; the service's seccomp filter now allows `perf_event_open`. The honest states survive: a window with no records yet is "collecting", a kernel refusal names `kernel.perf_event_paranoid` and the error instead of rendering an empty column, a throttled event reports its loss count as unknown rather than zero, and a platform with no sampling surface at all (macOS) states that as a platform fact instead of an unavailable error. The core-service protocol is now version 5, so a GUI and a service from different builds refuse each other instead of misreading the new request.

### Changed

- **The "Other (IPC)" counters now explain themselves where they cannot exist.** Windows reports them through `IO_COUNTERS.OtherOperationCount`/`OtherTransferCount`; neither `/proc/<pid>/io` nor taskstats counts control operations, so on Linux those cells read "—" and nothing said why, which looks exactly like a broken column. Hovering the "Other" operation and byte counts — on the I/O page and in Details — now states that not every kernel reports per-process control operations and the bytes they move, and that the value stays unknown rather than a fabricated zero. The per-file "Last I/O" header gained the matching explanation of what its age is measured from, including the case of a trace that cannot time transfers.
- **The pacman package no longer carries the builder's paths.** The PKGBUILD compiled the release binaries without the path remapping every other release artifact gets, so `usr/bin/taskman` recorded the builder's home directory and checkout layout in its panic locations and makepkg warned that the package contains a reference to `$srcdir`. It now exports the same remaps `build.py` uses (`$srcdir` → `/build`, the checkout → `taskman`, the home directory → empty), which also silences the packaging warning. One path fragment written by a third-party build script into its generated bindings survives any remap; it no longer contains a user name.
- **The pacman, Debian/Ubuntu and Fedora packages are part of every release, not a host-dependent extra.** A release published from a host without `makepkg`, or without the POSIX filesystem `install-linux.sh --packaged` stages into, has gone out without them; they were the only download missing from the release page while the tarballs and installers were there. The three packages now belong to the release artifact set: `--require-all-targets` (the release switch) fails instead of finishing when one is missing from `dist/`, and the packages themselves are produced by `tools/linux_packages.py`, which runs in a Linux/Arch WSL distro and writes the `.deb`, the `.rpm` for every architecture whose Linux binaries exist, and the pacman package. A Windows host therefore produces the whole set: build the tarballs with `python build.py --all-targets`, run the packaging step in the distro, and attach everything with its `.sha256` sidecar. The staged manifest embeds the install time, so packages written for the same version by two runs differ in that one field and their sidecars must be regenerated after the last run that touches `dist/` (`llm-wiki/build.md` § Release artifact set).

### Improved

- **App History stops rewriting its whole database every 30 seconds for nothing (Windows, Linux).** The per-app usage store is saved on a 30 s timer; on a real machine it holds ~343 KB over 701 entries while only about 13 entries move between two saves, and every save wrote a temp file, forced it to stable storage and renamed it over the old copy. A save whose bytes are identical to the last one that reached the disk is now skipped entirely, and an icon path that only repeats its own key in another case is no longer written (the key stands in for it when the file is loaded, and on Windows it resolves to the same executable), which takes roughly a fifth off the written payload. `config.ini` is no longer rewritten by a flush that would put back exactly what is already there, including the flush at exit, so a save that changes nothing costs neither the rename nor the flush. Stale temp files left by a crashed save are swept once per process per destination instead of on every save. Two limits remain by design: a skipped save leaves an externally deleted or hand-edited `app-history.json` untouched until a value actually moves, and a temp file left behind by another instance that crashed while this one kept running is reclaimed at the next start rather than in-session.

### Fixed

- **The page title of every page header stays clear of the command buttons on narrow windows.** Docked to half of a 1920x1080 screen at 100% scaling, the window leaves about 748 px of header beside the navigation rail, and the title ("Processes" on the default page) was drawn underneath the Suspend, Efficiency mode, End task, Windows Task Manager and Run new task buttons: the command cluster was anchored at the header's right edge and could grow back into the title without limit. The header now reserves the title's measured width first and lays the commands out in what is left. A cluster too narrow to carry labels at all drops every label at once and shows its icons, with the command names as tooltips, so a narrow window loses a word rather than a command; above that width only the button whose label no longer fits is reduced, and a command that does not fit at all is left out instead of being drawn clipped, invisible and still focusable. The selection count yields before the page name, and the page name before the commands. From roughly 1100 px of content width upwards a header looks as it did before, except that the title now sits centred in the header row instead of a few pixels above it and the two separator rules sit 2 px higher.
- **Process Properties → I/O: the per-file "Last I/O" column now shows real times on Linux.** It read "—" on every row, whatever the service state, because the eBPF per-file tracer carried byte and operation counters but no timestamp, so `ProcessFileIo::idle_ms` had no source at all. The four `vfs_read`/`vfs_write`/`vfs_readv`/`vfs_writev` `fexit` programs now stamp each measured transfer with `bpf_ktime_get_boot_ns` — CLOCK_BOOTTIME, the same clock the page already ages snapshots against — into the map entry, and the snapshot turns that stamp into the age Windows reports ("4 s", "12 min", "3 h"), keeping the most recent transfer when several map entries aggregate onto one row and leaving "—" for a file nothing was measured for. Kernels without that helper (below 5.8) reattach the programs without the stamp: per-file byte accounting and the file list keep working and only the age stays unavailable, so the fallback costs the new column rather than the whole feature. The core-service protocol is now version 6, so a GUI and a service from different builds refuse each other until both are updated.
- **The process dump progress dialog no longer paints a long process name underneath the dump type tag (Windows).** The dialog's target row is 440 px wide, so a long image name ran across the "Full"/"Minimal" tag and the two short labels next to it. The tag, the PID and the batch counter now keep their width reserved and the name is trimmed to the rest, with its full text on hover; a name that fits is unchanged.
- **The Performance page charts Linux GPU engines again, for every driver.** The GPU page's per-engine graphs — the 3D, Video Decode, Video Encode, Copy and Compute slots — were Windows-only in practice: the Linux backend folded an adapter's engine list out of its per-process GPU samples, and collected those only while the Processes or Details columns demanded them. The Performance page demands adapter data alone, so every engine slot fell back to the same "Utilization" graph, and switching between those pages made the engine graphs appear and vanish. Adapter engine lists now follow any GPU surface and only the per-process columns wait for their own demand, the fd walk stays cached as before, and every adapter's list ends in one contract every backend produces (busiest first, then by name, capped) so Windows and Linux cannot disagree about what the first entry means. A slot whose engine the adapter never reported now says so — "Video Encode — not reported, showing overall utilization" — instead of quietly repeating the overall graph, and its header reads "—" rather than a fabricated 0 %; a series for an engine the adapter never reported is a gap, while an engine that is merely idle is still a measured zero.
- **A DRM driver that publishes no usage counters no longer reads as measuring zero.** The kernel prints `drm-driver`, `drm-client-id` and `drm-pdev` for every DRM file, while the engine and memory counters come from the driver itself; the proprietary NVIDIA driver implements none of them. Every process that merely kept a render node open was therefore reported as a measured 0 % GPU and 0 B of dedicated GPU memory on an NVIDIA host, and the whole descriptor walk ran for nothing. A process is now covered only by a source that actually enumerates GPU users — NVML's system-wide enumeration, or its own DRM client publishing counters — so a covered process with no GPU use is a real zero and an uncovered one stays "—". The render-node probe asks the same question, so a driver without counters skips the walk entirely.
- **Per-engine graphs name the engine class each Linux driver exposes.** Engine classes now map onto the Windows engine types for Intel i915 and xe, AMD amdgpu (including the unified VCN and JPEG queues), nouveau, panfrost/panthor, v3d and msm, so a row reads "GPU 0 - Video Decode" and the per-engine chart has something to plot instead of a raw driver class name; an unrecognized class still keeps its raw name rather than being guessed into another engine. The window math follows the documented `drm-usage-stats` semantics — busy time summed over `drm-engine-capacity`, xe cycles over the advanced timestamp — and a restarted counter, a capacity that changed or a non-advancing timestamp no longer fabricates a share above 100 % or a bogus zero. An engine the driver publishes while idle stays in the list as a measured 0 %, so it can still be charted. A class that runs on several parallel instances reports their average: fdinfo has no per-instance split, whereas Windows' PDH reports the busiest instance, and the two agree for every single-instance class.
- **NVIDIA per-process GPU utilization asks the driver the documented way.** `nvmlDeviceGetProcessUtilization` was probed with a NULL buffer, a convention the list APIs document and this one does not: a driver that rejects it (or answers success with zero samples) left every tick with an empty sample set, which downstream turned into a fabricated utilization for every process. The read now uses a bounded preallocated buffer, retries once with the count the driver reports when it does not fit, keeps the per-adapter last-seen timestamp monotonic and only advances it from a timestamp it actually received, and treats `NVML_ERROR_NOT_FOUND` as the measured idle window it is. A refused window makes the per-process GPU columns read "—" instead of 0 %, and the copy engine NVIDIA does not publish stays absent rather than being invented.
- **"Commit size" on Linux is now the private commit charge.** The column showed `statm`'s size — virtual size — where Windows shows the private commit charge, so a browser or JVM read multi-gigabyte on Linux against a few hundred megabytes on Windows and sorted accordingly. It now comes from `VmData` in the `/proc/<pid>/status` read the collector already performed for the peak working set; a kernel thread, which has no address space, reads "—" instead of 0 B, and nothing falls back to virtual size silently.
- **"Disk I/O" on Linux measures the same class of bytes Windows measures.** The per-process byte columns were block-layer only, so a cached read, a tmpfs write or anything going through a pipe read 0 B/s where Windows' `IO_COUNTERS` reports the file-API bytes it counted. The visible byte columns and totals now come from `rchar`/`wchar`, while the block-layer `read_bytes`/`write_bytes` stay the input of the physical-disk pair and of the disk-active-time attribution that needs them.
- **Per-process network on Linux stops counting loopback.** Both ends of a local connection were charged to their processes, so a dev server's localhost traffic looked like bandwidth while a real transfer by another process was under-reported — and Windows drops loopback from its kernel network events. A socket whose two ends are loopback-only (127/8, ::1, v4-mapped included) no longer contributes; a listener, a localhost-bound client talking to a remote peer, and a family the decoder does not recognize keep their bytes, because dropping on a guess is worse than a slight over-count.
- **App history no longer reports an unobserved traffic class as a measured zero.** The Linux source differences TCP socket counters only, so an app whose traffic is UDP/QUIC accumulated a delta of zero and was presented as measured; a zero now counts as a measurement only where the source observes every traffic class, and this platform's zero stays unknown.
- **The Users page keeps processes that have no login session.** Rows were grouped by login session alone, so SSH-launched, daemonized and cron-started processes — and every process on a distribution without logind — were dropped from all session totals, and the totals quietly summed to less than the machine. They now roll up under their account, as the Windows path already did, and a user with one session still stays one row.
- **Session actions can no longer target a row that is not a session.** The Users page's Disconnect and Sign-out were keyed by the row's session id for every row, including the account rows added for session-less processes, whose ids exist only to key expansion and scrolling; the toolbar enabled them for any selection. A row now carries its kind explicitly, account rows offer neither action (with a tooltip saying there is no login session to act on), the header enables them only for a selection the platform still lists, and the dispatch path refuses an id that is not in that list — the ids end up as logind and Windows session commands, so a fabricated one must never leave the process.
- **Process Properties keeps its own telemetry running.** The dialog shows live GPU utilization, GPU engine, dedicated/shared GPU memory and disk active time, but its demand only asked for per-process network: open it from any tab other than Processes or Users and those rows read "—" for every process while the tooltip blamed the GPU counters. The dialog now demands the same bits its visible rows read, and a hidden window still demands nothing.
- **Process Properties → I/O: file names are no longer lost, and the totals say how much of them has no name.** Two separate faults made the tab's figures contradict each other. The close hook that names a file when it closes queued its events into a small ring buffer that was drained only every two seconds, while one sampler tick alone closes several thousand `/proc` files — the kernel refused most events and those bytes stayed nameless for the trace's whole life: a process showed 146 KB written with a 3,6 KB file to show for it. The drain now runs four times a second (pruning keeps its own cadence), the buffer holds about 30 000 events, and a refusal increments a counter that is logged instead of vanishing, so a full buffer can be told apart from a file that has no path at all. The summary line also compared against the trace's own copy of the process counter, one sampling tick behind the Disk I/O block above it ("of 66,6 MB" printed under "Read bytes 67,2 MB"); a trace that covered the process's whole life now compares against that block's own totals. The totals still cover every byte the tracer counted — pipes, devices, unlinked inodes and rows a capacity limit dropped included — and the note states the unnamed remainder in both languages, clamped to the total it belongs to.
- **The Linux measurement limits are stated where the numbers appear.** The Network columns say the backend accounts TCP only, Disk active time says its value is estimated from block-layer bytes rather than measured service time, Handles says the number is the process' open file descriptors, and the Memory column names its RSS fallback per cell when the private working set could not be read. Windows and macOS read none of this.

## 0.1.36 - 2026-11-27

### New

- **Process Properties → I/O: a "Last I/O" column and a "Hide closed" toggle for the file list (Windows).** The file list keeps every file the process read or wrote since tracing began, including files it closed or deleted, so its totals stay the process's real file I/O. A list that had grown over hours gave no hint which rows were still active. "Last I/O" now shows how long ago the process last read or wrote each file ("4 s", "12 min", "3 h", "2 d"), and sorting by it puts the most recent first. "Hide closed" shows only files that are still open, without dropping the closed rows from the totals. The time comes from the per-file trace and can trail the real transfer by up to its one-second flush interval. Files with no measured transfer, and every row on Linux (whose eBPF counters carry no timestamp yet), show "—". The core service protocol is now version 14, so a GUI and a service from different builds report the broker as unavailable until both are updated.

### Fixed

- **GUI and Windows taskbar monitor keep refreshing under heavy RAM and CPU stress (Windows, Linux; D3D12, Vulkan, and CPU renderers):** fixed sampling, scheduling, and swapchain-timeout stalls that could leave the main window and Windows taskbar stats frozen until memory-stress workloads exited.
  - **Scheduling, EcoQoS, and visibility:** `surface_visibility_transition` now keeps `tm-engine` out of background mode whenever either the main window or the Windows taskbar monitor is visible. On Windows, `tm-app` and `taskman-service` opt out of Windows 11 Power Throttling (EcoQoS) and raise their UI, sampling (`tm-engine`), taskbar (`tm-taskbar`), and broker worker threads to `THREAD_PRIORITY_ABOVE_NORMAL` inside `ABOVE_NORMAL_PRIORITY_CLASS`. Hidden mode no longer calls `THREAD_MODE_BACKGROUND_BEGIN` (whose `MEMORY_PRIORITY_VERY_LOW` caused page eviction and trapped in-flight ticks on restore); instead it lowers `tm-engine` to `THREAD_PRIORITY_LOWEST` (base priority 8, equal to ordinary workloads) with normal memory priority and boosts it back out-of-band on reveal. Linux applies a best-effort `setpriority(PRIO_PROCESS, 0, -5)` when permitted by root or `RLIMIT_NICE`.
  - **Windows sampling hot path:** `pe_is_wow64` caches PE Machine header reads (and misses) instead of reopening protected/SYSTEM executables on disk every tick when the standby file cache is evicted; PDH wildcard collection (`AsyncPdhCollector` with 15 s staleness expiry to unavailable), SCM service-catalog enumeration (`service_catalog_cached` with staggered per-service config TTLs), UWP minimized-frame AUMID COM queries, and hung-window `SendMessageTimeoutW` probes all run on dedicated non-blocking background workers; redundant `sysinfo` per-process memory/IO calls are omitted in favor of `cpu_load`'s single handle-free `SystemProcessInformation` query; static OS/host strings are cached once; disk volume refreshes follow a 5 s TTL; per-PID attributes stagger across 10–15 s with cached command-line misses; and telemetry broker calls cap at 250 ms with a per-tick identity budget. Windows taskbar UIA stale-layout tolerance increases to 8 consecutive click-through failures (~28 s) so transient Explorer stalls under load do not blink the widget away.
  - **Linux sampling & core service:** `/proc/<pid>/smaps_rollup` PTE walks scale their immediate-rescan RSS delta to 5 % above 256 MiB, enforce a 25 ms per-tick local budget (120 ms per `ProcessTelemetry` batch in `taskman-service`), and back off slow PIDs (≥ 15 ms read) to a 60–69 s TTL while continuing to clamp displayed memory to live RSS; `ProcessTelemetry` uses a tighter 400 ms client deadline; `cached_elf_32bit` negative-caches unreadable images per process generation; static OS strings are cached once; and `Disks::refresh` runs on `DISK_TOPOLOGY_TTL` instead of per-second `statvfs` walks.
  - **D3D12 & Vulkan swapchain recovery:** `egui-wgpu` now schedules a bounded 50 ms retry repaint when `Surface::get_current_texture()` returns `CurrentSurfaceTexture::Timeout` (without waking `Occluded` windows), and `tm-engine` rate-limits slow-tick warnings to once per 10 s.

## 0.1.35 - 2026-11-27

### New

- **Release packages for Arch, Debian/Ubuntu and Fedora, named by distribution.** `python build.py` now writes `dist/taskman-v<version>-arch-x86_64.pkg.tar.zst` (the renamed pacman package), `dist/taskman-v<version>-debian-ubuntu-x86_64.deb` and `dist/taskman-v<version>-fedora-x86_64.rpm` (plus `-arm64` `.deb`/`.rpm` with `--all-targets`), built from the glibc binary with a pure-Python writer (`tools/distpkg.py`) so no `dpkg-deb`/`rpmbuild` is needed. All three install the payload `install-linux.sh --packaged` stages, so they cannot disagree with the tarball. `--no-distro-packages` skips the `.deb`/`.rpm`; the static musl fallback produces none because it cannot open a window.
- **Linux package upgrades now restart the GUI as well as the core service.** `install-linux.sh --post-install` (run by the pacman, `.deb` and `.rpm` scriptlets) and a tarball re-install relaunch every running TaskMan GUI as its own user, with its original arguments and display/session environment, right after `taskman-core.service` restarts, so an update never leaves the old binary on screen against the new broker. A GUI running as root, or one whose process cannot be inspected, is left alone with a warning.
- **Linux: Private working set (`Private_Clean + Private_Dirty`) for processes.** The Linux sampler now reads `/proc/<pid>/smaps_rollup` (`Private_Clean + Private_Dirty`) for non-zero-RSS processes — directly when readable and in batches via `taskman-core.service` (`PROTOCOL_VERSION` bumped to `4` with `TelemetryTarget::need_private_ws` / `ProcessTelemetryEntry::private_working_set_bytes`) for elevated or other-user processes — so the default **Memory** column, **Details → Memory (active private working set)**, **Shared working set** (`Working set − Private working set`), and **Process Properties → Private working set** match Windows semantics. When `smaps_rollup` is unreadable (for example when `taskman-core.service` is absent), `mem_bytes` falls back to RSS while `private_working_set_bytes` and `shared_working_set_bytes()` remain `None` (`—`) rather than fabricating `0 B`.
- **Linux: per-process per-file read and write I/O tracing.** Process Properties → I/O now displays measured per-file `Read`, `Written`, and `Total` bytes on Linux when `taskman-core.service` is active. The service parses `/sys/kernel/btf/vmlinux` at startup and attaches pure-Rust eBPF `fexit` trampolines to `vfs_read`, `vfs_write`, `vfs_readv`, and `vfs_writev` (requiring `CAP_BPF`, `CAP_PERFMON`, and the `bpf` syscall in `taskman-core.service`), plus a best-effort `fentry` probe on `filp_close` (`bpf_d_path`) so short-lived files closed between polls stay in the table as `(closed)` rows. Entries are keyed by `(start_boottime, tgid, s_dev, i_ino)` so a reused PID cannot inherit prior counts, and `PROTOCOL_VERSION` is bumped to `3` to carry the measured accounting state and counters for both the user's own and other users' processes. When the service is absent or eBPF is unavailable, rows fall back to open handles with `—`.
- **`taskman --selfcheck-icons` measures icon resolution headlessly.** Icon cost was the standing suspect behind the page slowdowns and the only part of the app nothing could measure without a GUI, because a row whose icon is still pending paints an empty cell. The new check takes one process snapshot, resolves the distinct image paths the pages ask for (through the same key rule, so it cannot drift), does a cold and a warm pass, and prints one JSON line with `keys`, `resolved`, `missing`, `cold_ms`, `warm_ms` and the p50/p95/max microseconds per key. It opens no window and needs no display, so it runs on a headless Linux box; the same measurement is available to the test suite as the ignored `bench_host_theme_icon_lookup`.
- **`python build.py` now ships the pacman package, on Windows too.** `dist/` carried only tarballs and installers, because the Arch step sat behind `--arch-package` and `makepkg` does not exist on a Windows host at all, so a plain release run could never produce `taskman-<version>-<rel>-x86_64.pkg.tar.zst`. Packaging now tries the Arch package every run: a native `makepkg` where one is installed, otherwise the first Arch WSL distro that has it (`TASKMAN_ARCH_WSL_DISTRO` names a distro instead of probing for one), with `PKGDEST` aimed at `dist/` and both paths translated by the distro's own `wslpath` rather than assuming `/mnt/c`. The `pkgver` and `.SRCINFO` checks run through that same host, so a stale description still fails before anything is packaged; the WSL route builds in `/var/tmp/taskman-arch` inside the distro, so a cold build neither lands gigabytes in the checkout nor depends on it being writable from there. A host with neither `makepkg` nor an Arch distro stays a logged skip and never a failed build, `--no-arch-package` skips the step deliberately, and `--no-package`/`--host-only` skip it with the rest.
- **`python build.py` on Linux and macOS now also builds the Windows installer.** A non-Windows host cross-compiles `x86_64-pc-windows-msvc` with `cargo-xwin` (lld-link plus the Microsoft CRT and SDK import libraries) and drops `taskman-v<version>-windows-x86_64.zip` and `taskman-v<version>-windows-x86_64-setup.exe` into `dist/` beside the Linux archive and pacman package. The binaries carry the same hardening (Control Flow Guard, CET compatibility) and the installer the same link properties (delay-loaded DLLs, static VC runtime, `requireAdministrator` manifest) as a Windows build, and the payload is embedded and verified by the host's own `taskman-payload`. `python tools/setup-windows-cross.py --accept-microsoft-license` prepares everything once inside the checkout (`.cross/`, gitignored: a private rustup with the matching toolchain, `cargo-xwin`, the Microsoft CRT/SDK cache), so nothing is written outside the project (the build's crate downloads land in `.cross/cargo-home` too); the build itself never installs a toolchain or downloads the Microsoft SDK. Without that toolchain the step is a logged skip with the command to run, never a failed build. `--host-only` and the new `--no-windows` leave it out, `--no-package` skips packaging, and `--require-all-targets` makes a skip fatal. `--check` now also type-checks `x86_64-pc-windows-msvc` where its std is installed, and finds installed targets in the sysroot when there is no rustup (a distribution's own `rust`).

### Improved

- **Linux: substantially lower CPU usage and memory footprint when active or hidden in the tray.**
  - `/proc/<pid>/smaps_rollup` private working set reads (and fallback `taskman-core.service` requests) now cache per process generation and rescan only when RSS moves by at least `64 KiB` or on a staggered `8–12 s` TTL, skipping hidden-to-tray ticks while clamping cached estimates against live RSS; `VmHWM` (`/proc/<pid>/status`) caches until RSS exceeds it or on a `5–9 s` TTL, `/proc/<pid>/cmdline` negative-caches transient empties with a short retry window, `/proc/<pid>/fd` `access()` checks only run when `PROCESS_NET` is demanded, kernel threads skip `cmdline`/`io`/ELF checks, disk list refreshes (`Disks::refresh`) match the 5 s topology TTL, DRM/NVML skips NVML probing on non-NVIDIA hosts, and per-PID `/proc` loops reuse stack paths and scratch buffers instead of allocating per process. Measured in headless sway (`1557x1016`) on a 140-process Ryzen desktop: `tm-engine` CPU dropped from ~12.4–13.0 % of a core to 3.2–3.6 %, and `--selfcheck` `sample_duration_ms` dropped from 125 ms to 23 ms.
  - At single-threaded startup on Linux (glibc), TaskMan configures `mallopt` (`M_ARENA_MAX=2`, `M_MMAP_THRESHOLD=64 KiB`, `M_TRIM_THRESHOLD=64 KiB`), disables transparent huge pages for its process (`PR_SET_THP_DISABLE`), and opts out of the implicit MangoHud Vulkan overlay (`DISABLE_MANGOHUD=1` unless `TASKMAN_ALLOW_MANGOHUD` is set) so inherited `MANGOHUD=1` no longer runs a polling thread in the background.
  - When hidden or minimized, the Linux `softbuffer` backend releases its shared-memory surface after the 15 s residency grace window (recreating it cleanly on restore), transient XDG icon directory listings and decoded RGBA buffers are cleared when the icon queue goes idle or enters the tray (`xdg_icons::shrink_transient_caches`), `epaint`'s font atlas width is capped at `2048` px instead of `16384` px (saving ~8–11 MB RSS/PSS on active windows), and `malloc_trim(0)` returns freed heap pages to the kernel.
- **Grayscale text keeps its weight in both directions, and Linux Fontconfig settings are respected.** When sub-pixel rendering is off (Linux `rgba=none`, Remote Desktop, portrait displays, GPUs without dual-source blending), glyph coverage now becomes alpha per text colour rather than per theme: light-on-dark text is lifted and dark-on-light text kept near native weight, so the Light theme's white toast text no longer gets the thinning meant for dark body text (it drew ~17 % lighter than plain coverage). The curve is applied by every renderer -- CPU, D3D12/Vulkan and OpenGL -- from one definition, and is calibrated against native DirectWrite grayscale text: `Sharp` keeps ~0.9 of native ink in both themes, `Standard` ~1.0. On Linux, `Sharp` respects Fontconfig `hintslight`/`hintnone` and an explicit `lcdfilter: default`; `hintmedium` now grid-fits fully, as FreeType's normal target does, instead of acting like `hintslight`. Faded ClearType text no longer has its solid interior boosted by the contrast curve on the CPU renderer, and italic/transformed ClearType text keeps upright weight there.
- **ClearType text weight is measured against native Windows text, and the GPU renderers match the CPU renderer.** A headless DirectWrite reference now pins the weight: `Sharp` keeps 0.89-0.93 of native DirectWrite ink at 100/125/150 % in both themes (thin and crisp by design; the Light theme used to be at ~0.83), `Standard` 0.98-1.13. `Sharp` uses FreeType's light LCD filter by default and no contrast boost, which keeps 1 px stems at 100 % from spilling into neighbours. On D3D12 and Vulkan the ClearType blend is calibrated to the CPU renderer's gamma model on both `Unorm` and sRGB surfaces, including the Light theme's white toast text (previously up to ~16 levels heavier on the GPU); a hardware suite measures it at a mean difference of about 1 level, with isolated pixels up to 7-8 levels where glyphs overlap or italics are sheared, which fixed-function blending cannot see. Instruction-hinted fonts (Segoe UI) are hinted for LCD output; autohinted Linux fonts keep the horizontal grid-fitting `Sharp` asks for.
- **Linux (Wayland): the CPU renderer repaints only what changed again.** Wayland's software surface swaps two buffers, so every buffer handed back is two frames old. The renderer treated that as "contents unknown" and redrew the whole window on every frame, including an idle telemetry tick that changed a single number. It now keeps a short record of which tiles each presented frame changed, and repaints exactly what the older buffer is missing. A test drives simulated 2- and 3-buffer swaps and requires every presented frame to match a full repaint pixel for pixel. Measured at 4K with 1.5× scaling: an idle Processes page went from 1.4 % to 0.3 % of a core on the UI thread, and a scripted scroll from 45 % to 29 %. Fragmented damage is repainted as its bounding box when that is cheaper. An unchanged frame is still committed on Wayland, so redraws stay paced by the compositor instead of spinning.
- **The CPU renderer draws a scrolling frame about 20 % faster.** Profiling a scripted scroll at 1.5× scale showed most of each frame going to wasted rasterizer work. Every triangle tested every pixel of its bounding box, so the dozens of overlapping triangles of a rounded shape tested the same pixels again and again. Every blended pixel and texture sample called the C library's `roundf`, because baseline x86-64 has no rounding instruction. And every anti-aliased edge merged into a batch with one textured shape did a full four-texel fetch of the atlas's white pixel. Each row now fills exactly its covered span, solved in closed form from the same integer edge equations, so the covered pixels are unchanged. Rounding and flooring use exact integer versions, and white-texel triangles are detected per triangle. Measured headlessly at 1650×1080: 8.8 → 7.0 ms of paint per scrolling frame. New tests pin the exactness against the per-pixel test and against libm.
- **Linux: the sampling engine costs half as much.** With the window idle, the once-a-second sample was the largest remaining cost, about 2.7 % of a core on a desktop with ~140 processes, nearly all of it kernel time spent in `/proc`. sysinfo listed and parsed every thread of every process just to count them. The thread count now comes from the process' own stat record, which the sample already reads. The GPU columns walked every descriptor of every process to find GPU device handles, even on the proprietary NVIDIA driver, whose handles carry no per-process statistics (NVML supplies those). That walk now runs only where a driver reports them, and is repeated only for processes whose descriptor count changed. Handle counts come from a single `stat` instead of listing each descriptor, and startup no longer reads every process' environment. Measured: 2.7 % → 1.3 % of a core, with each sample taking 10 ms instead of 24 ms. Handles are now also shown for other users' processes, where the kernel reports the count but refuses the listing.
- **`TASKMAN_SCROLL_PROBE=<seconds>` measures what scrolling and page switching cost.** It scrolls at a fixed 1,200 points per second, independent of frame rate, and walks the row-icon pages in turn. This works in a headless compositor, where synthetic pointer input never reaches the window. Read the per-thread CPU from `/proc/<pid>/task` alongside it. `--selfcheck-icons` now also lists `missing_keys`, the executables that paint the generic icon.
- **`build.py --check` gates the vendored forks on Linux too.** Without PowerShell the egui/winit fork gate was skipped; it now runs the same fmt/clippy/test steps from Python. The fork, workspace and Linux-only tests that had never run on a Linux host are fixed (toolchain lint drift in the fork, a racy socket test, a Windows-path test), and Windows-only dependencies are no longer linked into Linux builds.

### Fixed

- **Linux (Wayland): `--minimized-to-tray` autostart no longer leaves a ghost or brief taskbar entry.** When starting minimized to the tray, `winit`'s `Window::new` already sent the initial `wl_surface.commit()` and received a configure, which registers a configured `xdg_toplevel` on compositors such as KWin even before any buffer is attached; `Window::set_visible(false)` skipped unmapping because no frame had been presented yet, and KWin does not unmap a surface that never had a buffer attached. The bundled `winit` fork now sets `skip_taskbar` / `skip_switcher` via `org_kde_plasma_surface` before `Window::new`'s initial commit when `visible == false` (clearing both on `set_visible(true)`) and issues the null-buffer unmap commit whenever `!needs_initial_commit`.
- **Linux: `taskman-core.service` protocol version mismatch on install/upgrade and missing `.deb`/`.rpm` packages from `build.py` on Linux.** `packaging/linux/install-linux.sh` still hardcoded `PROTOCOL_VERSION=3` after `linux_core_service::PROTOCOL_VERSION` was bumped to `4`, causing `taskman-service` to exit with `protocol 3 is not supported (this build speaks 4)` on startup and hit `start-limit-hit`. `install-linux.sh` now defaults to `4`, queries `taskman-service --version` at install/post-install time when runnable, and a unit test (`install_script_protocol_version_matches_crate`) pins both in sync. `build.py` also now uses the native host glibc build when `target == host_target()` without `cross`/`cargo-zigbuild` (instead of falling back to headless musl), so `python build.py` on Linux produces `.deb` and `.rpm` packages in `dist/`.
- **macOS: memory column no longer mislabels RSS as Private working set or fabricates `0 B` for Shared working set.** `ProcessEntry` now tracks `private_working_set_bytes` separately from `mem_bytes` (`None` when unmeasured, such as on macOS or on Linux when `smaps_rollup` is unavailable), so `shared_working_set_bytes()` returns `None` (`—`) instead of `RSS - RSS = 0 B`, Process Properties omits the unmeasured "Private working set" row on macOS, and the macOS Processes tooltip and Details Memory column label report `Memory (RSS)`.
- **Process Properties → I/O file table sort caret:** replaced the Unicode `▲`/`▼` text characters and `✖` clear button glyph in `process_io.rs` with the vector `tablekit::caret` triangle and `×`, preventing placeholder square ("tofu") boxes on Linux fonts that lack those glyphs.
- **Linux: Chromium/Brave child processes no longer hide under `chrome_crashpad_handler` in Apps.** When a browser split its processes between an `app-*.scope` unit and an `app-*.service` unit whose oldest member was a `systemd --user`-reparented `chrome_crashpad_handler`, `merge_child_app_groups` only walked the parent chain of that single oldest member, failed to merge the `.service` unit into the browser's `.scope`, and left the browser's zygote/GPU/renderer processes grouped under `chrome_crashpad_handler` instead of the main browser row. `merge_child_app_groups` now inspects all `App` members of each group (with `is_plausible_parent` and transitive chain resolution), so the split unit merges into the main browser app group.
- **Linux (Wayland): window size and maximized state are now remembered across restarts.** On Wayland, `winit` does not support querying window coordinates, so `egui_winit` left `viewport().inner_rect` as `None`; `TaskManApp` read `window_size` only from `inner_rect`, and `ui_state::save` skipped writing `window-state.ini` whenever `position` was `None`. `TaskManApp` now falls back to `raw.screen_rect` for the window size when `inner_rect` is absent (while still ignoring minimized/maximized frames), and `ui_state::save` persists `maximized` even without a position. Window position itself cannot be saved or restored by a Wayland client under `xdg-shell` (compositor-managed, e.g. via KWin Window Rules matching `taskman`).
- **Linux: desktop foreground apps with clobbered environments and generic user services no longer fall into Unclassified.** Chromium and Electron apps (Brave, Antigravity, VS Code) overwrite `/proc/<pid>/environ` on startup, which caused the graphical-session check to miss them, split them across `app-*.scope` and `app-*.service` units, and drop their UI/renderer processes into Unclassified while only crashpad/extension helpers stayed in Apps. Clobbered or unreadable `app-*`/`snap.*` units now inherit confirmed unit or user-session graphical status (while keeping readable headless units in Background), child `app-*` units with the same executable merge under their parent app root, visible GUI `.desktop` apps in a graphical user session promote even outside `app-*` scopes, and non-app systemd user services in `app.slice` (`dconf-service`, `gnome-keyring-daemon`, `xdg-desktop-portal-gtk`) and `app-dbus\x2d:...` D-Bus daemon slices classify as Background instead of Unclassified or Apps.
- **Linux: elevated and non-dumpable processes report disk I/O, disk active time, and network stats when the core service is active.** The GUI client also reused a single-request socket after the broker closed it, failing every second request with `EPIPE` and triggering a 4-second cooldown. The client now opens a fresh socket per request matching the server contract, and a batched `ProcessTelemetry` broker request (`PROTOCOL_VERSION = 2`) supplies `/proc/<pid>/io` and `/proc/<pid>/fd` socket ownership for root and `PR_SET_DUMPABLE=0` processes while keeping them unavailable (`—`) when the service is absent or refuses.
- **Linux: Performance Disk and GPU graphs no longer have gaps after closing to tray.** While hidden to tray, `TelemetryDemand::hidden()` turned off `DISK_RATE` and `GPU_ADAPTER`, leaving Disk and GPU utilization/memory graphs unmeasured until restore. `LinuxCollector` now keeps `/proc/diskstats` and device-level DRM/NVML stats active alongside CPU, Memory, and Network while still pausing per-process GPU/disk/network walks. Restoring from tray also skips an immediate refresh when a sample was taken within the last 250 ms, preventing sub-jiffy `/proc/stat` reads that caused a 1-tick gap in per-core CPU graphs.
- **Linux: tray left-click reopens the window, and Wayland restores titlebar name and icon.** `StatusNotifierItem.ItemIsMenu` was `true`, which caused panels to open the context menu on left-click instead of activating/reopening the window; it is now `false` so left-click restores the window and right-click keeps the menu. On Wayland, unmapping the surface via a null buffer resets `xdg_toplevel` state, so reopening from tray left the window without its title or `app_id` (generic Wayland icon); `Window::set_visible(true)` now re-applies `app_id`, `title`, and size hints before the remap commit.
- **Linux: `--minimized-to-tray` no longer flashes a frame on WGPU/OpenGL.** On frame 1, `wgpu_integration` and `glow_integration` painted and presented before processing `ViewportCommand::Visible(false)`, which immediately mapped the Wayland surface for one frame. Both renderers now skip presenting frame 1 when the app explicitly requested `Visible(false)`.
- **Linux: fewer processes fall into Unclassified.** Systemd cgroup paths with `\xHH` hex escapes (such as `app-brave\x2dbrowser@....service` and `app-code\x2doss@....service`) and nested `.slice` units under `app.slice` were previously rejected as malformed, and kernel threads outside a 6-prefix allowlist (`idle_inject/*`, `irq/*`, `kswapd0`, etc.) were left `Unknown`. The cgroup parser now accepts valid `\xHH` escapes and `.slice` units, and `/proc/<pid>/stat` `PF_KTHREAD` flags classify all Linux kernel threads as System.
- **Performance and I/O graphs no longer show stacked transparent layers after a clock step.** When the system clock stepped backward (for example during an NTP correction shortly after boot), snapshots carried decreasing wall-clock timestamps, so the rolling window kept both pre-jump and post-jump samples and painted their translucent area fills and strokes on top of each other over the shared time span. Snapshot timestamps now advance from a monotonic epoch-anchored clock (`CLOCK_BOOTTIME` on Linux) so clock syncs never move history backward while suspend gaps still advance, and both `visible_window` and `ChartGeometry` stop at backward steps and trim overlapping runs so translucent fills never stack.
- **Process icons appear with their rows instead of up to a second later.** The icon workers finished their lookups within milliseconds but never woke the window, so a finished icon waited for the next unrelated repaint. On an idle window that is the next telemetry tick, so a freshly opened page, a new process or a scrolled-in row showed an empty icon cell for up to a second. The workers now request one repaint per batch of answers. A new snapshot also starts the lookups for every executable it contains, plus the platform's default icon, the moment it arrives, so switching pages finds the icons already resolved. A regression test fails without the wake-up.
- **Linux: per-process network, GPU and disk activity.** The Network, GPU, GPU engine, dedicated/shared GPU memory and Disk active time columns read "—" for every Linux process. Network now comes from the kernel's per-socket TCP byte counters (`sock_diag`, no root or tracing; UDP/QUIC traffic is not attributable this way), which also gives App history its network bytes. GPU use comes from NVML on the proprietary NVIDIA driver and from DRM `fdinfo` on amdgpu/i915/xe/nouveau and other open drivers, and the GPU page now draws per-engine graphs (3D, Video Encode/Decode, Copy) on Linux too. Disk active time is the drive's measured busy time shared out by each process' block I/O, against the bytes the drives themselves moved, so I/O of processes TaskMan cannot read is never credited to the ones it can.
- **Linux: close to tray and start minimized work on Wayland.** Closing with "close to tray" quit the program, and the autostart entry opened the window, because Wayland had no way to hide a window. The bundled winit now unmaps the window (and maps it again from the tray, or when TaskMan is launched a second time), so both behave as on Windows and X11.
- **Linux: Details shows Platform, I/O and fault columns.** Platform (32/64-bit from the executable), I/O operations, page faults and hard faults per second are filled; the Windows-only UAC virtualization column is hidden by default.
- **Linux: scrolling and dragging no longer burn a CPU core.** After asking for a redraw the event loop polled instead of waiting, and on Wayland a redraw is held until the compositor's next frame, so every scroll, scrollbar drag or animation spun one core at 100 % on both the CPU and the Vulkan renderer. The CPU renderer also did not tie its presents to the compositor's frame clock, so a drag repainted once per mouse event instead of once per display frame. Measured: continuous repainting went from 100 % to about 20 % of one core at the display rate.
- **Linux: icons for (almost) every process.** Breeze and Adwaita ship their icons, including the generic application icon, only as SVG, which TaskMan could not draw, so most rows on KDE had no icon at all or one that appeared late. SVG/SVGZ icons are now rendered.
- **Linux: process icons appear at once and stop burning CPU while they do.** The icon resolver answered every question with a live filesystem probe: against a stock Arch theme tree one icon name that no theme ships cost about 12,300 `stat`/`open` calls and 1,400 directory reads, and because a miss was never remembered the cache's 30 s retry walked the whole theme chain again for every icon-less process — which is the CPU spike that stopped only once every icon was loaded, and the reason scrolling (which brings new executables into view) kept triggering it. Directories are now read once into a time-bounded listing cache, so a warm lookup performs no filesystem work at all; the ~670 directories `hicolor` declares but does not install are pruned once per theme instead of being walked per lookup; and a miss is remembered for the same 30 s window the cache retries on, so an icon installed later still appears. On top of that the pages hand their icon keys to the cache when their row model is rebuilt instead of waiting for the first paint, so rows show their real icon on the first frame rather than filling in one at a time, the extraction now runs on three threads where the work is pure CPU (Linux decode/rasterize; Windows keeps one, its shell extraction is serialized) so a full page's images arrive together instead of one at a time, the texture cache evicts in one batch instead of re-sorting its whole map per insert, its failure retry backs off from 30 s to 30 min instead of re-extracting every icon-less row forever, and `taskman --selfcheck-icons` prints one JSON line with cold/warm per-key timings so the cost can be measured on a headless machine. With `TASKMAN_INPUT_STATS=1` the frame summary also reports the icon cache's counters.
- **Linux: full process names.** Names were cut to the kernel's 15 characters ("DiscoverNotifie", "plasma-browser-"); they are now taken from the executable or command line.
- **Linux: disks are physical drives, and no longer show bogus activity.** Each mounted partition was listed as its own disk and repeated its whole drive's counters, so one busy NVMe drive looked like several busy SSDs, and RAID members never appeared. The Performance page now lists each physical drive ("Disk 0 (nvme0n1)") with its model, type, mounted volumes and average response time; md/dm volumes count on the drives beneath them, and USB drives are labelled USB.
- **Linux: CPU base speed and virtualization.** Base speed read 0 on AMD (amd-pstate) systems; it now falls back to the firmware's CPPC nominal clock. Virtualization reads Enabled when VT-x/AMD-V is available.
- **Linux: memory page.** Swap now shows usage against its size instead of a bare "0 B", and the memory composition bar (In use / Modified / Standby / Free) is drawn on Linux, counting block-device buffers as cache.
- **Linux: Services show PID and description.** Every service had an empty PID and Description; both are filled, along with the unit's enablement state and account.
- **Linux: one Users row per login.** systemd's per-user service manager was listed as a second session of the same user with no processes, while most of the user's processes (everything started through systemd) counted towards no session. The manager session is hidden and its processes count towards the user's login. Session state and logon time were never read at all, because current `loginctl` ignores a comma-separated property list.
- **Linux: the GPU page no longer shows a permanently empty shared-memory chart** on drivers that expose no shared pool (the proprietary NVIDIA driver); amdgpu/Intel keep their GTT-based reading.
- **Linux: Settings reflects the installed service.** With the TaskMan service running, Settings still said privileged actions "may be limited"; it now names the service and its state.
- **A busy build no longer splits across two Processes sections.** A windowless helper of an app that used at least 1 % CPU and ran a different executable was lifted out of the app into Background processes, together with its own children but not its parent — so a `cargo.exe` started from an editor's terminal stayed in the editor's tree while its busy `rustc.exe` children appeared under Background, and rows jumped between the two sections whenever a compiler crossed the threshold. The rule predates the nested app trees and was there to keep busy tools visible; an expanded app row now shows its whole subtree with the same parent links as the Details tree, and the app row's totals already include the tool's load, so the helpers stay where they belong. Background "Name (N)" family rows still keep a busy different-image helper out of the collapsed group.

## 0.1.34 - 2026-11-26

### New

- **Linux elevated background service:** a new `taskman-core.service` systemd unit runs `taskman-service` as root and owns only a fixed allowlist of privileged work: ending a process (optionally its whole tree), suspend/resume, priority, CPU affinity and systemd service control, plus the process evidence `/proc` withholds from other users — the module map, threads, socket endpoints, per-file rows and credential/namespace/cgroup hardening — and the root sensor snapshot. The GUI stays an ordinary user process: it asks the broker only after its own token is denied, an explicit refusal is final and never becomes an elevation prompt, and an action that may already have run (a delivered action, a partially delivered tree kill) is never repeated under another token. Peers are authenticated from the kernel's own socket credentials against a root-owned manifest, and the client binary by its executable's device/inode rather than its path, because a path can be aliased by a bind mount in the caller's mount namespace. One request per connection, bounded frames, two workers and typed refusals keep the control plane finite, and a refusal is written and the request drained before the connection closes, so a client sees an answer instead of a reset.
- **Linux system tray icon:** TaskMan registers a StatusNotifierItem on the session bus (KDE, and GNOME with the AppIndicator extension) with a real menu — Open, Settings, Exit — and a left click that brings the window back, so closing to the tray and starting minimized now exist on Linux as they do on Windows. The window is hidden only once the icon is actually registered; if the panel restarts, the item re-registers and, when it cannot, a window that had been hidden is restored instead of being left unreachable. A Wayland session, where showing and hiding a window is a no-op, refuses to hide at all rather than claiming the window is in the tray.
- **NVIDIA graphics telemetry on Linux:** the GPU page reads NVML for NVIDIA adapters whose driver publishes no utilization, VRAM use or temperature in sysfs, so load, dedicated memory, die and memory temperatures, fan, power, clocks and PCIe link appear instead of unavailable. NVML is loaded dynamically, so the build needs no NVIDIA library, and the root service serves the same readings when the current user may not open the driver's device nodes. Without a usable NVML — including the static musl artifact, which has no dynamic loader — the fields stay unavailable rather than zero.
- **Full Linux sensor polling:** every hwmon chip is polled for temperature, fan, voltage, current, power, energy and humidity inputs with their labels, limits and alarm flags, alongside the thermal zones, the RAPL package and subzone energy counters (with the counter's wrapping range) and the NVML readings above. Every value is range-checked against the driver's sentinels, so a sensor with no valid sample reads unavailable instead of a plausible number, and the service answers from one cached snapshot so a GUI refresh burst cannot become a poll burst.
- **One-command Linux install and an Arch package:** `install-linux.sh` installs the GUI and the daemon into a root-owned directory, the unit, the root-owned authorization manifest (the invoking user, with an existing policy extended rather than replaced), the desktop entry, a scalable icon and AppStream metadata, then enables and starts the service; `--uninstall`, `--dev`, `--root` staging and `--post-install` scriptlet modes are supported. `packaging/arch` produces the same layout with `makepkg` by running that installer into `$pkgdir`, and its scriptlet enables the unit and refreshes the desktop and icon caches after pacman writes the files; the authorization manifest is a `backup` file, so an upgrade keeps the users it already lists. The Linux release artifact now carries the daemon, the unit, the manifest template, the desktop/icon/AppStream files and the installer, and `build.py --arch-package` builds the Arch package when `makepkg` is available.
- **Per-file read and written bytes:** the I/O page of Process Properties shows how many bytes a process read from and wrote to each open file, measured by a kernel file-I/O trace: every read and write request names its process and file object, and its completion reports the bytes it actually moved, which are summed per process and file. Files the process opened before the trace started are named from the system handle table, so a long-running process's database, log or image file gets its numbers too, and a file the process opened, read or wrote and closed again (a config reread every few seconds, an open-append-close log) stays in the table as a "(closed)" row with its bytes instead of vanishing into the total. The counts are logical requests the process completed since the trace started — cache flushes, the lazy writer and page faults are not counted twice — and a file the trace knows to be open with no transfer reads "0 B". The trace runs for the whole life of its host — the elevated service from its start, or an elevated GUI without the service from the GUI's start — instead of only while the page is open, so a process started after it has its entire life counted (the page says "since process start"), and an older one is counted from when tracing began. A process's exit ends its accounting at once, so a reused process ID never inherits another process's files. An unelevated process without the service still reports per-file accounting as unavailable, so without elevation the numbers are absent rather than zero. Linux reports per-file rows from `/proc/<pid>/fdinfo` (size, offset, access) and keeps the per-file byte counts unavailable, because that kernel publishes no per-file byte accounting; another user's process gets the same rows through the core service.
- **`--selfcheck` reports whether the per-file file trace is alive.** The headless JSON summary gained a `file_io` block for the sampled process: the accounting state (`unavailable`, `undelivered`, `undecodable` or `measured`), how long accounting has been running, and the session's loss and cap counters — events ETW reports as dropped, unnamed file creates, paths dropped at a capacity limit and file names cleared from the trace's map. A run without a GUI can now tell a trace that started and delivered nothing from one that measured nothing, instead of comparing two runs that both printed dashes. The check starts the session, creates, writes, flushes, reads back and deletes a temporary file of its own in the data directory, and then polls the sample until it stops saying `undelivered` and shows the check's own bytes, or three seconds pass — so the verdict comes from a session that had I/O to deliver and time to deliver it, not from a sample taken four milliseconds after the start. `waited_ms` states that wait (a short one cannot be read as a verdict), `decoded_bytes` reports the bytes the trace decoded for the process and is `null` rather than `0` unless the state is measured, and `own_io_error` is non-null when the check's own file I/O failed, which makes a silent trace its fault rather than the trace's. A question that could not be asked reports `null`, and an unqueried counter stays `null` rather than becoming a zero.

### Improved

- **The I/O page says which per-file byte state the table is in.** Process Properties → I/O prints one dim line above the file table for every state but "measured", and each state says something different: no trace is running (needs administrator rights or the installed service), a trace is running but has delivered no file event yet, or file events arrived but could not be decoded. Before, only the missing-trace case was explained, so a trace that started and delivered nothing looked exactly like a working session on a quiet process — a column of "—" with no explanation. Non-zero loss and cap counters (events ETW dropped, paths dropped at a capacity limit, file names cleared from the trace's map) are appended to the same line, so a lossy or capped session is visible rather than passing its numbers off as complete. The line still stays off while a row carries a count and on a platform where elevation is not the remedy, so it never contradicts a measurement already on screen. A row without a record still shows "—", and a measured zero still shows "0 B".
- **The I/O page says how much of a process's I/O went to files.** The graphs count every read and write the process makes — files, but also pipes, devices and the network — while the file table can only show files, so a service that talks to its GUI over a pipe showed busy graphs above a table of zeros. A line above the table now compares the two over exactly the traced window, e.g. "Since process start: files got 19 B of 19 B read and 19 B of 38 B written, the rest went to pipes, devices or the network". A file reached through an inherited or duplicated handle (a parent's redirected output written by its child) is now counted for every process that writes to it, and a long-running process keeps counting new files by folding its oldest closed ones into the remainder instead of stopping at its path limit. The always-on trace costs about 0.2% of one core on an idle desktop, measured in the CPU cycles of the threads involved.
- **Process lists stop rebuilding paint inputs they never read.** The Processes list laid out every visible row's name text on every repaint only to answer a tooltip, and cloned each row's tooltip string even when a higher-precedence tip won; the name is measured only under the pointer now and the tip is borrowed. The file-I/O summary moved into one predicate so a measured-zero list, an all-unknown list and a half-measured list each have a test.
- **Table guides are one crisp physical pixel from header to body.** Column dividers and the header separators now snap to a pixel centre and use a 1-physical-pixel stroke, so the guides match at any DPI or UI zoom instead of smearing across two pixels (and falling below one when zoomed out).
- **The settings INI is parsed once per start.** The usability check and the field mapping shared one read and one parse instead of reading a file of up to 4 MiB twice.
- **Linux session listings resolve `loginctl` once per page.** `show-session` reuses the already policy-checked path instead of re-canonicalizing and re-statting every ancestor for each row.
- **Typography hierarchy, variable-font optical sizing, and taskbar monitor digits.** On Windows 11, the single loaded `SegUIVar.ttf` buffer now backs `Proportional` (`wght 400, opsz 10.5`), `semibold` (`wght 600, opsz 10.5`), `display` (`wght 400, opsz 36`), and `small` (`wght 400, opsz 8`) with zero extra disk reads or byte duplication (falling back to static Semibold/Bold faces on Windows 10, Linux, and macOS). Tab titles, dialog headings, Process I/O headers and totals, shortcut keys, and the installer hero now render in real Semibold instead of no-op `.strong()`, Performance KPI readouts use the Display optical size, thread start addresses use monospace, and the taskbar monitor applies OpenType tabular figures (`tnum`) with DirectWrite `NATURAL_SYMMETRIC` rendering and un-clamped user contrast (with `Segoe UI Variable Small` added to Settings).
- **Lower font/atlas RAM and single-pass widget text layout.** `epaint` pools per-face rasterization scratch buffers (`GlyphScratch`) across glyphs; `egui-wgpu` no longer keeps a permanent duplicate CPU copy of the font atlas in `TextureSnapshots` (replaying live from `Context::fonts` on resume); `tm-ui` caches system font bytes in process memory so `fonts::reapply` never re-reads disk, skips loading unused `segoeuib.ttf` when `SegUIVar.ttf` is present, drops a replaced bundled face from the family its system replacement serves (`Ubuntu-Light` from `Proportional`, `Hack` from `Monospace`; `Ubuntu-Light` stays where `epaint` lists it as the monospace maths and symbol fallback). `TmTable`, context menus, chart hover readouts, and custom checkboxes now reuse one `Arc<Galley>` for measurement and painting, and table column dividers snap to 1 physical pixel.
- **Process lists no longer re-derive their paint inputs on every frame.** Processes and Details rebuilt model-derived values on each repaint, which on the CPU renderer is real cost per wheel step: row icons were resolved once per visible row per frame through the icon cache (which drains results, takes two or three locks and does two hash lookups, plus a second full lookup for the default icon), the selectable-row index was rebuilt over the whole model plus two more model scans, every numeric cell was re-formatted into a fresh `String`, and Details laid out every visible text cell only to answer a hover tooltip it then discarded unless the pointer was inside that cell. A per-frame icon memo now resolves each distinct image once (allocation-free on a hit; the memo is rebuilt per frame, so a cached "no icon yet" cannot outlive the frame), the selectable index is built with the row model and invalidated through `view_generation`, numeric cell text is built with the row model, and Details measures only the cell under the pointer through an unmeasured paint path with byte-identical output. `TASKMAN_INPUT_STATS=1` now also reports `model_rebuilds`, `icon_lookups`, `icon_memo_hits` and `text_measures` for the pages that report them, so the effect is measurable instead of assumed.
- **Linux icon resolution stops repeating its disk work for every process row.** Resolving an app's icon re-read and re-parsed the theme's `index.theme`, re-listed its size directories and decoded the same PNG once per executable that used it, so a startup burst of rows paid the same walk again for every Chrome/Electron helper, every launcher entry and every repeated image. A theme's layout is now parsed once, an icon name's file and its decoded pixels are remembered (small bounded caches that store successful answers only, so a failed lookup stays retryable and a miss never becomes a fabricated icon), so each distinct icon costs one lookup and one decode per run.

### Fixed

- **Taskbar stats no longer leave a strip of taskbar clickable above and below them.** The widget's box was its content plus at most 4 DIP of its own padding, capped again at the bar minus 4 DIP and centred in the bar, and its DIP height and its pixel height were rounded separately — so the bar always kept at least 2 DIP of itself on each side of the widget (2 px at 100 % scaling, 2.5 px at 125 %, 5 px at 250 %), and more whenever the content was shorter than the bar. A click within a few pixels of the bar's top or bottom edge therefore went to the taskbar instead of the widget, and a left or right bar had the same dead band along its inner edge. The box now takes its cross-axis extent from the taskbar itself in device pixels — exactly the bar's height on a top or bottom bar, exactly its width on a left or right one — and derives the DIP space it draws in from that same number, so the window, the rows and the near-transparent hit area are one box at every scaling (100–250 %, per monitor) and every bar size from a 24 px compact bar to a 75 px one. A box that does not fill the bar's cross axis is now refused by placement and hidden rather than presented short, with a rate-limited diagnostic, and a bar too short for even the smallest font scales the row rhythm into the box instead of drawing past it. Because the box is now the bar's full height, the taskbar's own drag-resize edge is covered across the widget's span on Windows 10, where the bar can be dragged taller.
- **The value band's column separators are one physical pixel wide, on a pixel centre.** Inside the numeric columns the heat band paints over the row's dividers with its own separators, and those were still a point wide and centred on the fractional boundary a sum of column widths really produces — so at any scaling other than 100 % the numeric block kept the 2 px smudge, and its seams did not line up with the guides above them in the header or beside them in the text columns.
- **A sample stamped outside a graph's window is a gap, and the readout never names one.** The graphs anchor their axis to the newest *arrival*, not to the largest timestamp, so a wall clock that jumps forward and is later corrected (NTP, a resume) leaves samples already buffered stamped past the right edge of the window. The line, the hover marker and the readout now follow one rule: the axis refuses such a sample, so it is a gap and never a point pinned onto the edge. Before, the polyline pinned it — a lone dot of stale data beside the live curve, or a stroke joining the in-window sample before it across time nobody measured — and the hover readout could still select one, reporting a seconds-old value with its age saturated to "Now" and its marker standing on the newest sample it was not describing. The readout now resolves whatever the pointer (or a pin) picked to the nearest sample the chart actually draws, and stays silent when there is none. The keyboard cursor is clamped the same way: `Home` used to walk onto the lead-in sample from before the window, whose marker was painted outside the chart entirely, leaving a value and age with no marker anywhere.
- **The Network column no longer reports a measured zero when its trace starts or restarts.** A request that had to start the broker's network session (or replace one that died) answered from a session that had delivered no event yet, and the GUI cannot tell "this session measured nothing" from "this session has delivered nothing": every process showed a measured 0 B/s and a zeroed byte total for that tick. Such an answer is now unknown, so the tick in which the session starts — including the first tick that shows the column, whose own probe is what starts it — reports the Network column as unavailable: every cell reads `—` instead of an idle machine, exactly as the disk counters already do, and the next request measures the session that is now running.
- **A long file list no longer disappears because of its own remainder.** The broker trims a per-file list to fit one response and charges the dropped rows' bytes to the "omitted" remainder, but it measured the list before those bytes were charged — so the remainder's digits could push the trimmed list back over the limit, and the request failed instead of answering, losing the whole table exactly for the process with the most open files. The trim now gives rows back until the measured length really fits, and only a snapshot that cannot fit even with no rows fails.
- **Disk counters no longer lose the window a size cap refused.** The per-process disk numbers are a drained interval: when a window exceeded the response caps the drained records were discarded, so the next window's shares were computed without that work and the columns undercounted silently once. A refused window is now held and measured together with the next one; the refused tick still reports the columns as unavailable rather than the rows that happen to fit.
- **A broker refusal is no longer answered by measuring locally.** The per-file I/O request was the one call that treated an explicit service rejection as permission to fall back to this process's own token, and that fallback now also starts the per-file trace — so an elevated GUI whose broker declined the request would host a second machine-wide session to work around the decision. The rejection is reported instead, as every other request already did.

- **The kernel's own pseudo-processes stay in the Windows-processes group.** The category rework asked the publisher test for ownership evidence on `Registry`, `Memory Compression` and `Secure System`; their identity is a bare kernel name rather than a path under `%SystemRoot%`, so the test answered "there is a file and it is not ours" and all three silently dropped out of the Windows-processes group into Background. Their ownership is reported as unknown again — which is what the name rule reads as kernel evidence — while a real image that merely borrowed one of those names is still rejected.
- **Linux keeps a machine-wide CPU reading when one core cannot be measured.** A core whose counters reset, or simply did not move inside the window, made the whole `/proc/stat` sample unusable — the Performance CPU card went blank and every process' CPU percentage with it, because that percentage is the process delta divided by the machine capacity carried by the same sample. The machine reading now stands on its own and only the per-core split is reported as unavailable. A `cpuN` line that this build cannot read completely is no longer filled in with zeroes either: a truncated line used to report a machine that spent the whole window in user time, and now leaves the window unmeasured.
- **Linux disk, connection and file-I/O probes report "unavailable" instead of a measurement nobody made.** A `/proc/diskstats` counter that would not parse became a measured `0` and then the next window's baseline, so the following tick reported the device's whole lifetime of traffic; such a row is dropped now. A device that reappeared under the same name with restarted counters (a re-created `dm-N`, a controller reset) no longer publishes one interval of measured zero activity. A process whose `/proc/<pid>/net` tables could not be opened no longer renders as "no connections", and a socket that was created but never connected (`TCP_CLOSE`, peer `0.0.0.0:0`) is listed with an empty peer instead of being dropped. Process Properties → I/O also reads a process that started inside the current sampling tick: its handle walk is bracketed by the same creation-tick check the module, thread and connection reads use, instead of failing with "process creation identity unavailable".
- **The Run dialog keeps a backslash inside double quotes.** The shell-free splitter dropped the backslash before *every* character between `"…"`, so `grep "\."` was launched as `grep .` (matching any byte), `printf "a\n"` as `printf an`, and a `sed "s/\./\//g"` expression lost both escapes. Only `$`, a backtick, `"` and `\` still escape there — the characters POSIX keeps special — and a backslash-newline is the line continuation it is meant to be; everything else is now passed through literally.
- **A failed `fc-match` is no longer memoized as Linux's text policy.** The startup text-policy query cached whatever the helper returned, including the fallback it returns when the helper could not be run at all — fontconfig installed after first use, a stalled autostart mount, or the 750 ms deadline lost to a first-run font cache build — so that fallback became the process-wide answer for good. Only a measured answer is remembered now. The query still runs once per process, so a helper that fails at startup leaves text rendering at its grayscale defaults for that run; the difference is that a failure is no longer recorded as the desktop's setting.
- **Icon names can no longer reach outside the icon theme's directories.** An `Icon=` value or `Inherits=` entry is joined onto every icon dir, and a relative `../..` component resolved outside them, so an unrelated file could be read and painted as an application's icon. A themed name (and a theme name) must now be a single path component, and a theme's declared `Directories=`/`ScaledDirectories=` entry must stay inside its own theme; the absolute-path form the spec allows is unchanged.
- **A mixed-case executable gets its themed icon back.** The basename used to fall back to the icon theme was lowercased, which is right for the case-insensitive `.desktop` index but wrong for the file name it then probed: on Linux's case-sensitive filesystems `MyApp` looked for `myapp.png` and missed the theme's `MyApp.png`. The index lookup still lowercases; the fallback keeps the case it has.
- **An empty `Icon=` no longer hides another entry's icon.** A `.desktop` file declaring `Icon=` with no value was indexed as the empty string for its own id and for every executable it names, and since the first entry inserted wins, a later (or higher-precedence) file with a real icon never applied — the row fell back to the generic glyph. Empty values are not indexed any more, matching what the direct `.desktop` path already did.
- **`Exec=env VAR=/path/bin app` names `app`, not `lib`.** The env-assignment test looked for a slash anywhere in the token, so an assignment whose *value* is a path was read as the executable and the entry claimed an icon for a binary named after the value's last component. Only the assignment's name is examined now.
- **Equal-distance icon sizes prefer the sharper asset.** A 32 px target with both `16x16` and `48x48` available picked the 16 px file and upscaled it 2×, because the last tie-break was the path; the larger pixel size now wins, so the icon is scaled down instead. Sibling `applications/` subdirectories are also scanned in name order, like the files inside one directory, instead of the last one winning.
- **Linux explains and names a USB network adapter.** A USB NIC's `device` link names its `usb_interface`, where no `product`/`manufacturer` file exists, so the description always fell through to the raw id pair (`0b95/1790/100`); the parent `usb_device` is consulted now, and only when `idVendor` proves it is one.
- **Two GPUs on different PCI domains no longer share one name.** The join key for `/proc/driver/nvidia/gpus` dropped the domain, folding `0000:03:00.0` and `0001:03:00.0` onto one key, so one card's model labelled both. Both sides of the join carry the domain, so it stays in the key.
- **macOS refuses to signal TaskMan itself or the init process.** Ending the process selected as TaskMan stopped the app from inside its own action, and `SIGTERM` to `launchd` (pid 1) takes the machine into a restart — both of which the Linux backend already refuses. Signals and priority changes now reject both targets, an unknown priority class is refused instead of being applied as nice 10, and a stale pid is reported as gone rather than as "permission denied".
- **A D3D12 window hidden for more than ten seconds comes back faster.** Past the hidden grace period the renderer releases its device, and the restore rebuilt it by enumerating every graphics adapter again — wgpu opens a D3D12 device on each one, the WARP software rasterizer and any second GPU included — which logged 240–430 ms against ~36 ms for the pipelines, all before the window could show. The release now keeps only the adapter that was already selected, so the restore re-opens that one directly; the wgpu device, descriptor heaps, allocator blocks, pipelines, textures and swapchain are still released as before. An adapter that can no longer open a device (driver update, device removed) or cannot present to the window is dropped and the full selection runs. Each re-create logs `wgpu device re-created in <n> ms from the retained adapter` (or `from the adapter enumeration`).
- **Per-file byte counts now actually arrive.** Every earlier subscription delivered nothing the decoder could use, so the page read "a trace is running but has not delivered a file event yet" forever. Measured live: the kernel's file-I/O flag and the SystemIo FILE keyword deliver only request completions, never a read or write request, and the decoder filtered on the manifest provider's event ids (12–16) where the kernel's records carry opcodes 64–68, so even arriving requests were discarded. The trace now asks for the request family and its completions on a private system logger (the global NT Kernel Logger is only a fallback, and another tool owning it is still reported by name), decodes the version-3 layouts the kernel writes, and counts a transfer when it completes: a write the file-system filter refuses on the fast path and then retries is counted once instead of twice, a read at end of file counts what it got, and paging I/O no longer doubles cached writes. An elevated end-to-end test now checks exact byte counts for a file opened before and one opened after the trace started.
- **Per-file byte counts survive two spellings of one path, 32-bit processes and long file lists.** A file opened as `C:\Windows\...` and again as `c:\windows\...` produced two trace buckets for one row and the second replaced the first, so the row under-reported while nothing else absorbed the difference; the buckets now add into the row. A 32-bit process's records were decoded four bytes narrow because the record header carries the CALLER's pointer width while the payload is written by the kernel, which left every row "—" on such a process while the session reported itself measured. A process that reused a retired pid inherited the previous process's paths. A file-I/O snapshot of very long paths overflowed the response cap and the whole list was reported as unavailable instead of being trimmed into the omitted remainder, and the trace now reports the names it had to drop, the opens it could not name and the paths it could not track so a "—" row explains itself.
- **An empty file table no longer claims the process did no file I/O.** Process Properties → I/O printed "No file activity detected for this process" whenever the file list came back empty, which on an unelevated GUI with no service is the everyday case — no per-file trace exists there, so the sentence was a definite negative about file I/O nothing had measured, and the state line above the table never ran. The empty list now names the state instead (no trace, nothing delivered yet, records that did not decode, or another application owning the NT Kernel Logger) and keeps the plain "no file activity" only where an empty list really is the answer: a handle enumeration that covered the table together with a trace that measured the process, or a platform like Linux, which has no per-file source at all and whose file list is the whole feature. "No matches for the current search" is claimed only over a list that had candidates, never over a process with no rows to filter, and a list that could not be enumerated still reads "File information unavailable" instead — the search box is never blamed for a gap the enumeration caused. A list trimmed to the 4096-row retention cap keeps that same "unavailable" note for as long as the page is open: before, the note was written into the snapshot's accounting, which the next poll replaced, so a trimmed list read as complete again one frame later.
- **Process Properties no longer reports its open-file list as unavailable for every process.** The handle enumeration cleared its completeness flag for any handle Windows would not let us duplicate or describe — and every real process holds protected objects — while the I/O page renders its list only when that flag is set, so the page showed "File information unavailable" everywhere. The flag now describes the enumeration itself (the whole handle table was covered); handles that could not be inspected are counted and logged instead, and files that were found keep their names, sizes, handles and access.
- **Unreported memory no longer renders as a measured zero.** The Processes and Users memory column, the Performance memory card and page header, the memory sparkline, the Committed chart and the Committed/Commit-limit/Cached/Pool rows printed a measured-looking zero when the platform reported no total; they now render `—`, a graph gap or a dropped row, a measured zero still shows, and `--selfcheck` reports `null` for an unmeasured memory figure. In that same state the memory page's In-use chart, its In-use readout and its Total/Available rows follow the header instead of stating `0 B` under a `—` title. The same rule now governs the Process Properties file totals, which printed a partial sum as the process's traffic.
- **A thread whose start time the platform cannot report keeps its measured CPU.** The Threads tracker dropped its history when either side's creation time was unknown, so on a host that never reports one (a protected Windows thread, a Linux kernel without `btime`) every tick started over: per-thread CPU read "—" forever and every row re-entered "observing" instead of settling. Two unknown start times are now treated as an unchanged identity, while a start time that appears or is lost still starts a fresh history.
- **The Services, Startup and Users pages state why they are unavailable.** Their "unavailable" banners ended in a bare colon because the message had no placeholder for the platform's error, so the reason the page had just formatted was thrown away; the reason is now part of the line, and the Services page reads a plain "Unavailable" where the platform has no service concept at all instead of claiming a failure. The German "status of elevated privileges unknown" string was also doubly encoded and read "erhÃ¶hten" instead of "erhöhten".
- **App history and Startup impact no longer let a contentless store replace the recovery copy.** A whitespace-only or NUL-filled `app-history.json` or `startup-impact.json` was renamed over the `.bad` copy an earlier failure had kept; both loaders now remove such a file where it lies and leave that copy byte-identical.
- **Win32 presentation-gate logs report the cloak DWM actually holds.** The install and hold diagnostics logged "holding the window cloaked" or "cloak refused" from a boolean that folds every cloaking party together, so a shell cloak next to a refused `DwmSetWindowAttribute` produced two contradicting lines, and an unreadable state was reported as refused. The gate logs the raw `DWMWA_CLOAKED` mask instead (`None` unreadable, `0` nothing cloaks the window), and it still fails closed.
- **Process Properties no longer hides another process's open files.** The pre-copy `GetFileType` probe asked the *calling* process's handle table about the *target's* handle value, so a foreign process's files were skipped unless a local handle at the same value happened to be a disk file — and the walk still reported itself complete, which zeroed the rows. The probe now runs only when the enumerated process is this one, the snapshot records are read unaligned out of their byte buffer, and completeness stays honest for foreign processes.
- **Taskbar monitor teardown and bitmap failures.** A refused `CreateDIBSection` leaked its device context every tick, a refused `SelectObject` was reported as success and would have composited nothing, and the window's user-data pointer was cleared only after `DestroyWindow` — and, on one path, into a dead handle — while the state was already freed. The clear now happens while the window is alive, the free only after the destroy, and a refused destroy is logged.
- **Always-on-top no longer loses one of its two hooks.** `install_strict_topmost_hooks` returned as soon as either WinEvent hook was stored, so a first success followed by a failure dropped `EVENT_OBJECT_SHOW` or `EVENT_SYSTEM_FOREGROUND` for the rest of the session; each event is installed and retried on its own.
- **A responsive app is no longer labelled "Not responding" when the hung-window scan runs out of probe budget.** A candidate the 600 ms corroboration never reached was inserted into the non-responding set anyway, so four hung-window candidates were enough to hold a responsive app on "Not responding" through the 10 s debounce; an unprobed candidate now stays unresolved, and each scan starts at a different candidate so a genuinely hung app sitting behind others is still confirmed.
- **The presentation gate reports a cloak DWM refused instead of assuming it.** A refused `DwmSetWindowAttribute` was logged as a window held cloaked; the gate now reads `DWMWA_CLOAKED` back and says which of the two happened, and still fails closed.
- **The restored-window startup milestone is no longer dated a frame early.** `restored_window_painted` was logged at the end of the first `ui` pass, which counts a frame before eframe tessellates and presents it; the mark now happens on the pass that begins after the frame was handed to the backend.
- **A corrupt, empty or setting-less `config.ini` no longer discards settings from older builds.** An unusable INI was set aside and defaults returned, skipping the legacy `settings.json` migration, and the next autosave then wrote those defaults over the user's real settings; the loader falls through to the migration whenever the INI holds no settings at all (unreadable, zero-length, zero-filled, BOM-only, or no pair under a section), and a file that says nothing never replaces the last recoverable `.bad` copy. A settings writer thread that fails to start is logged instead of silently dropping every later save.
- **WGPU starts on GL drivers with a small maximum texture size.** `egui-wgpu` required a flat 8192 px texture dimension (2D, then 1D) over wgpu's GL-safe 2048 px base, and wgpu validates required limits against the adapter, so a driver below that failed `request_device` and the app started with no window; both dimensions now request `min(8192, adapter)`.
- **Renderer timing lines describe the compile they measure.** A launch that compiled the pipelines before the first presented frame left that measurement unconsumed, so a compile after a suspend/restore was logged with the first device's cost against the restore's elapsed time; start-up and restore compiles are separate measurements now, and `Painter::suspend` clears the sub-pixel capability together with the device it describes.
- **The software renderer no longer drops a shape whose rect exceeds the 32-bit pixel range.** Floor-and-cast saturated and the 2 px margin then overflowed: a debug build panicked and a release build inverted the rect, so the shape was skipped until a forced full repaint. The scaled coordinate is clamped before the cast, and all three `debug_*` tessellation toggles are part of the damage frame key so a runtime toggle invalidates the frame instead of painting outside the tiles that claim to be current.
- **A shared icon name resolves to the same file everywhere.** An icon present in several contexts of one theme size was decided by raw `read_dir` order; the walk is sorted now, pinned by a test that drives the scan from a fixed order instead of relying on a host that happens to collate names.
- **The installer no longer sizes its inflate reservation from the manifest.** A few hundred hostile payload bytes could reserve 64 MiB before a byte was read; the reservation is capped at 64 KiB and grows geometrically under the same bound, and a missing install-directory parent returns the staging error instead of panicking inside the elevated setup.
- **`loginctl` is resolved under the same trusted-path policy as `systemctl`.** It was accepted as a root-owned file with any execute bit and no ancestor check, so a writable or redirected tool could be executed; it now needs a canonical absolute path whose every ancestor is root-owned and not group/other writable.
- **Linux startup sampling stops re-reading hardware that cannot change.** Each tick re-read `/proc/meminfo` four times, read every process's `/proc/<pid>/stat` a third time only for its priority, walked `/sys` for CPU topology, base frequency and DRM adapter identity (including the NVIDIA model probe), and rebuilt every network adapter's description from sysfs — work that was identical between ticks and ran even for a tray window. Those facts are now derived once (per process for the driver/hardware identity, re-derived when a card or interface is replaced or a DRM card number stops naming the same device), process command lines are remembered per process generation, and the collector honours the UI's telemetry demand, so GPU measurement, disk-rate counters and the per-CPU frequency probe stay off while no page shows them — on a host without `cpufreq` (a VM or a container) the old frequency refresh parsed the whole `/proc/cpuinfo` once per CPU, on every tick, the largest of these costs.
- **No white flash when the window appears — cold start, tray, or taskbar.** The window is now created hidden and cloaked (`DWMWA_CLOAK`) before the desktop can compose it, and a window-procedure hook re-cloaks it on every message that makes it visible — `WM_SHOWWINDOW`, a `SWP_SHOWWINDOW` position change, `SC_RESTORE`/`SC_MAXIMIZE` on a minimized window, and the `WM_SIZE` restore that follows. That hook is the part the app could not do itself: a taskbar restore is performed by Windows before the app's next frame, so a cloak set from `update()` was always one frame too late. `present_gate_release` is the only uncloak in the toolkit and is called only once a frame has really painted into the window, bounded by 8 frames / 2 s so the window can never stay invisible. Three smaller leaks closed with it: a renderer attempt that failed after creating its window could show it unpainted, `ensure_presentable`/`set_window_cloaked` used to uncloak a window a restore was still holding, and the client area had no defined background at all (winit registers its class with `hbrBackground: 0`), so any erase now fills with the app's own background colour instead of the system's white. The native caption and border are applied at creation rather than in the first frame, so a dark-theme app no longer shows a light-mode caption while the window appears.
- **Performance graphs no longer draw strokes through regions they have no data for.** A tick the sampler could not measure — a CPU window that is not ready yet, a mount or adapter that is not in that tick's snapshot, a sequence resumed after a suspend — used to reach the graph as a value: a sentinel that epaint turned into a straight stroke across the plot, typically a diagonal from about mid-tile down to the baseline with no area fill anywhere under it. Non-finite and absent samples are now a gap in the data and break the line and its fill; a lead-in more than one window older than the axis opening (a resume after a suspend) is dropped rather than pinned to the plot edge; a stamp older than its predecessor (a wall-clock step back, a duplicate) starts a new run instead of being bridged; and the per-core kernel band is only drawn where the value it belongs to exists and both vectors describe the same core set. On the CPU page the logical-processor grid also keeps its tiles while a tick has no per-core data instead of flipping to the aggregate chart for one frame, and an unavailable sample reads as "—" instead of a fabricated `0,0 %`. The disk transfer chart and the disk page's Read/Write readouts follow the same rule, and they carry their own measured flag rather than borrowing the activity percentage's: macOS reports `IOBlockStorageDriver` bytes with no per-disk busy-time source at all, so inferring "not measured" from the missing percentage would hide real throughput, while a first sample or a sleeping Windows `PhysicalDisk` counter still reads as a gap and a dash instead of a measured-looking `0 B/s`.
- **WGPU LCD text matches CPU weight, conserves energy on sRGB targets, and stops dithering transparent padding.** The WGPU dual-source shader previously bypassed `text_gamma` calibration on non-sRGB `Unorm` surfaces, double-premultiplied coverage in sRGB space before converting to linear on sRGB targets, and injected interleaved-gradient noise into zero-coverage glyph padding pixels. `egui-wgpu` now forwards `TextOptions::text_gamma` in the 32-byte `Locals` uniform for foreground-luminance gamma compensation on gamma framebuffers, converts straight foreground RGB to linear before premultiplying by channel coverage on sRGB targets, and applies dithering only to covered pixels.
- **Light-mode text weight, default contrast, `TextStyle::Monospace`, and startup smoothing order.** `TextSmoothing::Sharp` previously lowered gamma in both dark and light themes — thinning white-on-dark stems but thickening dark-on-light stems — while `light_visuals()` omitted `override_text_color` (`#1a1a1a`) and fell back to egui's `#505050` gray. `TextStyle::Monospace` was mapped to `FontId::proportional(12.0)` instead of `FontId::monospace(12.0)`, `main.rs` applied startup visuals and started async font loading before publishing saved `text_smoothing`, and the installer rebuilt the atlas on frame 2 by not querying its creation `HWND`. Light-mode `Sharp` now uses polarity-correct gamma and contrast tuning (pinned by a light-mode `text_compare` test), `light_visuals()` sets `LIGHT.text`, `TextStyle::Monospace` uses the monospace family, startup publishes `text_smoothing` before `apply_startup`/`install_async`, and both `tm-app` and `tm-installer` query ClearType at creation time and refresh on focus return (`WindowFocused(true)`).
- **Sub-pixel text fails closed over RDP and on 90°/270° rotated panels, and Linux no longer inherits Windows contrast.** Windows text-rendering queries now disable horizontal LCD over Remote Desktop (`SM_REMOTESESSION`) and on portrait-rotated monitors (`DMDO_90`/`DMDO_270`) even when a driver omits `DWRITE_PIXEL_GEOMETRY_FLAT`. Linux Fontconfig queries now default `contrast` to `0.0` (instead of Windows' `0.5`), parse `hinting` and `hintstyle` for `TextSmoothing::Standard`, and resolve `.ttc` collection face indices (`%{index}`).
- **Linux CPU rendering no longer leaves black boxes, stale glyphs or left-over regions.** The non-Windows softbuffer surface faked `FrameBuffer::age()` from a "presented once" bool, but softbuffer's Wayland backend keeps two `wl_shm` buffers and swaps them per present, so a leased buffer is always 0 or 2 frames old and never 1 — and the 64×64 tile tracker therefore repainted only the changed tiles into zeroed or two-frames-old memory. The surface now reports softbuffer's own age: Wayland full-paints every frame (a ring can never hand out a one-frame-old buffer), X11 keeps the incremental path, and a resize no longer paints incrementally into a reallocated segment. A font-atlas patch that overwrites a LIVE glyph slot (epaint rewrites live cells when the atlas overflows) now bumps the texture generation, so text tiles sampling an evicted glyph are repainted instead of keeping stale pixels, while filling empty atlas space still invalidates nothing. The damage frame key now also covers `bezier_tolerance`, `epsilon` and the remaining pixel-affecting tessellation options (`debug_*` keyed as well, because they are applied after the shape hash and would otherwise repaint nothing), `Shape::Circle` hashes the font atlas because a small filled circle can be tessellated through a prerasterized disc, and `tools/check-fork.ps1` now lints and unit-tests eframe with the shipped software feature set (`accesskit,default_fonts,software,wayland,x11`), which nothing did before.
- **Linux per-process CPU load is measured instead of fabricated, and an unmeasurable share reads "—".** Rows were wrong and partly invented: sysinfo re-baselines `/proc/stat` only every 200 ms while process times are re-read on every tick, so numerator and denominator came from different windows (fast ticks understated every row and could not agree with the header); its per-process delta was discarded while `old_utime == old_stime == 0`, printing a fabricated 0 % for the first window of every process; and there was no availability channel at all, so rows printed 0 % on the very tick the header rendered a dash, while an unreadable `/proc/stat` made every process read 100 %. A new std-only accountant (`tm-platform/src/linux/process_cpu.rs`) measures each process against the SAME `/proc/stat` window the header uses, as a share of total machine capacity in [0, 100] — the Windows contract — with a pid-reuse guard, skipped-reading detection, regressing-counter rejection and a never-exceeds-machine clamp, and the post-refresh `/proc/<pid>/stat` read now feeds both the identity check and the accountant, so the accountant no longer opens the file a second time. `ProcessEntry::cpu_pct` is `Option<f32>`: an unmeasurable share renders as a dash in Processes, Details and the Properties dialog, the Users rollup folds only measured rows, an unmeasured cell ranks below a measured zero in both sort directions (CPU, Network, Disk active time and GPU), the CPU dash gained a localized hover explanation in both places, and `--selfcheck` reports `process_cpu_readings`/`process_cpu_unknown` so a regression that blanks every CPU cell stays visible headlessly. Documented limits: Linux rows can sum slightly below the header (a process that exits inside a window takes its last ticks with it, and irq/softirq time is not attributable — measured ~0.6 % of capacity), and a process seen for the first time reports a dash for its first window. Windows keeps its own accountant but now also renders a dash instead of 0 % on the first tick or a sub-120 ms window, where `cpu_load` deliberately returns `None`.
- **Linux process icons resolve through the whole desktop theme chain.** Theme discovery fell back to `hicolor` alone and never consulted the spec `default` theme, so on a stock Arch box — where `hicolor` holds no PNGs — nearly every lookup missed, for application icons and for the default glyph alike; `Inherits` was followed exactly one level, `Scale=` was ignored when ranking size directories, an `Icon=` that already named a file produced `foo.png.png`, `.desktop` matching missed `TryExec`, versioned interpreters (`python3.12`) and Flatpak exported entries, the desktop index walked `read_dir` order so a shared executable name resolved to whichever file the filesystem listed first, and the GUI icon cache left a key in its `queued` dedup set when no worker channel existed, so that row was never requested again. The resolver now builds the full transitive chain (the configured theme or the spec default, `Inherits` depth-first with a cycle guard, `hicolor` last, Plasma `kdeglobals` as a theme source), parses `ScaledDirectories=` and derives a missing `Scale=` from an `@N` directory suffix, ranks size directories by `Size × Scale` and prefers the native-size directory over an upscaled one on a pixel tie, searches `$HOME/.icons` and every data dir's `pixmaps`, stops doubling `.png` on `Icon=` file names, matches `Exec`/`TryExec`/wrapper/Flatpak `--command=` correctly (`TryExec` only where `Exec` names a launcher or is unusable; `env`/`sudo`/`setsid`/`nohup`/`nice` skip a prefix and its flags; `python3 app.py` never adopts `app.py`), walks `applications/` in sorted order, and the cache releases a stranded key, backs off a failed worker spawn on a monotonic 30 s deadline (one warning per window instead of one per row per frame), releases the whole outstanding set when the worker is gone, and checks one atomic before draining results. Still unsupported, unchanged and documented: SVG-only icons fall back to the generic glyph, and `StartupWMClass` stays unused because it names a window class, not an executable.

- **The Linux release tarball is executable as shipped.** `build.py` wrote the Linux artifact with `tarfile.add()`, and Windows has no POSIX mode bits, so the extracted `taskman` came out `-rw-r--r--` and every user had to `chmod +x` before the first launch. The archive now stamps `0755` on the program and `0644` on the desktop entry, with root ownership instead of the build host's identity.
- **The trusted `fc-match` wait no longer spins, and its executable is resolved once found.** Waiting for the helper now parks the thread — a `pidfd` plus `poll` where the kernel allows it, a capped 100 µs→5 ms backoff elsewhere — under the caller's single 750 ms deadline, replacing a `yield_now` loop that could pin a core between the child's stdout EOF and its reaping; a `poll` the kernel or a seccomp profile refuses, or one that reports an unusable descriptor, falls back to the sleep instead of re-polling a failing call at full speed. `resolve_fc_match` also runs its canonicalize-and-stat chain once per process instead of on every spawn (a hit is remembered; a miss is retried, because a miss can be a transient filesystem or descriptor problem rather than a statement about trust).
- **A broker trace whose idle watchdog could not be started is no longer kept.** The per-process network and disk traces are stopped by nothing but the thread that idles them out, so when that thread could not be spawned the session stayed for the life of the LocalSystem service and kept tracing every process's network and disk traffic machine-wide, with the counters reading as live. Both now drop the session and report the columns as unavailable — the answer a missing source has to give — exactly as the per-file trace already did.
- **Scrolling and hover repaints keep the display cadence on a virtual display.** A monitor that reports Win32's `dmDisplayFrequency == 1` ("use the hardware default" — RDP sessions, virtual displays, some projectors) reached the input throttle as a one-second frame period. The wheel and pointer repaints are paced with that interval, so a scroll advanced one notch per second, and because the same value becomes egui's predicted frame time, every `request_repaint_after` delay was reduced to zero and the UI repainted back-to-back. A monitor rate below 20 Hz is no longer taken as a frame cadence; the throttle falls back to 60 Hz there.
- **Text stays readable when the GPU refuses the dual-source pipeline.** Whether `egui-wgpu` can blend sub-pixel coverage per channel is decided before the pipeline exists (the device feature plus a CPU validation of the shader), and a driver can still reject it. The rasterized atlas was uploaded unchanged in that case, so its zero alpha made glyphs invisible on a dark background and additive on a light one — the app reported sub-pixel text as available and then drew none of it. With no LCD pipeline the atlas is now uploaded as mean-coverage premultiplied gray, so the text is degraded antialiased instead of corrupt, and the refusal is logged once.
- **Linux window ownership is no longer derived from a stale X11 query.** The observation's timestamp now marks when the query started instead of when its reply arrived, so a client list older than the three-second observation window reads as unavailable rather than landing as fresh complete coverage; a window opened during a stalled or overloaded X server can therefore no longer make the process that owns it look windowless.
- **One failed `loginctl` run no longer blanks the Linux Session column.** The 30 s retry cooldown was part of the platform's "user sessions are supported" answer, so a single failed listing reported the whole surface as unsupported and withheld every process's session id for half a minute; the cooldown now only defers the next `loginctl` spawn, and the capability stays true. A request inside the retry window also repeats the last real diagnostic instead of only saying that a failure is cooling down.
- **Linux `systemctl` can no longer occupy an action lane indefinitely.** `systemctl` ran without a deadline while the daemon or its D-Bus socket could be wedged, so one Services refresh or one service start/stop could hold one of the two action lanes forever. Both calls now share the pidfd/`poll` deadline `loginctl` already used — 5 s for the read-only unit list, 30 s for control — and a child that outlives it is killed, reaped, and reported as a failure that names the program.
- **Toggling a Linux startup item no longer rewrites the user's desktop file in place.** The `Hidden` change was a truncating write, so a full disk or a killed process left a truncated entry, and rebuilding the text from `lines()` turned a CRLF entry into LF. The rewrite now keeps every untouched line's own ending, does nothing when the value is already right, and publishes a sibling temporary file with the entry's exact permission bits; an entry that is a symlink is still written through the link rather than replaced.
- **A Linux process whose environment cannot be read is no longer called a background task.** An empty `/proc/<pid>/environ` — a zombie whose memory is already gone, or a process the kernel will not expose — was read as a complete, headless environment, which turned a launcher-managed `app.slice` unit into an authoritative Background role; it is unusable evidence now, and the role stays unknown.
- **TaskMan's Linux autostart entry no longer tightens a foreign file's permissions.** Enabling start-with-system opened the entry at TaskMan's own name and set it to `0600` before checking the ownership marker, so a user-owned file that was then refused ("not owned by TaskMan") had its permission bits changed anyway; the mode is only tightened after the marker proves ownership.
- **`--selfcheck` no longer prints `"ok": true` for a run it fails.** The plausibility gate (fewer than five processes, no logical processors, no measured CPU share) ran *after* the JSON line was printed and the process then exited 1, so a consumer that reads the line — which is what the summary is for — saw a success claim from a failed probe. The gate is now evaluated before the summary is built, `ok` and the exit code come from that one decision, and the reason is published in `error`.
- **`--selfcheck` no longer bills the per-file probe to `startup_to_snapshot_ms`.** The figure was timed at the print, i.e. after the per-file I/O probe added in this release has waited up to three seconds for a trace delivery, so trace latency landed in the number. It is now taken when the usable snapshot arrives. It still covers the deliberate four-tick wait the two-sample GPU, disk-rate and CPU-speed groups need, so read it as time to a usable sample, not as process startup cost.
- **A huge file in a user-writable config directory can no longer stall the app.** The startup-impact store, the saved window placement and the Linux `index.theme` / `.desktop` / `kdeglobals` reads had no size bound, unlike the settings, app-history and icon-image readers, so a multi-gigabyte or hostile file was read whole — in-process on the GUI's deferred startup path for the store, on the window-creation path for the placement, on the icon worker for the theme files. The store now caps at 16 MiB and treats an oversized file like a structurally corrupt one (kept aside for recovery, never loaded), the placement file caps at 64 KiB and falls back to the OS-chosen position, and the theme and desktop-entry parsers cap at 1 MiB and treat an oversized file as no icon at all.
- **`--size=` can no longer create an infinite window.** The argument reached the window rect with only a lower bound checked, so `--size=infxinf` asked the window manager for an infinite rectangle and a finite-but-absurd size was passed through as-is. A non-finite size is rejected (the saved size stands) and a finite one is clamped to the same 16384 px maximum the settings file stores.
- **A Linux helper wait only reports an exit the kernel actually signalled.** The bounded `pidfd` wait behind `systemctl`, `loginctl` and `fc-match` treated *any* readiness of the descriptor as "the child exited", and `poll` reports an unusable descriptor as a positive readiness rather than a failure. A wrong "exited" then skipped the deadline and let the caller collect the child's output with a blocking wait, so a wedged helper could still hold an action lane indefinitely. Only a readable `pidfd` proves the exit now; anything else falls back to the bounded status poll, and the fontconfig runner's park treats a descriptor that cannot be read the same way instead of re-polling it at full speed.
- **A failed `/sys/class/net` read no longer erases the Linux adapter descriptions.** The per-tick interface listing threw the cached adapter identities away and published every adapter as undescribed whenever that directory could not be read, so one transient failure blanked the Network page's model names and made the next tick re-read them from scratch. The identities already measured are kept and published instead — the live link and address fields stay unclaimed, since they cannot be read without the interface directory — which is what the DRM card scan already does for a card list it cannot re-read.
- **A Linux helper's output is read under the same deadline as its exit.** The bounded wait proved that `loginctl`/`systemctl` had exited, but the caller then collected the helper's pipes with a plain read-to-EOF, which has no deadline of its own: a process that inherited those descriptors keeps them open after the helper is gone, so one Services or Users refresh could still block an action lane indefinitely. Both streams are now drained with `poll` plus `read` under the same absolute deadline (1 MiB per stream) before the exit is collected, and a helper that outlives it is killed and reaped as before.
- **A Linux thread row is no longer dropped when only its generation cannot be re-proved.** The walk re-read each `/proc/<pid>/task/<tid>/stat` to prove that the `/status` record belonged to the same generation and discarded the whole row when it could not, so a TID recycled mid-walk — or a thread that exited during it — left the Threads page one row short with nothing saying the list was incomplete, and disagreeing with the Details thread count. Only the status-derived context-switch count is given up now: the stat is one self-consistent record, so its state, priority and CPU times are still reported, while positive evidence that the TID belongs to another task group still omits the row.
- **A Linux GPU location is no longer derived from a non-zero PCI domain.** The slot parser dropped the domain, so on a multi-segment host `0001:03:00.0` and `0000:03:00.0` reported the same bus/device/function and the Performance page could name one slot twice — while the adapter-name join deliberately keeps the domain for exactly that reason. A slot whose domain is not zero now publishes no location rather than an ambiguous one.
- **`/proc/stat` treats a field it cannot read like a field the line does not have.** A `cpuN` line whose counter failed to parse rejected the whole file, while a line with too few fields only dropped that core. Both leave the window unmeasurable, but the first also kept the older baseline, so the following window silently measured a longer interval against a capacity from the same two reads. Both cases now drop the core and let the existing CPU-set check report the window, which is the rule the per-core split already described.
- **The first painted frame really reaches the screen before the window is revealed.** The D3D12/Vulkan renderer reveals the window through the cleared primer frame, but that call reported success whenever it returned, and three of its paths present nothing: a zero-sized surface, a surface the compositor reports as occluded, and one that is outdated or lost at that moment. The window was then revealed over an uninitialised backbuffer — the white flash the primer exists to remove — and because the reveal is a one-time decision, the cleared frame was never retried. The painter now reports whether a frame was actually presented, and a reveal only happens on that `true`; otherwise the fully painted frame later in the same pass reveals with content.
- **Linux's hidden root helper refuses to re-run TaskMan as root.** The `--linux-privileged-*` entry point that Polkit can start as root still implemented the `relaunch` action and executed the portable, user-writable TaskMan image again — the one thing this backend documents as never happening, and what elevated Run, elevated relaunch and start-elevated already report as unsupported. A privileged helper now fails closed on that action with the same typed error the request side uses, so approving a Polkit prompt cannot make this image root's TaskMan. Request-side and root-side refusals share one pair of error constructors, so the two halves cannot drift apart again.
- **Linux service and session probes find the systemd tools on NixOS.** `systemctl` and `loginctl` were resolved only from `/usr/bin` and `/bin`, so a host that keeps them in the NixOS system profile reported the whole Services surface as unavailable and withheld every process's Session id — while `pkexec` and `fc-match` resolution in the same backend already carried those profile paths. Both tools now resolve from one directory list, which the Polkit control path shares instead of keeping its own copy, so the probes cannot disagree about what the host has. Every candidate still has to be an executable regular file whose ancestors are root-owned and not group/other writable.
- **A Polkit prompt can no longer park a Linux action lane forever.** The elevated retry ran `pkexec` with `Command::output()`, which waits without any bound, so an unanswered authorization dialog or a wedged authentication agent held one of the two action lanes — and then its queue — for the rest of the session, defeating the bound the direct `systemctl` path had just gained. The wait now uses the same pidfd/`poll` deadline with a generous 120-second limit for a human prompt, its pipes are drained with `poll` plus `read` under that same absolute deadline — so a chatty `pkexec` cannot block itself and a process that inherited the descriptors cannot outlive the deadline — and a request that outlives it is killed, reaped and reported as cancelled with the deadline named.
- **A transient `accept` failure no longer disables Linux single-instance activation for the rest of the session.** When `accept` failed with anything but `WouldBlock`/`Interrupted` — a temporary descriptor or memory shortage (`EMFILE`, `ENFILE`, `ENOMEM`, `ENOBUFS`), or a pending connection the peer aborted — the listener unlinked its socket and left the loop while the advisory lock stayed held, so every later launch found no endpoint, retried for the whole five-second handoff deadline and opened a duplicate window that the first instance never heard about. Such a failure is now logged once per episode and retried after a short backoff that the shutdown wake-up cuts short, because the lock and the endpoint stay owned by the process for its whole lifetime. The same holds for a failed `poll` of the listener: only an error that names an unusable descriptor (`EBADF`/`EINVAL`/`EFAULT`) still unlinks the socket and ends the loop — `EINTR` retries at once, and `ENOMEM`, `EAGAIN` or an errno this build does not know back off and retry. Shutdown no longer depends on a poll succeeding either: the listener re-checks its stop flag between attempts, so a persistently failing poll cannot keep the window and its listener thread alive after the user closes TaskMan.
- **A just-started Linux process keeps its name-based category for its first tick.** A process that first appeared in the current refresh, or whose `/proc/<pid>/stat` read failed, has no identity bracket, so the collector had no desktop evidence for it — yet it still classified the row with an authoritative `Unknown`. The category itself was computed from evidence nobody observed, and the Processes page treats that marker as a fact and refuses its userspace-name fallback, so `systemd` or `dbus-daemon` rendered as Unknown for one tick and then flipped to System. Both the published role and the role handed to the classifier are now absent when the tick did not bracket the process's generation, which is what re-enables the userspace-name fallback in `classify.rs` for exactly that tick; a bracketed process still carries its authoritative role, `Unknown` included.
- **Disabling TaskMan on the Startup page no longer blocks "start with system".** Turning off a system-wide `io.github.aufkrawall.Taskman.desktop` entry wrote a minimal `Hidden=true` file at the user's own entry name carrying TaskMan's override marker but not the autostart marker, and enabling start-with-system then refused to replace that file as "not owned by TaskMan" — the Settings toggle stayed dead until the file was deleted by hand. A file at TaskMan's own name with either marker is replaceable now; one with neither is still left untouched, permission bits included.

## 0.1.33 - 2026-11-24

### New

- **Linux native-Wayland process roles:** KDE Plasma, GNOME and other systemd desktop sessions can now classify launcher-managed native-Wayland applications without an X11 window. A recognized user `app-*` or Snap-launcher `app.slice` unit becomes an App only when a complete, capped process environment has a non-whitespace `WAYLAND_DISPLAY`, `WAYLAND_SOCKET` or `DISPLAY`; arbitrary `app.slice` units need an independently validated Flatpak/Snap/GIO/BAMF identity, so inherited display variables alone cannot turn `sleep.service` or `run-u42.scope` into Apps. A complete headless recognized unit is Background, while unavailable, partial or oversized environment evidence stays Unknown. Explicit `background.slice`, `session.slice`, direct session-scope and user-manager `init.scope` roles are Background, generic `user@UID.service` membership is not guessed, and `system.slice`/`init.scope` are System only when systemd is the real PID 1 (synthetic WSL cgroups stay Unknown). Flatpak, Snap, GIO and BAMF hints may identify an App only on weak user-session evidence and cannot override authoritative Background evidence; app-family keys, hybrid cgroup root fallback, cache-hit generation checks, staggered expiration and windowed app-root preference are handled without merging unrelated scopes. The collector passes its authoritative Unknown marker through classification, and the Processes display never re-promotes a legacy Background process from a cross-platform core-looking name. This identifies launcher evidence, not compositor focus or an exact window inventory, and X11 ownership remains independent evidence.
- **GPU sub-pixel text on D3D12 and Vulkan:** the WGPU renderer now uses a dedicated dual-source font-atlas pipeline when the selected device supports it, blending each RGB channel with its own LCD coverage. Horizontal RGB/BGR order, LCD filtering and the selected text-weight contrast are honored; unsupported adapters, Glow, validation failures and transformed or fractionally aligned text fail closed to grayscale. Non-font textures, all-white untextured geometry and grayscale/color glyphs keep the ordinary blend path, and the managed atlas is switched back to grayscale immediately after a full reset. Shader and pipeline validation are bounded so a broken LCD path cannot block or break normal WGPU startup.
- **Linux desktop LCD text:** Linux now reads the user's effective fontconfig `antialias`, horizontal `rgba` order and `lcdfilter` through a cached, trusted absolute `fc-match` path. RGB/BGR desktops get ClearType-like per-channel text on the CPU renderer and on supported Vulkan devices, with default/light/legacy/no-filter presets mapped to the fork's LCD filters; disabled antialiasing, vertical/unknown/none orders and malformed settings stay grayscale. The same absolute executable, parent-directory policy, 750 ms deadline and 64 KiB output cap are used for system-font selection, and a timed-out helper is killed and reaped.
- **Linux Run without a shell:** Run now tokenizes quoted arguments and starts the selected program directly instead of passing user text to `sh -c`. Shell operators remain literal arguments, elevated Run is hidden and rejected on Linux, and macOS no longer exposes or executes the sudo-shell path.
- **Linux process inspection:** Process Properties now lists loaded file mappings, per-thread scheduler and CPU evidence, and TCP/UDP endpoints from procfs on Linux. PID/TID generation and network-namespace changes are rejected rather than mixing snapshots; socket reuse is filtered across before/after handle walks; malformed rows are omitted instead of rendered as listeners; Linux's `R` state is shown as runnable rather than proven execution; and missing switch/cycle evidence remains unknown rather than becoming "Idle". The module inventory is read-only, and data that procfs cannot provide remains unavailable rather than being fabricated.
- **Linux telemetry and session parity:** Linux now computes aggregate and per-core CPU utilization plus kernel time from `/proc/stat` deltas (the counter-only first sample stays unavailable), reports adapter IPv4/IPv6 and sysfs driver/hardware descriptions, enriches every DRM adapter with available PCI identity, driver, VRAM/GTT and temperature data, and lists systemd login sessions through a validated `loginctl` path when available. Missing CPU/GPU utilization and GPU memory sources remain unavailable rather than idle or zero, history gaps stay aligned with their timestamps, no engine data is invented, and Wi-Fi SSID/signal plus session logoff/disconnect remain unavailable rather than guessed.
- **Linux privileged service actions without an installer or daemon:** systemd start/stop/restart first use direct authorization and otherwise request a one-time Polkit prompt for a trusted `systemctl` path. Portable user-writable TaskMan binaries are never executed as root; privileged per-process actions and elevated GUI relaunch fail closed until an installed protected helper exists. Open file location, Properties, and HTTP(S) links use `xdg-open` without interpolation, and elevated arbitrary Run remains unavailable.
- **Linux single-instance activation and start with the system:** a second Linux launch asks the running process to show, restore and focus its window, then exits. Coordination uses an owner-only runtime lock and Unix socket with same-user peer checks, strict non-executable messages, stale-socket cleanup, and bounded timeouts. Settings offers a capability-driven **Start with the system** option backed by a self-owned, safely quoted XDG autostart entry that can be disabled idempotently without touching unrelated desktop files. The entry starts visibly because this Linux build has no tray/hidden-start support.

### Improved

- **D3D12/Vulkan resident memory:** WGPU now uses memory-oriented allocator blocks instead of performance-sized defaults, bounds the D3D12 descriptor heap, and reclaims oversized vertex/index buffers after sustained low use. The normal 2D UI keeps the ordinary and LCD text pipelines while lowering its resident GPU allocation floor.
- **LCD atlas detection and startup:** full font-atlas replacements determine LCD state from their contents, while partial additions short-circuit once LCD is already known present. The WGPU `Locals` uniform is explicitly padded to 32 bytes, and both LCD fragment paths are parsed and validated with Naga in the normal `egui-wgpu` test suite. The hardware rendering suite is now explicitly ignored/manual and fails if its opt-in flag or a D3D12/Vulkan dual-source adapter is missing.
- **Wheel scrolling no longer drives the UI faster than the display.** Wheel input is coalesced to one full repaint per display refresh, with the first event still immediate and one trailing repaint carrying the final accumulated delta. Egui's wheel smoothing now follows the same minimum cadence instead of scheduling back-to-back frames, and short high-refresh delays are no longer collapsed to zero. Line and pixel units, horizontal/vertical movement, modifiers, click order and zero-delta touchpad lifecycle phases are preserved. `TASKMAN_INPUT_STATS=1` now also reports wheel, coalesced, immediate and trailing counts.
- **A stored renderer preference is no longer silently rewritten.** Startup still coerces the value it actually uses on the current platform, but the user's explicit choice survives for a platform that supports it, and the coercion is logged once instead of being persisted as `cpu`.
- **The restore acknowledgement repairs placement before answering.** A minimized window restored after a monitor unplug is re-fitted after it is unminimized, not only on the cloaked path.

- **Text rendering follows the monitor it is actually on.** The startup ClearType query uses the real window handle, a FLAT pixel geometry (rotated or non-RGB-stripe panels) disables sub-pixel rendering, and the theme refresh key now covers the whole text-rendering state, so a change of the display's parameters re-rasterizes the font atlas instead of reusing glyphs built for the previous monitor.

### Fixed

- **A wheel scroll no longer creeps on after it looks finished.** One notch used to be smoothed by an asymptotic filter that delivered 90 % of it in the first tenth of a second and then trickled the remaining 3–4 px out for another 0.1–0.2 s in ever-smaller discrete steps, and a frame that arrived later than the predicted frame time stretched that trickle further. The smoothing is now a finite burst that lands on exactly zero inside 0.1 s, with every step smaller than the one before it up to a final landing of at most 0.2 pt, a running burst is charged the frame time actually measured instead of the nominal one, the follow-up frames keep coming until the impulse is spent instead of leaving the last sliver to an unrelated frame, and a wheel report whose repaint was dropped can no longer hold a queued notch back until something else happens to wake the window.

- **Tray/minimized GPU memory:** the D3D12/Vulkan renderer releases its swapchain, renderer, managed textures, and device when the last TaskMan surface is hidden, minimized, fully occluded, or sent to the tray, then recreates them lazily when the window returns. Swapchain, depth/MSAA targets and the size-dependent views are still released on the first hidden frame, but the device and its compiled pipelines now stay resident for a ten-second grace period: recreating them was the whole of the delay a restore paid against the CPU renderer. Past the grace the teardown goes all the way down to the device, as before. Font-atlas and icon textures are retained on the CPU and replayed after recreation, so the UI survives a tray round-trip. Explicit hides also suppress the first-frame reveal, and Wayland uses the xdg-shell `SUSPENDED` repaint hint for its unavailable native visibility/minimize query.

- **Sub-pixel text follows monitor moves and fails closed when panels disagree.** Windows now tracks the window's placement/monitor/DPI key and refreshes the DirectWrite policy without recreating the renderer. Same-sized moves between monitors are detected. If a DirectWrite query is unavailable, or a window intersects monitors whose validated text-rendering parameters or RGB/BGR orders conflict, LCD is disabled for that window until a complete agreeing query succeeds; if all intersecting monitors agree, LCD remains enabled. `TASKMAN_SUBPIXEL=0` still forces it off, while `TASKMAN_SUBPIXEL=1` cannot override an unsupported renderer or platform policy.
- **Neutral and mixed-atlas LCD glyphs render correctly.** Non-empty LCD texels now use an explicit zero-alpha tag, so neutral, tinted and full coverage are all recognized and receive the contrast curve instead of falling through as ordinary grayscale. Zero coverage stays invisible and premultiplied color glyphs retain their ordinary blend. The software direct blitter applies that distinction per texel, while transformed software text and the GPU fallback recover mean coverage from RGB rather than the tag alpha.
- **Platform-specific controls now follow backend capabilities:** Settings shows start-at-login and elevation controls only when the platform can act on them, Reset clears TaskMan's own autostart through that same action, and Services/Users no longer offer Windows-only `services.msc` or Settings-app buttons on Linux. Keyboard/context-menu paths now honor Run, affinity, efficiency-mode and end-process capabilities too, and a failed Windows elevation-token query renders Unknown instead of claiming an unelevated process. Process-tree termination continues to use the shared `end_process_tree` capability.
- **Linux service/session/boot queries stay honest and visibly unavailable.** `systemctl` and `loginctl` use trusted absolute paths, loginctl has one absolute deadline with child cleanup and a bounded retry cooldown, and a failed service/startup/session query is retained as an unavailable state instead of becoming a fresh empty table. IPv6 preference rejects tentative/DAD-failed/optimistic addresses and demotes temporary/deprecated ones.
- **Linux X11 apps are classified from their real EWMH windows without guessing from partial X11 metadata.** Non-system processes that own a Normal or Iconic managed client in `_NET_CLIENT_LIST` or `_NET_CLIENT_LIST_STACKING` now become Apps, so minimizing a window or switching desktop no longer moves the app to Background. X-Resource supplies the client PID where available, the lookup runs on a dedicated non-blocking observer thread with bounded work, and only complete, identity-verified coverage can classify a missing window as a real negative. Native Wayland roles come from the independent systemd/launcher evidence above; malformed metadata, unknown window state, and unavailable X11 evidence remain Unknown rather than becoming a false Background result.
- **Per-file I/O no longer invents traffic from seek positions.** Linux and Windows keep per-file read/write byte and operation totals unavailable unless a real per-file source measures them; the file position is exposed only as a position, never as a transfer total. Linux process-wide counters remain separate from per-file accounting, handle enumeration is identity-bracketed and bounded, deleted regular files retain their descriptor facts, incomplete snapshots persistently report their limits, and measured zero is distinct from unavailable.
- **End process tree now works on Linux and respects process identity.** Descendants come from `/proc` parent links paired with creation ticks, are signalled child-first with `SIGTERM`, and are revalidated immediately before delivery (with `pidfd` where the kernel supports it). A recycled PID is never treated as part of the selected tree, a descendant that exits during the action counts as done, and no implicit `SIGKILL` is added.
- **A failed or skipped blit can no longer leave the window blank, stale or half-painted.** The Windows software renderer now presents through its own Win32 DIB surface: every `BitBlt` result is checked, only the rectangles that were actually blitted are validated, and a `WM_PAINT` update region is merged into the present set even when no egui tile changed. A failed resize, buffer access or present warns, marks the surface unpainted and retries in 50 ms instead of aborting (release builds abort on panic) or silently freezing the old pixels in place.
- **The window repaints after a display-mode change.** `WM_DISPLAYCHANGE` and a DWM composition change now invalidate the client area, so a resolution or refresh change that keeps the client size identical no longer leaves whatever was on screen until something else forces a redraw. A minimized, hidden or zero-sized window also stops running the UI pass, which used to keep a "painted" frame counter advancing while nothing could be seen.
- **Ctrl+Shift+Esc, the tray icon and a second launch only report success once the window is really usable.** The restore no longer acknowledges the request before the queued show/unminimize commands ran: it uncloaks after a frame was painted into the visible window (bounded to 8 frames / 2 s), re-checks DWM's cloak state instead of assuming the uncloak worked, repairs a window left off-screen, and raises itself above a lingering fullscreen game that is not itself `WS_EX_TOPMOST` (a persistently topmost game still outranks a non-topmost window; see `llm-wiki/known-debt.md`). A hidden window whose tray icon never appeared is restored automatically instead of disappearing for good, and close-to-tray now requires the icon to exist rather than merely its thread to have started.
- **Saved window placement survives mixed-DPI layouts and unplugged monitors.** The outer position is stored in physical pixels alongside the legacy logical `position=` line (which is still read and written), applied before the first frame, fitted into the desktop (or onto the nearest monitor's work area when the saved spot falls into a hole in a non-rectangular layout), and re-fitted when the monitor layout changes. A window deliberately spanning two monitors is left alone; only geometry that reaches outside every monitor is moved, and only a window larger than the whole desktop is shrunk. The 720×480 minimum is clamped to the largest monitor, and the UI zoom is applied when the window is created so a non-1.0 zoom no longer resizes the window on every restart.
- **Graphics resource failures no longer abort or wait forever.** GDI allocation returns an error instead of asserting, the software surface owns its device context (no allocator thread to wait on), and a D3D12 surface that cannot be recreated keeps its old entry and schedules a retry — previously the entry was dropped before the recreate attempt, so nothing ever retried and a paused window stayed stale. GDI surface sizes are bounded (64 megapixels) rather than trusted.
- **A drag no longer sticks when Windows takes the mouse capture away.** `WM_CAPTURECHANGED` now synthesizes the button releases, focus loss clears the held-button state, and a release that arrives after the pointer left the window clears the button too — without turning that interrupted press into a click that would activate whatever sat under the cursor.
- **The file pickers and shell actions no longer freeze the window.** The dump-destination picker, the Run dialog's **Browse…** and the shell calls behind **Open file location**, **Properties** and **Open link** (including `ms-settings:` jumps) run off the UI thread on the bounded action executor; the system dialogs keep the main window as their owner (so they cannot be buried behind it), the Run dialog stays responsive while a picker is open, and a cancelled pick is remembered correctly.
- **An action with nothing to report no longer shows an empty toast.** A success message that is empty (or only whitespace) is dropped, so **Open file location** and friends no longer draw an empty frame with a close button that could also push a real message out of the toast queue.
- **The Select columns dialog fits a short or high-zoom window.** Its list height is bounded by the viewport instead of a fixed 330 pt, so the dialog's **Close** button cannot end up below the bottom edge where nothing can reach it.
- **Linux icon themes no longer abort the GUI on a 16-bit PNG.** Theme decoding now normalizes every PNG to 8-bit RGBA (`EXPAND | STRIP_16`), bounds the decoder allocation, validates the decoded length before the texture upload, and alpha-weights box downscaling so transparent borders do not darken large icons into black halos. A legal 16-bit theme icon previously yielded 8 bytes per pixel and tripped `ColorImage::from_rgba_unmultiplied`'s length assert on the UI thread (release builds abort).
- **Start-in-tray no longer flashes the window while the tray icon is being created.** Every pending frame now asserts `Visible(false)`, so eframe's first-frame reveal cannot show the window before `TrayShell` is ready; the 3 s fallback still shows it when the icon can never appear.
- **A window restored into a hole in a non-rectangular monitor layout is moved back onto a real monitor.** `ensure_window_on_screen` now enumerates monitors: geometry that intersects no monitor is fitted to the nearest work area, while a window genuinely spanning two monitors keeps its size.
- **Startup impact no longer double-counts a recycled PID with an unknown identity.** The tracker subtracts a previous baseline only when the creation identity matches; an unknown current identity now resets the baseline instead of charging the new process with the old one's counters.
- **A release synthesized by capture loss can no longer activate the control under the cursor.** `WM_CAPTURECHANGED` now sends `CursorLeft` before the synthetic releases, so egui clears the held buttons without a click; this also covers a middle-button drag.
- **Details no longer offers Open file location / Properties for kernel pseudo-processes** (`Registry`, `Memory Compression`, ...). Both menus now use the same "can this name an image" rule as the icon column, so the entries are disabled exactly as the 0.1.32 notes say.
- **Collapsed Linux process groups keep their selection.** The aggregate row now uses `creation_identity()` (boot-relative ticks) instead of the wall-clock `start_epoch_s`, matching what `identity_is_live` compares.
- **`--mock` no longer writes fabricated usage into the real app-history or startup-impact store.** Both use in-memory stores in mock mode.
- **XDG desktop-file indexing visits every subdirectory and skips shared interpreters.** The scan now tracks depth per directory (three sibling subdirs all resolve), and a `python3`/`java`/`wine`/`flatpak` `Exec=` no longer claims that interpreter's process icon.
- **App History resolves bare command keys on Linux**, so a name-keyed row can use the XDG `.desktop` lookup instead of always painting the default icon.
- **The software renderer backs off after a failed reveal re-present** instead of requesting an immediate redraw every frame, and a restored minimized window is re-fitted after it is unminimized.
- **The icon texture upload budget is enforced per frame, not per row.** A cold start with hundreds of ready icons no longer uploads all of them on the first visible frame.
- **Interrupted atomic saves no longer leave temp files forever.** Stale `.<pid>-<seq>.*.tmp` files older than an hour are swept on the next save, while a recent temp (which may belong to a live concurrent save) is left alone.
- **The Run dialog's Browse button recovers from a dead picker worker.** If the worker unwinds without publishing a result, the slot is marked cancelled instead of leaving Browse inert until the dialog is reopened.

### Changed

- **Classification API platform discriminator:** `tm_core::classify::ClassifyInput` now requires a `ProcessPlatform::{Windows, Unix}` field. Windows PID/core-image/ownership rules and Unix kernel/userspace rules no longer leak into each other, which prevents Windows images such as `migration.exe` or a container's low PIDs from becoming System unless platform evidence supports it. Downstream code that constructs `ClassifyInput` must set the field.
- **Broker protocol v12.** The creation-time token now travels as 100-ns ticks instead of seconds. The version bump makes a mixed GUI/service pair fail at the handshake with a clear incompatibility error instead of reporting every protected target as "process exited", and module-ETW revalidation accepts the mixed-precision token.
- **A post-start event-loop failure is reported as such** — "event loop failed after startup" — instead of "failed to start GUI". The original error text is still included.
- **The vendored-fork gate fails instead of silently skipping when PowerShell exists but cannot run**, and the probe has a 10 s timeout.

### Security

- **Patched `url` dependency:** the lockfile now uses `url` 2.5.9 instead of 2.5.8, addressing RUSTSEC-2026-0592 (stack overflow in `Url::origin()` for nested `blob:` URLs).

## 0.1.32 - 2026-11-21

### Improved

- **Graphics backend:** CPU rendering is the default on Windows and Linux. Settings can select D3D12 on Windows or Vulkan on Linux for the next launch. The GPU choices require a compatible hardware adapter. Initialization failures fall back to native CPU rendering, and Settings shows the active backend.

- **Every row icon now comes from the OS icon theme:** rows without an application icon no longer show a glyph of our own. On Windows and Linux, Processes, Details, Users, Startup and App History paint the platform's own default application icon instead — on Windows the shell's generic `.exe` icon (the "no icon defined" window glyph Explorer and Task Manager show), on Linux the desktop theme's `application-x-executable` icon. The accent-colored rounded square that `Memory Compression`, `System Interrupts`, `smss.exe` and other path-less kernel rows used to show is gone; icon-less system images (`lsass.exe`, `winlogon.exe`, `ntoskrnl.exe`) and path-less pseudo-processes now render the same OS glyph. Row icons are also never invented for a row that has no image. macOS has no OS icon source in this backend yet, so its icon cells stay empty (tracked in `llm-wiki/known-debt.md`).

### New

- **Linux application icons from the desktop icon theme:** on Linux, rows on the Processes, Details, Users, Startup and App History pages now resolve each application's icon through the freedesktop icon theme spec — the `.desktop` entry's `Icon=` matched by `Exec=` basename or desktop-file id across the XDG data dirs, then the current GTK icon theme (with its `Inherits` chain), `hicolor`, and the legacy pixmaps dir; PNG icons are decoded and capped at 64 px — instead of always showing the placeholder glyph.

### Fixed

- **Unix process actions:** Linux and macOS confirm that the sampled process generation remained the same across the telemetry refresh. Linux keeps the native boot-relative start ticks stable across system clock corrections.
- **Application icon loading:** Startup icon paths are resolved in the background. Linux resolves bare Startup commands and reads the current X11 session icon theme. Missing icons retain their retry delay when the texture cache is full.

- **App History rows no longer show Explorer's folder icon:** rows whose app had no known executable store a blank icon path, and the shell answers an empty name with the icon of the *current directory* — the yellow folder glyph. Blank history values are dropped during load, and bare names are filtered before Windows shell extraction. Those rows fall back to the running process’s icon or the OS default application icon. The Windows sampler also no longer stores an empty image path in the first place.
- **Process icons no longer randomly revert to the placeholder:** the icon texture cache evicted arbitrary (HashMap-iteration-order) entries once it passed its 512-icon cap, so on-screen rows could lose a just-loaded icon and flash the placeholder; eviction is now true LRU, a repaint is requested whenever textures are uploaded (the last batch no longer waits for an unrelated repaint), and a dead icon worker thread is respawned on the next request.
- **Windows shell icons no longer intermittently come back empty:** `SHGetFileInfoW` returns no icon when several threads extract at the same time, and needs a COM apartment on the calling thread; extraction is now serialized process-wide and initializes COM per thread, so a row does not lose its icon (and fall back to the generic one for 30 s) for no visible reason.
- **Kernel pseudo-process rows and the file actions:** the fabricated `System` → `ntoskrnl.exe` / `Registry` → `regedit.exe` name mapping is gone. It gave `Registry` an icon Windows itself does not show, and — because the same string doubled as the row's executable — enabled **Open file location** / **Properties** for processes that have no file (they failed or opened nothing). Pseudo-processes now show the OS default icon and those menu entries are disabled again, exactly as before.
- **Startup-page icons for env-var/`.lnk` commands on Windows:** the Startup tab's icon lookup now uses the same command resolver as the publisher/impact columns (expands `%VAR%`, resolves `.lnk` targets), so those entries get their real application icon instead of the placeholder.

- **Mock mode OS isolation:** `--mock` now wires an inert `MockActions` backend and skips the Windows Task Manager replacement check and Explorer restart path, preventing simulated UI actions from affecting real host processes or system state.
- **Concurrent settings and history save safety:** atomic file replacement (`replace_file`) now uses unique exclusive temp files (`create_new(true)` per PID/sequence) and cleans them up on failure instead of sharing a fixed `<name>.tmp` path across threads or multiple instances.
- **Installer shutdown PID-reuse TOCTOU:** `stop_running_gui` now opens each target `taskman.exe` process handle with query/terminate/synchronize rights first, verifies its full image path through that pinned handle, and terminates only the verified handle on timeout.
- **Session-scoped Windows Explorer restart:** Explorer restart now fails closed unless the target carries a verified creation timestamp matching the current desktop session's shell window (`GetShellWindow`), preventing cross-session Explorer termination from an elevated instance.
- **Sub-second PID-reuse identity protection:** process creation timestamps now preserve native 100-ns (`FILETIME` on Windows, microsecond `proc_pidinfo` on macOS, clock-tick `/proc/<pid>/stat` on Linux) resolution without ±1 s tolerance, `PlatformActions` checked/unchecked defaults fail closed cleanly, and Linux signals pin targets via `pidfd_open`/`pidfd_send_signal` (with identity-checked fallback when unavailable).
- **Recycled-PID process grouping:** Processes-tab tree parenting, flat same-image family grouping, Details search ancestor reveal, and same-image Windows service account inheritance now verify `is_plausible_parent`, keeping older orphan workers from attaching to a younger unrelated process or collapsing into shared `termination_targets`.
- **Windows service `ControlService` and restart errors:** stopping or restarting a service now passes writable `SERVICE_STATUS` storage instead of a null pointer to `ControlService`, and `Restart` propagates real stop failures rather than silently timing out in `wait_state`.
- **Renderer fallback, `EventLoop` recreation masking, and startup error diagnostics:**
  - `winit::event_loop::EventLoopBuilder::build()` now resets `EVENT_LOOP_CREATED` when backend initialization returns an error instead of leaving the process-wide guard set after no event loop was created.
  - GUI startup (`tm-app`) now aborts renderer fallback immediately on `eframe::Error::WinitEventLoop(_)` instead of retrying other renderers and overwriting the real display-server error with `EventLoop can't be recreated`, flushes early startup logs to disk on fatal failure, and reports a plain failure message naming each attempted renderer instead of `"no usable GPU renderer found: Some(...)"`.
  - Startup records which backend created the window and logs initialization failures before trying the next backend.
- **Linux glibc release cross-build discovery & static-musl startup hint:**
  - `build.py` now locates `zig` across `ZIG`, `PATH`, Python's `ziglang` package, and standard Windows install paths (`WinGet`, `Scoop`, `Chocolatey`, per-user/system Python), supplies `ZIG`/`PATH` to `cargo zigbuild`, cleans stale opposite-flavor (`-musl.tar.gz` vs glibc `.tar.gz`) Linux archives from `dist/`, and falls back from inaccessible WindowsApps `pwsh` aliases to `powershell` in `check_fork()`.
  - `tm-app` now appends an actionable static-musl note directing users to the glibc `linux-x86_64` build (or `--selfcheck`) whenever startup fails with `"Dynamic loading not supported"`.

## 0.1.31 - 2026-11-18

### Improved

- **"Restart" context-menu entry for Windows Explorer:** right-clicking a live `explorer.exe` row on the Processes or Details page now offers **Restart**, matching the top-bar Restart command shown when Explorer is selected — the same entry native Task Manager provides for the shell process.

- **Multi-engine GPU Performance page with Dedicated and Shared memory graphs:**
  - Replaced the single top GPU utilization graph with a 2×2 grid of per-engine charts (`3D`, `Copy`, `Video Encode`, and `Video Decode` by default, collapsing to one column on narrow windows), each with its own engine switcher dropdown, live percentage readout, and right-click menu. Added a persistent `Multiple engines (2×2)` toggle (`gpu_multi_engine`) and per-pane selections (`gpu_graph_engines`) in settings while keeping the single-graph mode available.
  - Added a **Shared GPU memory** rolling chart below **Dedicated GPU memory**, scaling against DXGI's `SharedSystemMemory` capacity on Windows, and updated the bottom GPU summary to show combined **GPU memory**, **Dedicated GPU memory**, **Shared GPU memory**, **Temperature** (via `D3DKMTQueryAdapterInfo` `KMTQAITYPE_ADAPTERPERFDATA`), **Driver date**, **DirectX version**, **Physical location**, **Hardware reserved** memory, and active non-grid engines.

### Fixed

- **"Delete usage history" confirmation dialog no longer opens oversized:** the dialog window now pins its outer size (420×124, stable window id) exactly like the End task confirmation, instead of falling back to egui's default window size (340×420), which made it render roughly three times taller than its content.

- **Background 30 FPS games (such as Fortnite) no longer falsely report "Not responding":**
  - Excluded non-interactive auxiliary top-level windows from application/hung tracking unless `WS_EX_APPWINDOW` is set: `WS_EX_NOACTIVATE` overlays/helpers, owned windows whose owner is already visible (`GW_OWNER`), `Shell_TrayWnd`, and non-desktop shell window bands (retaining UWP `ApplicationFrameWindow` / `CoreWindow` bands).
  - Resolved DWM `"Ghost"` windows back to the underlying hung window via `HungWindowFromGhostWindow` instead of blaming `dwm.exe`, and checked hosted UWP `CoreWindow` child handles directly instead of `ApplicationFrameHost.exe`'s shared frame.
  - Added bounded non-aborting `SendMessageTimeoutW(..., WM_NULL, SMTO_BLOCK, 200 ms)` verification (deduplicated per thread within a 600 ms scan budget) whenever `IsHungAppWindow` fires, so threads actively pumping at 30 FPS that trigger kernel `IsPumpingInputMsgs` false positives (e.g. via filtered `PeekMessage`) clear immediately instead of tripping `NotRespondingHold` while deadlocked/blocked and elevation-gated (`ERROR_ACCESS_DENIED`) hung windows remain detected.

- **In-window mouse movement no longer spins the CPU or repaints the full window:**
  - Stopped `egui`'s tooltip wait loop (`show_tooltips_only_when_still = false` in `tm-ui`) from requesting immediate `ControlFlow::Poll` repaints on every frame while the cursor moves over any tooltipped widget.
  - Replaced the row-wide `POINTER_TRACKING_HINT` with `POINTER_STABLE_RECT` (`egui-winit` #10) so table rows only repaint when crossing into a different cell or status glyph (and anchored row tooltips at the opening pointer position via `hover_text_at_fixed_pointer` instead of chasing cursor jitter), while charts (`Rect::NOTHING`) keep smooth readout tracking.
  - Fixed `hover_target_changed` in `egui-winit` to compare `(contains_pointer, click, drag)` signatures so approaching buttons within `interact_radius` still highlight, cached the previous pass's signature per `(pass_nr, pos)`, short-circuited coalesced moves before hit-testing, coalesced consecutive `PointerMoved` events when no button is down, and cached the display refresh interval for 2 s (invalidated on move/resize/scale/focus) to avoid repeated `EnumDisplaySettingsExW` calls.
  - Added 64×64 tile damage tracking in `egui_software` and `eframe`'s software backend (`present_with_damage` when `buffer.age() == 1`, skipping `present` on zero dirty tiles, and forcing a full present once the window is visible after startup or restore from tray/minimized/occluded) so hover changes and periodic refreshes no longer clear, rasterize, and `BitBlt` all pixels on screen.
  - Skipped installing the taskbar monitor's foreground `EVENT_OBJECT_LOCATIONCHANGE` hook on TaskMan's own process (`sync_foreground_hook` in `tm-platform`), notifying the monitor on TaskMan's own window moves/resizes instead, and avoided per-frame string allocations in `sync_taskbar_monitor`.
  - Added `TASKMAN_INPUT_STATS=1` diagnostics (per-second `CursorMoved` decision counts, software pass/paint/present timings, tile-damage counts, top `repaint_causes()`, and one-shot AccessKit activation logging).

## 0.1.30 - 2026-11-17

### New

- **2 s update speed option:** the Settings dialog's Update speed block now offers a `2 s` choice between Normal (1 s) and Low (4 s), in addition to the existing High, Normal, Low and Paused values. It persists in the config as `update_speed=2s` and makes the engine and update-speed-driven pages sample every two seconds; pages with a longer floor (Services: 5 s) keep that floor, and Paused still freezes updates.

### Fixed

- **Mouse movement outside the TaskMan window no longer raises CPU load while the window has focus:** winit registers all mice and keyboards for raw input with its default `DeviceEvents::WhenFocused`, so on Windows every mouse packet system-wide arrived as `WM_INPUT` while any TaskMan window was in the foreground — even with the cursor 100% outside the window — and each packet was dispatched through the UI thread (and could even trigger a full repaint when the tracked pointer position was stale). The vendored egui fork now unregisters raw device input when the event loop is created (`listen_device_events(DeviceEvents::Never)`); egui receives pointer movement from ordinary window cursor events, so hover, drags and tooltips are unchanged. Measured on the live app with synthetic ~5 kHz mouse movement outside the focused window: ~0.6 cores before, at idle level (~0.04–0.15 cores) after; at a realistic 1 kHz a minimal eframe app went from ~0.14 cores to ~0. Movement over the window itself still repaints per move and is unchanged.

## 0.1.29 - 2026-11-17

### Fixed

- **Process Properties I/O no longer disturbs the inspected process or mislabels its files:** reading each open file's position used to write that position back into the file object the target process shares with TaskMan, so a write the target made at that moment could be rewound; positions are now only queried. Access rights are now read from the handle actually inspected instead of from the earlier handle snapshot, so a handle the target closed and reused in between can no longer make a write-only file show up as read/write (with its byte counts then shown as unavailable).
- **Taskbar stats no longer blink out when a layout check fails:** a timed-out or momentarily empty UI Automation recheck of an unchanged taskbar (common while Explorer is busy or the system is loaded) used to discard the confirmed layout and hide the stats for at least half a second. The widget now stays in place, click-through, on its last confirmed layout while the scanner retries with backoff, and only hides if three consecutive rechecks fail (about 3.5 s). Taskbar geometry, DPI or identity changes still discard the layout immediately.
- **Taskbar stats stay visible with an auto-hide taskbar over maximized windows:** with auto-hide enabled, every maximized window's frame covers the whole monitor, so the widget treated it as a fullscreen app and stayed hidden when the taskbar was revealed. Maximized windows with a standard title bar no longer count as fullscreen, matching how Windows itself keeps revealing the taskbar over them.
- **Taskbar stats values no longer freeze during layout revalidation:** while taskbar button positions are being re-confirmed, new CPU/RAM/network values are now drawn in place at the unchanged footprint instead of waiting for the scan to finish.
- **No single-frame overdraw when the stats move under a menu or topmost window:** a new or growing cut-out (or a hide) is now applied before the moved or resized frame is presented, and a vanishing cut-out is removed only afterwards.
- **Taskbar stats occlusion handling is low-overhead:** occlusion checks reuse the occluder rectangles from the same window enumeration rather than running a second full `EnumWindows` pass, and sub-2-pixel jitter in a popup frame no longer reinstalls the window region, avoiding needless desktop compositor work.
- **Taskbar stats no longer vanish behind overlapping windows:** a partially covered widget now stays visible and is clipped around each overlapping window's frame with a Win32 window region instead of hiding entirely, so the Windows 11 taskbar right-click menu and an always-on-top Task Manager moved a few pixels over the display no longer blank the whole overlay. It still hides when fully covered, when the tray is missing, or when clipping is unavailable, and clears the region as soon as the occluder disappears. The invisible XAML drop-shadow that Windows 11 taskbar flyouts render inside their HWND frame is no longer subtracted from the widget region, so opening the taskbar context menu no longer cuts off the top row of the stats.
- **Taskbar monitor transient disappearances on window switches and tray updates:**
  - Stopped `TrayNotifyWnd` width/position adjustments (such as IME mode indicators, microphone/location privacy icons, or notification tray icons appearing/disappearing when switching windows) from invalidating the UI Automation occupancy cache and hiding the taskbar stats for `120–280 ms`. Only core taskbar geometry changes (`Shell_TrayWnd` identity, `taskbar_rect`, or DPI) now force a hard cache reset; `TrayNotifyWnd`-only changes keep the widget visible, immediately recompute placement against the updated `tray_notify_rect` and cached button rectangles in click-through mode (`WS_EX_TRANSPARENT`), and revalidate via UI Automation in the background.
  - Hardened the background UI Automation scanner against COM timeouts, transient scan failures, and burst starvation: raised `CUIAutomation8` connection/transaction timeouts from `50 ms / 80 ms` to `150 ms / 250 ms`, added immediate one-time session re-initialization on the first scan failure (including any per-element `GetElement` / `CachedBoundingRectangle` failure so partial button lists are never published as complete) before entering progressive backoff, and allowed completed post-invalidation scans superseded by a soft recheck to populate an empty cache (`current = false`) rather than leaving the cache empty across event bursts.
  - Eliminated false fullscreen and occlusion hides: scoped `SHQueryUserNotificationState` (`QUNS_RUNNING_D3D_FULL_SCREEN` / `QUNS_PRESENTATION_MODE`) suppression to foreground windows actually ordered above `Shell_TrayWnd` on the taskbar's monitor, ignored click-through/alpha-0 foreground overlays, verified `saw_tray` (With a mid-scan band-change retry) before trusting a Band-1 occluder in `EnumWindows` so transient `Shell_TrayWnd` promotion to Band 6 (`ZBID_IMMERSIVE_MOGO`) cannot misclassify normal Band-1 windows as above-tray occluders, and armed the 500 ms recovery timer whenever `tray_missing_in_enum` hides the widget.
  - Hooked `EVENT_OBJECT_DESTROY` in the global visibility hook (`LIVE_OCCLUDER_HWND`) so destroyed popup menus and tooltips wake the taskbar monitor immediately even when Windows omits `EVENT_OBJECT_HIDE`, scoped `EVENT_SYSTEM_MOVESIZEEND` layout rechecks to `Shell_TrayWnd`, allowed `TaskbarCreated` / `SHELLHOOK` / theme broadcasts through UIPI when running elevated (`ChangeWindowMessageFilterEx`), and cleared stuck hover highlights when a modal popup steals `WM_MOUSELEAVE`.
  - Filtered non-finite (`NaN` / `±∞`) CPU, RAM, and network rate values to unavailable (`"—"`) instead of fabricating `"0 B/s"`.

### Improved

- **Taskbar stats cost Explorer far less work on window open/close:** taskbar layout rechecks triggered by shell and taskbar notifications are now debounced into a single scan once the burst has been quiet for 300 ms (at most 1 s later), instead of one cross-process UI Automation walk of the taskbar every 80 ms during the burst plus a separate settle rescan. Each walk was measured at roughly 15 ms and about 9 ms of Explorer CPU; startup, invalidation, failure retries and returning from fullscreen still scan immediately, and no scans run while a fullscreen app suppresses the widget.
- **Half the mouse-move wakeups while a fullscreen game is in front:** the foreground-window location hook also receives every cursor move (about 100 M CPU cycles per second of continuous mouse movement). The fullscreen suppressor's thread no longer gets a second, identical location hook when it is the foreground thread (the usual game case); the dedicated hook is installed only when foreground moves to another thread.
- **Fewer cross-process calls per taskbar refresh:** the auto-hide state (`ABM_GETSTATE`, a synchronous message to Explorer that waits on a hung Explorer) is only queried when the taskbar geometry actually looks slid away, and the session-wide fullscreen state query only runs when the foreground window is ordered above the taskbar.
- **Diagnostics for disappearances that are not hides:** a DWM/shell cloak of the taskbar stats window itself (for example during a virtual-desktop switch animation) is now logged at debug level with its cloak reason; the system-wide hooks skip TaskMan's own windows, so these were previously invisible in the logs.
- **Taskbar monitor CPU/GPU overhead and engine sampling isolation:** Unified the per-refresh Z-order, fullscreen, occlusion, and topmost-thread `EnumWindows` passes into a single stack-buffered pass (`ClassNameBuf`, checking `DWMWA_CLOAKED` before `OpenProcess`), cached DirectWrite text formats, static glyph layouts (`↑`, `↓`, `CPU:`, `RAM:`, `C:`, `R:`), sample widths, rendering params, and Direct2D brushes across ticks, skipped redundant DirectWrite layout measurement when metrics and core geometry are unchanged, unhooked topmost-thread WinEvent hooks while disabled or fullscreen-suppressed, and stopped taskbar monitor visibility transitions from re-applying identical sampling intervals or forcing off-schedule full-system engine refreshes while the main TaskMan window is already open.

## 0.1.28 - 2026-11-16

### Improved

- **Faster taskbar monitor reappearance when Alt+Tabbing out of fullscreen:** Alt+Tabbing or switching away from a fullscreen window now restores the taskbar stats display immediately whenever the taskbar geometry and DPI are unchanged, instead of discarding the cached layout and waiting for a fresh UI Automation scan. The widget reappears click-through (`WS_EX_TRANSPARENT`) on its cached placement while UI Automation verifies taskbar button positions in the background, tracks the suppressing fullscreen window across focus handoff, and runs a short bounded transition check if Windows finishes clearing fullscreen Z-order or D3D state slightly after focus changes. Changed taskbar geometry, failed scans, or a full taskbar still wait for fresh UI Automation confirmation.

### Fixed

- **Taskbar monitor hidden during Windows 11 Task View (`Win+Tab`):** kept the taskbar stats display visible when opening Task View / virtual desktop overview by treating Windows 11 Task View overlay canvases (`XamlExplorerHostIslandWindow`, `MultitaskingViewFrame`, and `Windows.UI.Core.CoreWindow`) owned by `%SystemRoot%\explorer.exe` and verified Windows shell host binaries as non-occluding overlays, while still suppressing or hiding behind regular apps, fullscreen File Explorer (`CabinetWClass`), menus, tray overflow, and tooltips.
- **Delayed taskbar monitor reappearance after closing a fullscreen window:** hooked object lifecycle (`EVENT_OBJECT_DESTROY`..`EVENT_OBJECT_HIDE`) and cloaking (`EVENT_OBJECT_CLOAKED`..`EVENT_OBJECT_UNCLOAKED`) events on the tracked fullscreen suppressor thread plus top-level cloak/uncloak events, queued immediate fullscreen wakes on hide/cloak/destroy transitions, and tuned the bounded fullscreen-exit transition recheck (`10 ms × 70`) so slower window teardown or D3D fullscreen exit does not fall back to the `300 ms` settle timer or `5 s` hidden interval.
- **Taskbar monitor UIA failure spin, re-entrancy safety, and background topmost occlusion:**
  - Stopped repeated 80 ms UI Automation retries and message-thread wakes when taskbar button layout is unavailable across consecutive scans (`None` before and after), applying progressive failure backoff (`500` ms -> `1` s -> `2` s -> `5` s) queued directly inside the UIA worker so recovery continues even when sampling is paused while still waking immediately whenever valid button geometry disappears or a geometry change arrives.
  - Eliminated Rust aliasing UB (`&mut WindowCtx` across synchronously re-entrant Win32 calls and `TrackPopupMenuEx`'s modal menu loop) in the taskbar monitor window procedure via `RefCell` interior mutability (`WndProcState`), queuing re-entrant refresh/layout/theme/close flags until the outer borrow drops and guarding against nested context menus.
  - Added a bounded 500 ms topmost-occlusion check (`TOPMOST_RECHECK_TIMER_ID`) active only while the Band-16 widget is visible or occlusion-hidden so background windows promoted to `HWND_TOPMOST` without move, size, activation, WinEvent, or `SHELLHOOK` notifications are detected, and clear occlusion of the blocked placement candidate (`last_occluded_rect` before `last_rect()`) restores visibility cleanly even when paused.
- **Taskbar monitor visibility with Windows 11 Start, Search, and shell flyouts open:** Opening the Windows 11 Start Menu, Search, or tray flyouts no longer hides the taskbar stats. On Windows 11, opening Start or Search promotes `Shell_TrayWnd` into immersive band 6 (`ZBID_IMMERSIVE_MOGO`), which `EnumWindows` omits from non-immersive callers (`tray_missing_in_enum`), and places `Windows.UI.Core.CoreWindow` overlay canvases (`StartMenuExperienceHost.exe`, `SearchHost.exe`, `SearchApp.exe`, `ShellExperienceHost.exe`, `ShellHost.exe`) in band 6 above the taskbar. Occlusion and fullscreen scans now skip lower-band windows (`band < tray_band`), keep Band-16 stats visible while a live `Shell_TrayWnd` resides in an elevated band (> 1) omitted by `EnumWindows`, ignore those shell host `CoreWindow` canvases (while still hiding behind genuine overlapping popup menus such as `#32768` or `Xaml_WindowedPopupClass`), and ignore cross-band higher windows in band-1 fallback ordering.
- **Taskbar monitor focus flicker eliminated via elevated window band:** Clicking the taskbar after another window had focus no longer flashes or briefly hides the taskbar stats text. On Windows hosts supporting `CreateWindowInBand`, the unowned taskbar monitor now runs in window band 16 (`ZBID_GENUINE_WINDOWS`) instead of sharing band 1 with `Shell_TrayWnd`, preventing taskbar activation from momentarily raising `Shell_TrayWnd` over the widget before async hooks run—without Explorer ownership or input-queue attachment. Overlapping popup menus, tooltips, and always-on-top windows above the taskbar hide the widget while overlapping its footprint, its own right-click context menu anchors just outside the taskbar edge so menus stay unobscured, and hosts denying band 16 fall back cleanly to standard band-1 Z-order tracking.
- **Taskbar monitor click flicker:** Opening/restoring TaskMan and taskbar control notifications now keep the existing display visible and stationary while layout is revalidated, temporarily passing clicks through to protect controls underneath. Fresh results restore interaction or reposition/hide the display; failed scans and actual taskbar geometry changes still hide it. Focus-time stacking repair runs before queued layout/render work, ignoring hidden/cloaked bookkeeping windows while staying below visible popups. The monitor remains unowned and keeps its input queue independent of Explorer.
- **Taskbar monitor isolation and background work:** The Windows taskbar monitor no longer shares an input queue with Explorer through cross-process window ownership. It follows taskbar Z-order without modifying Explorer, hides if safe positioning is denied, and restores the five-second background sampling interval whenever both the main window and taskbar monitor are hidden. Showing the monitor requests a fresh sample while preserving Pause.
- **Taskbar button access and visibility checks:** The monitor stays hidden until UI Automation confirms taskbar occupancy, discards failed or stale layout results, and no longer places itself over buttons when layout information is unavailable. Z-order regression checks now handle desktops with more than 128 intervening windows.

## 0.1.27 - 2026-11-15

### Fixed

- **Taskbar monitor vertical, small-bar, and accent-color handling:** The Windows taskbar performance monitor now stacks network and CPU/RAM sections vertically when a left- or right-pinned vertical taskbar is narrower than side-by-side columns, steps down font size (down to `6.5` pt) when needed to fit short horizontal or narrow vertical taskbars without clipping or `clamp` panics, and hides cleanly rather than overflowing if the taskbar remains too narrow. In `Auto` color mode, contrast detection now also evaluates Windows `ColorPrevalence` and `DWM\AccentColor` luminance on `WM_SETTINGCHANGE` and `WM_DWMCOLORIZATIONCOLORCHANGED` so dark or light accent-colored taskbars get matching text contrast without screen pixel reads.
- **Taskbar monitor visibility while holding Alt+Tab in fullscreen apps:** The Windows taskbar performance monitor no longer pops up while holding `Alt+Tab` over a fullscreen game or app when the taskbar itself remains hidden behind the fullscreen window. Visibility detection now checks Z-order for uncloaked, non-transparent fullscreen windows still sitting above `Shell_TrayWnd` even after the task switcher takes foreground focus, and non-topmost demotion keeps the widget anchored right above `Shell_TrayWnd`.

## 0.1.26 - 2026-11-14

### Improved

- **Collision-free Windows taskbar monitor placement:** The taskbar stats overlay now inspects visible `Shell_TrayWnd` UI Automation bounds on a dedicated event-driven MTA thread and places itself into open taskbar space—stepping past XAML Widgets/Copilot controls beside the tray, relocating with hysteresis to an open alternate gap (such as the left side of a crowded centered Windows 11 taskbar), switching to a narrower compact layout (`C`/`R` labels) when tight, and cleanly hiding instead of overlapping taskbar buttons if the taskbar fills end-to-end (with `TrayNotifyWnd`-relative fallback if UIA is unavailable).

## 0.1.25 - 2026-11-14

### New

- **Windows taskbar performance monitor:** Added an optional taskbar overlay in **Settings** that renders live CPU usage, RAM usage, and total network upload/download rates next to the notification tray using software Direct2D/DirectWrite + `UpdateLayeredWindow` (without `GetDC(NULL)`/`GetPixel` screen reads or Explorer `SetParent` hooks). Supports toggling individual metrics, font family/size, network speed units (`Auto`, `KB/s`/`Kbps`, `MB/s`/`Mbps`, Bytes/s vs bits/s), and `Auto` (taskbar theme) or custom RGB text color; automatically hides when the taskbar auto-hides or a fullscreen window covers its monitor, and keeps TaskMan alive in the system tray on window close while enabled.
- **Row spacing option in Processes and Details overflow menus:** Added a **Row spacing** (**Normal** / **Compact**) submenu to the top-right `…` menu on both the Processes and Details pages. Processes defaults to **Normal** (32 px) and Details defaults to **Compact** (20 px), and each page's choice is persisted independently in `config.ini`.

### Changed

- **Installer post-install launch enabled by default:** The "Launch Task Manager when setup completes" checkbox in `taskman-setup.exe` is now ticked by default (and silent CLI installs launch Task Manager unless `--no-launch` is passed).

## 0.1.24 - 2026-11-10

### New

- **Per-file read and written byte tracking in Process Properties I/O dialog:** Added a sortable file activity table below the I/O graphs and summary counters in the Process Properties dialog. The table enumerates open and active files for the inspected process, displaying exact amounts read and written, total transfer size, and on-disk file size. Users can interactively sort by written most, read from most, total transfer, file size, or filename (toggling ascending/descending order with indicators), filter files with a live search box, and access context-menu actions to open the file location in Explorer, copy the path, or open file properties.
- **Process Properties I/O page with inter-process (IPC) telemetry:** Added a dedicated "I/O" tab to the Process Properties dialog featuring Process Hacker / System Informer style rolling history graphs for Read (yellow), Write (purple), and Inter-Process / Other (cyan) I/O, along with a "Disk & Inter-Process I/O" table breaking down cumulative operation counts (Reads, Writes, Other), cumulative transfer bytes, interval deltas, and current transfer rates. Inter-process I/O captures operations not involving physical disks (such as named pipes, ALPC, device controls/IOCTLs, and socket communications) read directly from the Windows kernel process table's `IO_COUNTERS` block without requiring elevated process handles.

### Improved

- **Process Properties title and heading process name alignment:** The title bar of the Process Properties dialog and the program heading on the General tab now display the executable process name (e.g. `explorer.exe`) rather than the localized process description (e.g. `Windows-Explorer`).
- **Process Properties I/O tab cleanup and files table path column:** Removed the redundant "Options" dropdown menu button and the elevation "Protection" label along with the vertical gap below the I/O summary table. The files table now includes a dedicated "Path" column with interactive sorting and truncated path display, and right-clicking any table entry opens a context menu with "Copy" (copying active text selection or cell text), "Select all" (selecting text in that entry), and "Open file location" (opening Windows Explorer with the target file preselected).
- **Parent process name and binary display on Process Properties:** The Parent process row on the General tab of the Process Properties dialog now displays both the friendly process name and the executable/binary name alongside the PID (e.g. `Services and Controller app (services.exe) (1496)` or `Userinit Logon Application (userinit.exe) (5428) (Non-existent process)`), rather than only the friendly description or a raw numeric PID. For elevated processes, system services, and processes in other sessions, parent process resolution routes through the authenticated LocalSystem elevation service (`TaskmanCore`) via protocol v11 `ProcessSecurityInfo` with verified creation identity, resolving the parent process handle, image path, binary name, and FileDescription even when non-elevated GUI tokens are denied access. When the parent process has terminated (such as `userinit.exe` for `explorer.exe`), resolution automatically falls back from standard Win32 format to native NT image paths (`PROCESS_NAME_NATIVE`) on lingering kernel process objects and inspects `GetExitCodeProcess != STILL_ACTIVE`, accurately discovering the parent binary name and marking it as terminated, supported by an in-session bounded process history cache and `CpuLoadSampler` kernel-table parent PID fallbacks.
- **Process Properties I/O graphs theming and pinned hover readout:** Process Properties I/O tab graphs now match the styling and theming of the Performance page for disks: dark/light adaptive sunken inset card surfaces (`pal.card_bg_sunken` to visually distinguish chart cells from the modal dialog window background), subtle gridlines, and coordinated series colors (green for Read, amber for Write, and teal for Inter-Process/Other) with translucent area fills, replacing retro green-on-black canvases. Cursor hover tooltips now appear directly at the pointer position with series swatches, and stay pinned to the inspected sample timestamp across rolling graph updates until the pointer is moved again. In the Disk & Inter-Process I/O table, the values for the trailing "Other (IPC)" column now use measured bounded cell allocations so their spacing matches the clean 16 px gap of the Read and Write columns instead of stretching to the window border.

### Fixed

- **Process Properties I/O handle access for services and system processes:** Resolved `OpenProcess: Zugriff verweigert (0x80070005)` errors when opening the I/O tab for services (such as background services) or system processes. File I/O queries now route through the authenticated LocalSystem elevation service (`TaskmanCore`) via protocol v10 `ProcessFileIo` endpoint, allowing an unelevated GUI to inspect open files and read/write byte positions for services. For processes where handle duplication is restricted by the kernel (such as PID 4 System or protected PPL processes), queries fall back to reading process-level kernel `IO_COUNTERS` via `PROCESS_QUERY_LIMITED_INFORMATION` or `SystemProcessInformation` without failing, rendering file availability as unavailable rather than reporting an error.
- **Process Properties I/O per-file attribution honesty and accuracy:** Eliminated false byte counts in the file list on the Process Properties I/O tab, where write-only file handles on existing files previously fabricated their entire file size as written bytes, and read/write handles duplicated their seek pointer into both columns and double-counted in total. Handle pointer offsets are now strictly separated from cumulative transfer counts, read/write access is accurately differentiated, and an explanatory tooltip and non-file I/O notice clarify why kernel process I/O (network sockets, named pipes, IPC, and closed temporary files) in the graphs above exceeds the open disk file handles below.


## 0.1.23 - 2026-11-03

### New

- **Batch process dump creation for multi-selections:** When multiple processes
  are selected in either the Details or Processes tabs (or when right-clicking an
  aggregate process group), the "Create dump file (N)" command prompts for a target
  directory via a folder picker and creates memory dumps sequentially for all
  selected processes (`<name>_<pid>_<timestamp>.dmp`). A live progress modal
  shows current file progress, overall completion (`[i/N]`), transfer rate, and
  responsive cooperative cancellation.

### Improved

- **Process command-line hover for all processes:** Hovering over the Name or Command Line columns on the Processes and Details tabs now reliably spawns a tooltip for every concrete process, falling back to the executable path or image name if an explicit command line was not recorded or restricted, while keeping uncollapsed process groups quiet and preventing truncated names from suppressing command-line visibility.

### Fixed

- **Battle.net name rendering and Unicode dot leaders:** The friendly process description for Battle.net (`Battle.net.exe`) previously rendered a missing glyph tofu box placeholder (`▢`) instead of a period because Blizzard's PE `FileDescription` metadata uses the Unicode ONE DOT LEADER (`\u{2024}`) rather than an ASCII period, and Windows' `Segoe UI Variable` lacks that glyph. Version string extraction now normalizes Unicode dot leaders (`\u{2024}`) to ASCII periods for reliable rendering, search filtering, online searches, and clipboard copying; in addition, `Segoe UI Symbol` (`seguisym.ttf`) has been added as a system fallback font in `tm-ui` so arbitrary punctuation and mathematical symbols in process names and telemetry render properly.
- **Process properties text selection and context menu:** Selecting text with the left mouse button across labels and property rows in the Process Properties dialog was previously discarded immediately upon right-clicking because pointer interaction unconditionally collapsed the selection. Right-clicking now preserves the active selection and opens a context menu offering "Copy" (copying the marked text, or the row's full value if nothing is selected) and "Select all" (selecting all text in that property row).
- **Foreground and input focus over fullscreen 3D games when restored from minimized:** When TaskMan
  was evoked via Ctrl+Shift+Esc while minimized to the taskbar and a borderless or exclusive
  fullscreen 3D game (such as DOOM Eternal) held focus, the window would visually render on top
  but input and mouse clicks were still captured by the game because Windows denied foreground
  transfer to a target thread without merged input rights and cursor clipping remained active.
  `force_foreground_attached` now merges both the worker and target threads with the foreground
  queue for the activation, waits for the asynchronous transition to complete before detaching,
  and releases Win32 cursor clipping (`ClipCursor(None)`).
- **Search bar focus indication on window restore/activation:** Fixed an issue
  where the search bar intermittently lacked its blue focus ring and blinking text
  caret despite accepting keyboard input when the window was activated or restored
  from the system tray, taskbar, or title bar. Synchronizing Win32 focus on the
  foreground window ensures viewport focus state and caret animation reflect
  active keyboard focus immediately.
- **TCP listener state and remote peer on Windows 11:** Listening sockets
  on modern Windows 11 builds, which report `dwState = 0` via `GetExtendedTcpTable`,
  are now properly recognized as `Listen` rather than raw state `0`, and placeholder
  endpoints (`0.0.0.0:0` or `[::]:0`) are no longer exposed as active remote peers.
- **Table hover tooltips:** Hovering over metric columns (such as CPU, Memory, Disk,
  or Network) in the Processes and Details tabs no longer displays the process command-line
  tooltip over the entire row, restricting command-line tooltips to the Name and Command Line
  columns.
- **Process metadata consistency across timestamp skew:** Base priority, session ID,
  working set, handle count, and thread count in `CpuLoadAccountant` now tolerate the same
  1-second rounding discrepancy between `sysinfo` process creation times and native kernel
  process tables as process lifetime checks, preventing intermittent telemetry drops.
- **App history multi-core scaling:** Fallback CPU usage accumulation when cumulative
  process CPU time is unavailable now scales system-normalized CPU percentages by the
  machine's logical core count, avoiding core-count-factor under-reporting.

## 0.1.22 - 2026-10-26

### New

- **Thread search:** Process Properties now has the same live filter-style
  search box on Threads that Modules already offered. It matches decimal and
  hexadecimal thread IDs, hexadecimal start addresses, `module+offset`, the
  module path, priority, state, activity, CPU percentage, and CPU time.

### Improved

- **Process command-line hover:** Processes and Details show an available
  command line when hovering a process, even when its text is not clipped.
- **Thread start addresses for elevated processes:** Process Properties now
  asks the authenticated LocalSystem core service for thread start addresses
  and cycle counters that the unelevated GUI cannot read itself. This fills
  the previously blank fields for targets such as Windows Task Manager while
  preserving honest "—" values when Windows still refuses access. The page
  reports how many thread records remain partial, sorts Start address by the
  numeric address instead of the displayed module name, and keeps the
  handle-free local read as a fallback when the service is unavailable.
- **Executing-module evidence:** Modules now shows Code samples and Sample
  share from an on-demand privileged system-profile ETW window. Samples are
  attributed to the module ranges of the exact process, so an injected hook or
  overlay such as RTSS's `rtsshooks64.dll` can show execution evidence even
  when it starts no threads of its own. These are sampled execution/share
  evidence, not exact CPU-time attribution; lost or unknown ETW loss renders
  counts as lower bounds and never turns missing evidence into a zero.
- **Protected-process module inventory:** when ToolHelp cannot open a target's
  module list, the LocalSystem service reconstructs it from kernel loader
  load/unload and rundown events, including the legacy load-only, compact, and
  current full Image_Load layouts. This covers protected targets such as
  `csrss.exe`, which deny direct module enumeration. The first request starts
  the rundown and the next refresh exposes the completed list; target decode,
  loss, or completeness failures remain unavailable instead of showing a
  partial list.
- **Core-service profile privilege:** the LocalSystem broker now whitelists
  `SeSystemProfilePrivilege` alongside `SeDebugPrivilege`. Without it, Windows
  denied every profile `StartTrace` with `ERROR_PRIVILEGE_NOT_HELD`, leaving
  Code samples unavailable for every process.
- **Injected overlay module semantics:** The Modules page now labels its count
  as threads started in the module and explains that a loaded hook or overlay
  DLL, such as RTSS's `rtsshooks64.dll`, can correctly show zero. Those DLLs
  execute on existing game/render threads rather than creating threads that
  start inside the injected module; the new code-sample columns provide the
  complementary execution evidence.
- **Thread and module activity reporting:** Process Properties now distinguishes
  threads that are currently running, ran recently, are provably idle, or are
  still being observed. The Threads page shows cumulative CPU time plus
  current and observed-window average CPU, kernel/user time, cycle details,
  sample age, and elapsed idle time. The Modules page labels its verdict as
  origin-thread activity and explicitly distinguishes own threads from no own
  threads, loading, unavailable data, and unknown start addresses.

### Fixed

- **Process row tooltips:** hover information on Processes and Details now
  appears near the pointer instead of at the left edge of the row.

- **False thread and module activity:** Ready, Standby, and DeferredReady
  threads no longer count as having executed. Activity observed across Paused
  mode, another properties tab, sleep, or another long sampling gap is now
  re-observed instead of being reported as recent; unchanged counters across
  such a gap remain valid idle evidence.
- **System and service process account names in CI / domain environments:**
  `sysinfo`'s user enumeration falls back to the LSA logon session user name
  when its internal `LookupAccountSidW` query fails to allocate a domain buffer.
  In elevated Windows Server/Azure runner environments, this reported the computer
  account (e.g. `runnerxyz$`) rather than `SYSTEM`. The sampler now canonicalizes
  well-known SIDs and computer account names from user enumeration to canonical
  account names (`SYSTEM`, `LOCAL SERVICE`, etc.) and pre-seeds well-known accounts.

### Changed

- **Core service protocol v9:** the service gains an identity-bound
  `ProcessModuleCodeSamples` request for sampled module execution and now uses
  the protected loader rundown for module inventory when direct access is
  denied. The app and service must be updated together.

## 0.1.21 - 2026-10-21

### New

- **Threads, Network and Services pages in Process Properties:** like System
  Informer, the properties dialog now lists a process's threads (TID, CPU,
  cycles delta, start address as `module+offset`, symbolic priority, state
  with wait reason), its TCP/UDP endpoints next to its live receive/send
  rates, and the services it hosts (double-click or "Go to service(s)" jumps
  to the Services page). The thread list also works for service and SYSTEM
  processes without administrator rights; their start addresses and cycle
  counts need thread access and read "—" where Windows denies it. All list
  pages refresh themselves while shown, at the update speed (frozen while
  paused), and F5 refreshes the open page.
- **Dormant threads and modules are marked:** a thread that went at least
  5 s without being scheduled once, and without using CPU time or cycles, is
  labelled *Dormant* and dimmed ("Hide dormant" filters them). On the Modules
  page, a module whose own threads are all dormant is marked the same way;
  a module that starts no thread of its own is never called dormant, because
  its code runs on other modules' threads.
- **Priority and affinity on the Processes page:** the context menu gains
  the Priority submenu and "Set affinity…" from Details. On a group row they
  apply to every member; a priority is ticked only when all members share it,
  and "Save priority for this program" is offered only when every member is
  the same program.

### Changed

- **Modules moved into Process Properties:** the module list, including
  unload, is now the Modules page of the properties dialog and gains Threads
  and Activity columns. It now updates itself — DLLs loaded later appear
  without a manual refresh — so its Refresh button is gone, as are the
  separate "View modules" context-menu entry and button. An unload confirmed
  during a refresh waits for it instead of failing.

- **One Performance card per physical disk:** disks are listed like Task
  Manager — "Disk 0 (C: D:)" — instead of one card per drive letter, which
  showed two volumes of one disk as two cards each claiming the whole disk's
  activity. Disks without a drive letter now get a card too (capacity rows
  are omitted for them). The core service protocol moves to v7, so the
  service must be updated together with the app.

### Fixed

- **List lost keyboard focus after any dialog:** after closing the End
  process confirmation, Process Properties or any other dialog, the row
  stayed selected but Delete and the arrow keys did nothing until it was
  clicked again. Focus now returns to the list (or whatever held it) when a
  dialog closes, including dialogs opened from a right-click menu.
- **Blue-filled confirmation buttons:** the action button of confirmation
  dialogs (End process, Unload module, service Stop/Restart, Apply affinity
  and the other two-button dialogs) was painted solid blue with a white ring,
  left over from an earlier theming attempt. It now looks exactly like the
  Cancel button; whichever button Enter would press carries a blue outline.
- **Ctrl+Shift+Esc did nothing in some games:** a game or tool with its own
  low-level keyboard hook could swallow the combo before TaskMan saw it —
  DOOM Eternal blocks Escape whenever Ctrl is held — so neither TaskMan nor
  Windows opened anything. TaskMan's hook now moves itself ahead of such
  hooks the moment Ctrl+Shift is pressed; all other keys still reach them
  unchanged. While TaskMan is the Task Manager replacement, tools that
  deliberately capture Ctrl+Shift+Esc (key remappers, kiosk software) no
  longer receive it.
- **Minimized TaskMan stayed behind fullscreen games:** with TaskMan's
  window minimized (rather than closed to the tray), Ctrl+Shift+Esc in a
  fullscreen game left it hidden behind the game. The window is now restored
  first and brought to the front afterwards.
- **Hotkey lost while TaskMan's window was frozen:** a press caught by the
  hook vanished when the window could not answer it. TaskMan now waits for
  the window to confirm, starts a fresh task manager when it provably hangs,
  and lets further presses reach Windows until the window responds again.
- **Hotkey dead until restart after Windows dropped the hook:** Windows
  silently removes a keyboard hook that answers too slowly even once. Any
  other way of opening the Task Manager (Start menu, taskbar,
  Ctrl+Alt+Del screen) now restores it.
- **GPU rows above the GPU total:** a process rendering on the software
  "Microsoft Basic Render Driver" (WARP/headless renderers, test runners)
  showed up to 100 % GPU while the column header read 1 %. The header and the
  Performance page leave that adapter out when a real GPU is present, but the
  per-process values still counted it. Per-process GPU utilization, engine
  label and GPU memory now cover exactly the adapters the totals come from.
- **GPU total understated under shared load:** an adapter's utilization was
  the busiest single process instead of the busiest engine, so two programs
  sharing the 3D engine at 60 % and 30 % read 60 % instead of 90 %. Engine
  load is now the sum of every process's share of it, matching Windows Task
  Manager; the per-engine graphs on the Performance page follow.
- **Group GPU above the machine total:** app families on the Processes page
  and session/app rollups on the Users page added up their members' GPU
  values, so a game on the 3D engine plus a video on the decoder could read
  130 %. Groups now report their busiest engine like the total does, and
  sorting by a resource column orders app rows by the values they show.
- **Search box lost focus on Left/Right:** moving the caret with the arrow
  keys jumped keyboard focus to the sidebar or a toolbar button, so the box
  dropped its blue frame and caret while still showing the text being
  edited (regression from 2026-09-27). The arrows now move the caret.
- **Search caret missing after keyboard focus:** focusing the search box
  with Ctrl+F, F6 or Tab, or switching back to the window, could leave the
  caret hidden for up to half a second; it now appears immediately.
- **DPC time counted as "Terminated processes":** the "System interrupts"
  row only subtracted interrupt time, so driver DPC load (network, audio,
  storage) showed up as CPU of terminated processes, often with an empty
  exit list. Interrupt and DPC time now come from the same per-processor
  records and window as the CPU residual they are split from.
- **Stale "Terminated processes" value:** a row held visible through quiet
  ticks kept showing the share that armed it (e.g. 35 % for ~4 s after a
  build ended under a 2 % CPU total); it now shows the current share.
- **Network total read too high:** the Processes/Users network header added
  receive + send across all adapters, so a full-duplex link at 60 % each way
  read 100 % and a virtual adapter (Hyper-V vEthernet, VPN) counted its
  physical adapter's traffic twice. It is now the busiest adapter in its
  busiest direction, and reads "—" when no adapter reports a link speed.
- **Loopback traffic in the per-process Network column:** local traffic to
  127.0.0.0/8 or ::1 (a local database or dev server) was counted as network
  traffic although it never reaches an adapter; it is now excluded, also from
  the Users and App history network totals.
- **Disk active time attributed across the wrong disk:** a process's Disk
  active time was its share of the service time summed over every disk,
  scaled by the busiest disk, so a process saturating a slow disk could read
  a few percent next to a busy fast disk, and two processes each saturating
  their own disk read 50 % apiece. Each process now gets its share of the
  disk that served it, scaled by that disk's own active time, and shows its
  busiest disk; app families and Users rows show their busiest disk instead
  of a sum. A reading carried over a very short refresh window now follows
  the disks' current activity instead of keeping its old percentage.
- **GPU engine column named the wrong GPU:** the Details "GPU engine" label
  used the adapter's internal node index, so every GPU read "GPU 0"; it now
  uses the GPU number shown on the Performance page.

## 0.1.20 - 2026-10-06

### Fixed

- **App icons on App History tab:** the App History ("App-Verlauf") page was
  the only table drawing the generic placeholder window icon instead of
  loading real application icons. The table now queries the icon cache using
  the recorded executable path or active process identity, matching the
  Processes, Details, Startup, and Users pages.

## 0.1.19 - 2026-10-06

### Fixed

- **Command line arguments for svchost and Windows services:** `svchost.exe` and
  other Windows background services running in Session 0 (SYSTEM, LocalService,
  NetworkService) frequently showed "—" in the Details Command Line column when
  TaskMan was run unelevated, because interactive processes cannot open those
  service hosts with `PROCESS_QUERY_LIMITED_INFORMATION` to query their process
  parameters. TaskMan now queries the Service Control Manager catalog for
  configured service binary command lines, properly showing arguments (e.g.
  `-k <group> -p -s <service>`) for svchost instances and services across the
  entire system. Search matching on command lines now works for services as well.

### Changed

- **Wi-Fi details are opt-in — no more Windows location prompts:** the SSID
  and signal-strength rows on the Performance network card were read through
  `WlanQueryInterface`, which Windows treats as precise-location data. On
  current Windows 11 that made TaskMan pop the one-time location permission
  prompt (once per build/executable identity) and re-surface in the
  "location in use" tray activity every few seconds, without consent ever
  yielding data. TaskMan now never touches location-gated APIs by default:
  the rows are collected only after enabling "Show Wi-Fi details" in
  Settings (the explicit action at which Windows may show its one-time
  consent prompt), only while the network card is actually on screen — never
  from the tray or another page — and at most once per 30 s. When Windows
  refuses the query, the card says so and links to the Location settings
  instead of silently dropping the rows.

## 0.1.18 - 2026-10-03

### Fixed

- **User name / Elevated for protected processes:** the Details rows of
  boot-critical Windows processes (smss, csrss, wininit, winlogon, services,
  lsass, dwm), kernel pseudo-processes (Registry, Memory Compression, Secure
  System) and the font/session hosts again resolve their owning account
  ("SYSTEM", "DWM-\<session\>", "UMFD-\<session\>") with their SID and
  elevation instead of showing "—" / "Unknown". A spoofed image name still
  earns nothing: only a verified Windows image or the kernel's own
  pseudo-process name is accepted as evidence.
- **Version metadata on localized Windows:** FileDescription / CompanyName are
  read from each file's own version-resource translation table instead of the
  English blocks only. Binaries that ship only a localized table (csrss and
  friends on a German Windows) used to lose their friendly name and company,
  which also disabled the Windows-image evidence behind the system-role
  fallbacks above.
- **Elevated after account inheritance:** a process that inherits a service
  account from a same-image service parent now reports the matching elevation
  and UAC virtualization instead of "Unknown".
- **End process tree killed unrelated processes:** a process whose original
  parent had exited was treated as a child of whatever process later received
  that recycled PID, so ending that process's tree could also end Explorer or
  any other long-running program. Descendants now come from one kernel
  snapshot of PIDs, parent links and creation times, and a "child" older than
  its parent is no longer part of the tree.
- **End process tree reported spurious failures:** children that exited on
  their own while the tree was being ended no longer turn a complete success
  into an error, and a failure to end the selected process itself is now the
  error shown instead of a child's.
- **"Process not found" errors:** actions on a process that has already exited
  report that it no longer exists instead of a raw "The parameter is
  incorrect" platform error.
- **CPU cache sizes:** the Performance CPU page divided every cache by the
  number of threads sharing it, so a Ryzen 7 5700X showed L1 256 KB, L2 2 MB
  and L3 2 MB instead of 512 KB, 4.0 MB and 32.0 MB. Each cache instance now
  counts once at its full size, as in Task Manager.
- **Virtualization row:** reports whether virtualization is enabled in the
  firmware (or a hypervisor is running) instead of whether the CPU merely
  supports it, which showed "Enabled" on machines where it is switched off.
- **GPU, disk and CPU-speed telemetry after hiding the window:** once the
  window had been hidden to the tray (or the consuming page left) for 30 s,
  these counters never came back for the rest of the session and showed "—".
  They now resume when they are needed again.
- **Disk counters for C: on a shared disk:** a volume that shared its physical
  disk with a later drive letter (C: and D: on one SSD) got no active time or
  transfer rates.
- **Process path after PID reuse:** a process whose PID previously belonged to
  an exited process no longer inherits that process's path, description,
  company or saved scheduling rules.
- **Network link speed:** adapters that report an unknown link speed (Wi-Fi
  Direct and some VPN adapters) no longer show an absurd multi-million Tbit/s
  speed or zero out network utilization.
- **Legacy icons on scaled displays:** icons without an alpha channel whose
  width is an odd multiple of 16 px no longer get a sheared transparency mask.
- **Users page "Sign out" froze the window:** choosing Sign out from a user
  row's context menu (or Enter on a row) deadlocked the UI thread.
- **Services page "Start" froze the window:** starting a service from a row's
  context menu deadlocked the UI thread.
- **Suspend/Resume reported success on failure:** suspending or resuming a
  process that refused it (access denied, already exited) now shows the error,
  with the completed count when only part of a selection failed.
- **Efficiency mode and Resume on grouped rows:** on a collapsed group such as
  a browser, the checkmark and "Resume" reflect any member, but the click only
  acted on the group's head process — clearing the checkmark could turn
  efficiency mode ON. The action now applies to every member of the group.
- **Startup impact sorting:** sorting by Startup impact now orders by the
  measured impact the column shows instead of leaving enabled entries in name
  order.
- **Unknown values shown as zero:** the GPU total above the Processes and
  Users tables reads "—" instead of "0 %" while no process has GPU telemetry,
  and an unknown socket or core count on the CPU page reads "—" instead of
  "0" (or a guessed "1").
- **App history inflated by tab switches:** after a tick without per-process
  network or CPU counters (another page shown, or the background service
  missing a tick), the next reading was counted from zero, so every return to
  Processes, Users or App history credited a program's entire traffic and CPU
  time since it started again — and saved it.
- **"Paused" update speed ignored at startup:** with Update speed set to
  Paused, the app came up sampling anyway while the menu said Paused. It now
  starts paused with one initial snapshot.
- **Extra and duplicate samples:** switching pages, hiding or restoring the
  window and similar changes each forced an off-schedule sample, and Refresh
  (F5) sampled twice. Rates from those near-zero windows showed as one-tick
  spikes and dips in graphs and columns.
- **Startup impact undercounted:** an app that started after boot is now
  charged everything it did since it started, not only what happened after
  TaskMan first saw it, so a launcher that does its work in its first second
  is no longer "Low" or "Not measured".
- **Saved GPU graph engine reset on restart:** an engine name containing
  spaces (e.g. "High Priority Compute") is kept instead of reverting to the
  overall graph.
- **Background service stopped under load:** when every connection slot of
  the service's control pipe was in use (a burst of actions, or clients that
  kept their connection open after being refused), the service gave up within
  microseconds and exited until Windows restarted it 5–60 s later. It now
  waits for a slot to free up.
- **Linux priority read back wrong:** a process set to High showed as Above
  normal (so a saved per-program priority stored the wrong class), and
  priority and affinity changes only reached a process's main thread. Both now
  apply to every thread and read back as the class that was set.
- **Linux CPU caches undercounted:** L1 and L2 showed one core's caches (and
  dropped the instruction cache); every distinct cache on every CPU is now
  counted.
- **Linux disks on LVM/LUKS:** volumes mounted through `/dev/mapper` now get
  transfer rates and active time, and the first sample shows active time as
  unknown instead of 0 %.
- **Linux GPUs without telemetry:** cards whose driver publishes no
  utilization (Intel, Nouveau, NVIDIA, simpledrm) are no longer shown as an
  idle GPU at 0 % with 0 B memory.
- **Linux services without systemd:** a system where `systemctl` is unavailable
  reports the error instead of an empty service list, and service
  descriptions are no longer cut short when a unit name contains its state.
- **Linux fonts:** a system font that is not TrueType/OpenType (PCF, Type 1) no
  longer crashes the app at startup; the next candidate is used.
- **macOS suspended processes:** a suspended process now shows as Suspended
  and offers Resume. macOS also reports disk transfer rates, the open file
  handle count, the real host name and each startup item's enabled state.
- **Installed memory with 32 GB modules:** each 32 GB (or larger) RAM module
  was counted as 32 MB, which made "Hardware reserved" read a fabricated 0.
- **Wi-Fi name and signal:** the Performance page's Wi-Fi SSID and signal
  strength never appeared because adapters were matched to WLAN interfaces by
  the wrong GUID.
- **Startup entries stored as expandable strings:** Run entries such as
  Windows Security's showed "N bytes" instead of their command, publisher and
  impact.
- **Commit size of unreadable processes:** shows "—" instead of a fabricated
  "0 K" when no source reports it.
- **GPU after a driver update:** a GPU that got a new adapter identity (driver
  update, device restart, external GPU) is picked up again instead of showing
  0 % until TaskMan restarts.
- **Per-core CPU layout:** on systems where interrupt time is at least DPC
  time, per-core CPU records could be decoded with the wrong layout, and a
  counter running backwards could show a "Terminated processes" row near
  100 %.
- **Services list after a service was installed:** a service registered while
  the list was being read no longer produces an empty Services page.
- **Per-process network and disk frozen at zero:** when the event trace
  behind the Network and Disk activity columns was stopped from outside (by
  another TaskMan instance reclaiming it, or by `logman`), every process kept
  showing 0 as if idle. TaskMan now detects the stopped trace, shows "—", and
  restarts it (immediately in the background service, after a short back-off
  in the app).
- **Background service file logging after setup:** every install made by the
  setup left a `setup.log` in the service's log folder, which made the service
  refuse that folder and silently run without its log file. Setup now logs
  elsewhere and removes the old file.
- **Interrupted installs left no uninstall entry:** setup registers itself in
  Settings > Apps right after installing the background service, so a later
  failure (such as a shortcut that cannot be created) no longer leaves a
  service behind with no way to uninstall it. Running setup from the install
  folder itself also works now.
- **Stale setup artifacts:** a packaging run whose setup embedding or
  verification fails no longer leaves a broken or older `*-setup.exe` in
  `dist/`.
- **Selection jumped to the top after End task:** when the selected process
  exited (End task, or on its own) while the Processes or Details table had
  focus, the selection and the view snapped to the first row. The row that
  takes its place is selected instead, like in Task Manager.

### Improved

- **Per-process identity for unopenable processes:** the LocalSystem service
  answers a bounded, PID+creation-time-bound token identity read (account,
  SID, elevation, UAC virtualization) for the SYSTEM/service processes the
  interactive GUI's own token cannot open at all — the rows that used to be
  the last ones with a blank User name. An unanswered read still renders "—"
  and is retried on a bounded horizon; nothing is ever guessed.
- **Lower sampling cost:** per-process thread counts are read from the kernel
  process table the sampler already queries, instead of a Toolhelp thread
  snapshot that cost about 30 ms of CPU on every tick on a typical desktop.
- **Startup page responsiveness:** resolving each entry's executable and
  reading the last BIOS time now happen when the list is fetched, not for
  every row on every repaint; an entry pointing at an unreachable network path
  no longer stalls the window on mouse movement.
- **Safer settings and history files:** settings, app history and startup
  impact data are flushed to disk before they replace the previous file, so a
  power loss cannot leave an empty file behind. A file that exists but cannot
  be used (corrupt, oversized, unreadable) is kept as `<name>.bad` instead of
  being overwritten by defaults on the next save.
- **Faster Run and native Task Manager launch:** launching a task from the
  Run dialog, and the "open Windows Task Manager" escape hatch, no longer wait
  an extra half second after the program has started.
- **Much lower sampling cost:** each sampling tick re-read the configuration
  of every running Windows service (~36 ms on a typical desktop) and probed
  every process with up to three `OpenProcess` calls. Service configuration
  is now cached and only processes the kernel no longer lists are probed.
- **Lighter repaints on every table page:** Processes, Details, Users,
  Services, Startup and App history measured the text width of every cell of
  the whole list on each repaint, only to support double-clicking a column
  separator. That measurement now runs only on the double-click itself.

### Changed

- **Core service protocol v6:** the identity read above is a wire addition, so
  GUI and service must be upgraded together (setup does exactly that). Against
  an older service, privileged broker calls are refused with "action state is
  unknown" instead of being misapplied, and identity reads answer nothing —
  the affected rows keep "—" until the service is upgraded.

### Security

- **Setup DLL planting:** the elevated setup no longer loads system DLLs (and
  no longer needs the VC++ runtime DLL) from the folder it was started from.
  A DLL planted next to `taskman-setup.exe` in Downloads would previously run
  with administrator rights before the wizard appeared.
- **Setup payload substitution:** setup reads its embedded payload and the
  uninstaller copy through one handle to its own running image, opened and
  verified at startup and locked against changes. Renaming the running setup
  and putting another file at its path after the UAC prompt no longer changes
  what gets installed.
- **Setup log location:** the elevated setup log moved to an
  administrator-only folder (`%SystemRoot%\Logs\TaskMan\setup.log`) and is never
  written through a junction or symbolic link, instead of a folder ordinary
  users can prepare before the first install.
- **Uninstall rollback:** a failed uninstall can only move the uninstaller
  itself back into Program Files; whatever else appears at its temporary
  location is never moved in.
- **Oversized setup payloads:** a manipulated payload entry is rejected as
  soon as it inflates past its declared size instead of being decompressed in
  full first.

## 0.1.17 - 2026-10-02

### Fixed

- **Setup launch access denied:** fixed post-install desktop launch failing with
  `0x80070005` after program files had already been installed. TaskMan still
  launches as the unelevated desktop user.
- **Release artifact names:** host architecture follows the active Rust
  compiler even when the environment omits machine information, preventing
  archives and setup installers with an empty architecture suffix.
- **Windows uninstall:** restores the built-in Task Manager before deleting
  an installed replacement, preserves unrelated and portable replacements,
  waits for the background service to stop, and keeps the uninstall entry
  until program files have been removed.
- **Service-free upgrades:** opting out removes an existing broker before
  updating its binaries, avoiding locked-file failures and an invalid broker
  manifest. Program files use the same protected-copy rules as service installs.
- **Setup user and launch:** broker enrollment and shortcuts use the desktop
  user even when UAC credentials belong to another administrator. Post-install
  launch uses the desktop user's unelevated token and environment; an unavailable
  unelevated token is reported before installation begins.
- **Setup interruption and errors:** window close is blocked while work runs;
  failed steps and worker-start failures are shown and logged. The wizard can
  be resized for longer messages.
- **Disk graphs:** unavailable activity leaves gaps in the graph and resource
  sparkline; hover and keyboard readouts show “—”. Measured idle remains zero.
- **Batch action errors:** bulk End task, efficiency, priority and affinity
  actions preserve failure reasons; partial success reports the completed count
  and first failure instead of success alone.

### Security

- **Installer staging:** elevated helpers are extracted into freshly created,
  administrator/System-only staging under Program Files instead of a predictable
  user temporary directory. Staging is cleaned on both success and failure.

## 0.1.16 - 2026-09-30

### New

- **Windows setup installer (`taskman-setup.exe`):** releases now ship a
  self-contained, 100%-Rust setup executable (modeled on the green-curve
  installer) as `dist/taskman-v<version>-windows-<arch>-setup.exe`. It
  installs Task Manager to the protected `%ProgramFiles%\TaskMan` location,
  optionally registers and starts the background service so the first GUI
  start reaches the broker without a UAC prompt, creates Start menu and
  opt-in desktop shortcuts, registers an uninstall entry in Settings > Apps,
  and upgrades existing installations in place while preserving settings.
  The wizard mirrors the app's Windows 11 dark and light theming (shared
  `tm-ui` theme, product icon, header/footer bands) and reviews the MIT
  license before installing. Running a bare `taskman-setup` build output
  (no embedded payload) is refused up front with guidance to the packaged
  installer, and packaging verifies the produced artifact's embedded payload
  before it reaches `dist/`. Unattended
  use: `/S`, `--uninstall`, `--no-start-menu`, `--desktop`, `--launch`,
  `--no-service`, `--dry-run`. The install directory is fixed (`/D=` is
  rejected with an explanation) because the service is pinned to the
  protected location. The embedded payload is deflate-compressed and SHA-256
  verified before any file is written; uninstall moves the running uninstaller
  out of the install tree instead of leaving files behind.
- **Shared theme crate (`tm-ui`):** the Windows-11-Task-Manager palette and
  OS-native font setup moved out of `tm-app` into a shared crate so the setup
  installer renders from the same theme source as the app. `tm-app` re-exports
  both modules unchanged.

### Changed

- **Core service start type:** the TaskMan Core Service now installs as plain
  "Automatic" instead of "Automatic (Delayed Start)", so the privileged broker
  is ready as soon as the desktop is up and privileged actions work right
  after boot instead of after the delayed-start grace period. Existing
  installations pick this up on the next install/repair: the delayed flag is
  cleared explicitly because updating a service's config never touches it.

### Improved

- **Core service failure visibility:** when the installed TaskMan binaries no
  longer match the pinned broker manifest, the service now reports that under
  its own SCM exit code and logs which binary drifted together with the
  expected/actual hash fingerprints, and Settings › Advanced shows
  "integrity check failed" with the Repair action instead of a bare
  "stopped". Previously this permanent, repairable condition shared one
  generic exit code with every other broker fault — the System event log only
  showed an opaque "service-specific error 1", the real reason sat in an
  admin-only log, and SCM kept restarting the service once per minute
  indefinitely. Ordinary broker failures are unchanged.
- **Setup wizard spacing:** the installer's body content is now inset to match
  the header/footer bands and each option's description is indented under its
  checkbox, so no text hugs the window's rounded edge or reads as truncated /
  overlapping against the surrounding labels.
- **Single launch prompt:** "run Task Manager when setup completes" is now
  offered once, as the Options checkbox. The completion page no longer repeats
  it with a separate "Launch Task Manager" button — the checkbox already starts
  the app at the end of the install.

## 0.1.15 - 2026-09-27

### New

- **Keyboard page switching:** Ctrl+Tab and Ctrl+Shift+Tab cycle through the
  pages (wrapping around), Ctrl+1 through Ctrl+9 jump directly to a page.
  While a dialog is open it keeps keyboard ownership, so the shortcuts stand
  down — the same gate the Delete shortcut uses.
- **Run new task and Settings shortcuts:** Ctrl+N opens the "Run new task"
  dialog and Ctrl+, opens the Settings dialog from anywhere in the application,
  matching native Windows 11 Task Manager shortcuts. Both are documented in
  the F1 shortcut help overlay.
- **F1 shortcut help:** F1 toggles a German/English overlay listing every
  keyboard shortcut; Esc closes it. The same list is documented in a new
  "Keyboard shortcuts" section in the README.
- **Keyboard navigation for the remaining lists:** the Services, Startup,
  Users and App history rows and the Performance resource cards follow the
  arrow keys plus Home/End/PageUp/PageDown to move the selection. Enter
  opens the row menu on Services, Startup and Users, and the Menu key or
  Shift+F10 opens the selection's context menu. App history gains a visible
  row selection.
- **F6 focus regions:** F6 and Shift+F6 step through the search box, the
  sidebar, the current page's command buttons and the page content, so the
  whole window is reachable without hunting for the next Tab stop. The
  Performance tab has no search box and is skipped.
- **Keyboard-scrubbable charts:** a focused Performance graph walks its
  samples with Left/Right and jumps to the oldest or newest with Home/End.
  Up/Down moves between the series of a multi-series graph, and between the
  logical processor charts in the per-core CPU grid. The focused chart paints
  a focus ring and shows the same hover readout the mouse produces, pinned to
  the selected sample.
- **Reorderable columns from the keyboard:** Alt+Left/Alt+Right on a focused
  column header moves a movable column one position, matching the mouse drag.
- **Resizable Performance card column from the keyboard:** the splitter
  between the resource cards and the detail area is a focusable stop that
  takes Left/Right in 8 px steps (Shift for 32 px), reported to assistive
  technology with its current width.
- **Screen reader support:** tables, the Performance card list, the charts and
  the dialogs expose a structured accessibility tree — list/list-item roles
  with set position and size, labelled buttons and splitters, and the
  keyboard-selected chart sample published as the chart's value.

### Improved

- **Tables follow the native Task Manager model:** table rows are no longer
  Tab stops, so the arrow keys move the visible selection from anywhere on
  the page instead of dead-ending on a focused row. Shift+arrows extend the
  multi-selection (previously unreachable), Ctrl+arrows move it without
  changing it, Space toggles the primary row in and out of the selection,
  Enter runs the primary row action (Processes: Go to details; Details:
  Process Properties), and PgUp/PgDn page by the visible table span.
- **Cyclic keyboard navigation:** Pressing Tab from an active list navigates
  forward into enabled toolbar buttons and table column headers, while
  Shift+Tab returns directly to the search bar. In the Performance tab,
  Shift+F10 and the Menu key open graph context menus from the keyboard.
- **Keyboard navigation flow and focus continuity:** Audited and perfected
  keyboard-only navigation across the shell and tables. Tab and Shift+Tab form
  an unbroken cycle across the search bar, sidebar, command toolbar, table
  headers, and table content with no focus traps or dead ends when toolbar
  buttons are empty or disabled. Active vs. inactive row selections match
  Windows 11 Task Manager visuals (vibrant accent fill with vertical accent
  indicator pill when table content holds focus, dimmed fill without pill when
  unfocused).
- **List navigation and type-ahead:** Clamped navigation indices when lists
  shrink to prevent out-of-bounds selection jumps; PageUp without an active
  selection navigates from the bottom of the list. Switching tabs or committing
  search on Users and App History tabs automatically selects the first matching
  row in live display order and scrolls it into view. Added type-ahead search
  support across Services, Startup, Users, and App History.
- **Visible keyboard focus:** sidebar entries, header and command buttons,
  the search box with its clear button, table header cells and the toast
  close buttons paint a focus ring while focused. Disabled command buttons
  leave the Tab order entirely, and the titlebar drag regions no longer sit
  in it as invisible stops.
- **Keyboard column control:** a focused header cell sorts with Enter or
  Space, and the Menu key opens its column menu — the Details column chooser
  is reachable without the mouse. A focused column resize handle adjusts the
  width with Left/Right (Shift for larger steps).
- **Dialog keyboard model:** Settings tabs through its controls with an
  anchored initial focus and scrolls freshly focused controls into view, and
  Enter closes a dialog only while no activatable control is focused.
  Closing a dialog returns focus to the widget that opened it. The affinity
  dialog's CPU checkboxes become keyboard-reachable (its button row follows
  real focus instead of pinning it), the destructive confirms keep their
  safe-button Tab trap, and with a dialog open the pages' table navigation
  (arrows, type-ahead, Enter/Space, context-menu key) stands down.
- **Context menus from the keyboard:** Tab closes an open menu instead of
  stranding it, ArrowRight/ArrowLeft open and close submenus, and the Menu
  key now works while any non-text widget holds focus. Closing a menu returns
  focus to the control that opened it.
- **Dialogs keep focus inside:** an open dialog holds keyboard focus and
  pointer interaction for itself — Tab cycles only its own controls and the
  page behind it no longer reacts to clicks or stray keys while it is up.
- **App History on Linux and macOS:** non-system processes now accumulate
  local usage history even where window ownership cannot be determined.

### Fixed

- **Context menu keyboard focus and arrow navigation:** Fixed context menus opened via the
  keyboard Menu key or Shift+F10 failing to receive keyboard focus or respond to arrow keys.
  The first enabled item now receives focus immediately upon opening, ArrowUp/ArrowDown wrap
  circularly skipping disabled items, Home/End jump to the start/end, and directional keys are
  locked within the popup to prevent focus from escaping into background table headers or rows.
- **Keyboard navigation visual selection flicker:** Eliminated 1-frame visual
  anomalies where unintended UI elements briefly flashed as focused or selected
  before focus/selection moved to the intended element. Patched `set_focus_lock_filter`
  in egui so mid-frame focus handoffs immediately install event filters without
  requiring prior-frame history, processed sidebar Settings navigation keys before
  the tabs loop renders, and installed directional/tab event filters on command
  toolbar buttons, table headers, and the global search box.
- **Sidebar arrow navigation jumping:** Resolved unexpected jumping and overshooting
  when pressing ArrowUp or ArrowDown in the sidebar. Installed strict directional focus
  locks (`EventFilter`) and explicit focus direction clearing on all sidebar items
  (hamburger toggle, tabs, and settings) so egui's default spatial navigation never
  interferes or causes double jumps. ArrowDown and ArrowUp now navigate sequentially
  one item at a time across the entire column with clean boundary stops at Hamburger
  and Settings, while Tab and Shift+Tab smoothly cycle into and out of the sidebar
  preserving the currently active tab.
- **Selection focus indicators:** Removed the whole-section accent border that
  framed the entire table viewport (Processes, Details, Services, etc.) or card
  column (Performance) when focused. Focus and selection are now indicated
  solely by the clicked/focused row or resource card itself, matching native
  Task Manager behavior.
- **Process tree collapse selection warp:** Fixed a defect where pressing
  Left Arrow on an aggregate child row collapsed the parent without moving the
  stored selection identity, leaving an orphaned selection on a hidden child.
  On the subsequent keystroke, the table failed to resolve the selected row and
  warped selection to row 0. Left Arrow on a child row now transfers selection
  directly to the parent.
- **Sidebar and toolbar Tab dead ends:** Fixed focus traps where tabbing from
  Settings or shifting tab from table headers stranded focus when no toolbar
  command buttons were active or enabled. Focus now smoothly falls through to
  headers or content.
- **Search clear button Tab stop:** Changed the clear search button sense to
  prevent it from capturing a redundant Tab stop inside the search box.

- **Tab navigation to sidebar tabs and tab switching on focus:** Pressing Tab from
  an active list or table now reliably navigates into the sidebar navigation pane,
  focusing the active page tab directly. Navigating through the sidebar tabs via
  Tab, Shift+Tab, or ArrowUp/ArrowDown automatically activates and switches to that
  page, and pressing Enter, ArrowRight, or Escape surrenders focus into the active
  page content. When the search field has no text, Tab flows forward into the sidebar
  tabs instead of getting trapped in the list, while non-empty search queries continue
  to commit and jump directly to the matching row on Tab or Down Arrow. Shift+Tab from
  the list now returns to the search bar across all tabs including Performance.
- **Concurrent sidebar and list input conflict:** Keystrokes such as Tab or
  ArrowDown/ArrowUp no longer register simultaneously in the sidebar and the
  process/details table list. List navigation gates strictly stand down when
  any chrome widget (sidebar item, hamburger button, toolbar button, search
  input) holds keyboard focus. Committing search with Tab or Down Arrow
  intercepts the key before text edit focus traversal, preventing egui from
  leaking focus to the sidebar hamburger button. Sidebar items and toolbar
  buttons now reliably surrender focus directly to the table rows upon
  pressing ArrowRight, ArrowDown, or Escape.
- **Search bar Tab jump to list:** Pressing Tab or Down Arrow from the search
  field commits the search match and immediately hands keyboard focus to the
  table rows, parking the selection into view. The clear ('X') button is
  excluded from the Tab cycle so keyboard navigation never gets stranded in
  the search box chrome.
- **Table header focus escape:** Pressing Down Arrow or Escape on a focused
  table column header or resize handle surrenders focus back to table rows,
  preventing keyboard navigation from getting locked in the header.
- **Core-service upgrades:** replacing a running service now waits for SCM to
  report it stopped without requiring access to the LocalSystem process
  handle. A failed repair or switch also re-enables its Settings control.
- **Wrong executable identity:** unreadable Windows processes no longer borrow
  another same-named process's path, publisher, or saved scheduling rules;
  their path stays unknown unless a PID-bound source resolves it.
- **App History loss and overcounting:** a slow database load can no longer be
  overwritten by autosave; new observations merge after it completes. The
  first sighting of a busy process no longer adds an invented interval of CPU
  or network usage.
- **Misidentified service helpers:** Session 0 or a familiar process name
  alone no longer labels an unreadable process as SYSTEM or assigns it
  SYSTEM's SID.
- **Stalled or crowded telemetry:** a core-service telemetry request has a
  bounded wait, so a silent broker cannot freeze the sampling engine. A
  response with more active processes than its frame can hold reports
  unavailable rather than false zero readings.
- **Linux release fallback:** an installed `cargo-zigbuild` without the `zig`
  executable now selects the available self-contained musl build.
- **Search bar held focus hostage:** committing a search with Enter left the
  field focused, so the arrow keys could not move the row selection it had
  just set up. Enter now commits the jump to the first match and releases
  the field (without also firing the row action on the same keypress), a
  click outside the field releases it, and Esc clears the search globally
  whenever no dialog or menu is open — not only while the field is focused.

## 0.1.14 - 2026-09-23

### Fixed

- **Ctrl+Shift+Esc dead while TaskMan was unresponsive:** if TaskMan's window
  stopped responding, the next Ctrl+Shift+Esc left the thread that handles
  the hotkey waiting on it indefinitely. From then on every press was
  swallowed without effect — Explorer never got to start a fresh task
  manager — and turning the Task Manager replacement off no longer removed
  the keyboard hook. The hotkey thread no longer waits on the window, and the
  combo now passes through to Windows whenever TaskMan cannot answer it
  (still starting up, or still busy with the previous press), so a new
  instance opens instead.
- **Game input stalled while TaskMan took the foreground:** raising TaskMan
  over a fullscreen game briefly shared the game's input queue with
  TaskMan's own UI thread, so a slow TaskMan frame delayed the game's input
  until the switch completed. Only the foreground thread is shared now, and
  only for the single activation call.
- **Escape stuck after releasing Ctrl+Shift first:** holding Escape after
  letting go of Ctrl+Shift sent auto-repeat Escape presses to the focused app
  but still swallowed the release, leaving Escape held down there.
- **White flash when Ctrl+Shift+Esc restored TaskMan from the tray:** the
  hotkey path showed the window before it had painted, bypassing the cloak
  the tray restore uses; the window is now shown only by its own UI thread.
- **Efficiency mode reporting success when nothing changed:** toggling
  Efficiency mode on a multi-selection discarded every per-process failure and
  toasted "changed for N processes" even when all of them were refused (target
  already exited, access denied). The batch now fails with the real error when
  nothing succeeded and reports `(done/total)` on a partial batch, matching
  what priority and affinity changes already did.
- **Services tab stuck on "Gathering data":** the Services list was the only
  tab that spawned a raw thread instead of using the action executor; if that
  spawn failed, the in-flight flag never cleared and no later refresh could
  start. It now runs through the same bounded executor as Startup and Users,
  with the queue-full/failed fallbacks those tabs already had.
- **Settings writes on the UI thread:** eleven call sites saved `config.ini`
  synchronously inside a frame, so a slow or synced (OneDrive) config file
  stalled rendering. All settings persistence now goes through the existing
  coalescing writer thread; the now-unused synchronous `Settings::save` entry
  point is removed so the blocking path cannot be reintroduced.
- **Keyboard-hook callback could panic on a poisoned lock:** the hotkey
  worker's callback registry now uses the poisoning-recovery lock helper the
  rest of the codebase uses; with `panic = "abort"`, a poisoned mutex here
  would have taken down the process that carries every keystroke on the
  desktop.

- **System-wide keyboard lag from the Ctrl+Shift+Esc hook:** the thread that
  carries every keystroke on the desktop while TaskMan is the registered Task
  Manager replacement is now exempt from Windows' managed power throttling
  (EcoQoS). Windows throttles processes it considers background — which is
  exactly a task manager parked in the notification area — and scheduling
  priority alone does not cover that, so typing anywhere on the machine was
  paying for the efficiency core the hook thread had been moved to.
- **Suspending or throttling TaskMan from its own process list:** Suspend,
  priority, processor affinity and Efficiency mode now refuse to target the
  running copy. Suspending it stopped the keyboard hook outright, stalling
  every keystroke on the desktop until Windows dropped the hook — and the
  window that could have undone it was the one that had just been suspended.
  Turning Efficiency mode off and resuming stay available so an earlier
  mistake can still be repaired. A saved per-program rule is no longer
  replayed against TaskMan's own process on every start.
- **Frozen input in the foreground application while TaskMan was raised:**
  activating the window merged its input queue with the foreground
  application's — MSDN's documented consequence being that both stop
  responding together — from threads that could then block for as long as
  another process took to answer. The merge is now opt-in, used only by the
  hotkey worker (which pumps its own message queue), refused when either
  window is hung, and no longer wraps the show/restore/re-stack calls that
  wait on the target's thread.
- **Stray Alt keypress sent to the app you were using:** raising TaskMan asked
  winit to focus the window, which synthesizes a left-Alt press and release
  into the system input stream to shake off the foreground lock. That Alt went
  to whatever still held focus — usually the fullscreen game Ctrl+Shift+Esc
  was pressed in — where a bare Alt opens the menu bar and swallows the next
  keystroke. TaskMan's own activation already did strictly more, so the
  request is gone.
- **Escape stuck down in another application:** when the Ctrl+Shift+Esc press
  was swallowed but its release landed on a desktop the hook cannot see (the
  UAC prompt, the lock screen, a session switch), the next unrelated Escape
  release anywhere on the machine was eaten in its place, leaving that
  application with a key it never saw released. A release is now only
  swallowed when it still matches a recent press.
- **Empty StartupApproved registry value rendered as disabled:** `list_startup`
  treated an empty `StartupApproved` value as disabled because `data.first()`
  was `None`, even though Windows considers an empty entry enabled and runs it
  at logon. Empty entries now correctly report enabled.
- **Kernel ETW sessions outliving an application crash:** ETW disk and network
  trace sessions are kernel objects that survived application aborts
  (`panic = "abort"`) because cleanup was `Drop`-only. An unhandled abort now
  runs emergency teardown (`stop_live_sessions`) before the process exits so
  orphaned kernel traces do not continue tracing machine-wide I/O.
- **Log files truncated to a single line and crash diagnostics lost:** the
  file logging `WorkerGuard` was dropped immediately after startup check in
  `main.rs`, silently discarding subsequent logs, and normal GUI launches did
  not attach file logging. The logging worker guard now lives for the process
  lifetime, file logging is attached on the engine frame, and fatal panics
  synchronously flush a `.crash` log with thread backtraces.

### Improved

- **Sort comparisons no longer allocate:** every table tab (Processes,
  Details, Users, Services, Startup, App History, Modules) sorted text columns
  by lowercasing both strings per comparison — O(n log n) temporary `String`s
  per sort. The tabs now share one iterator-based `tablekit::cmp_ignore_case`,
  which also makes sorting consistently case-insensitive for non-ASCII names,
  plus shared `directed`/`apply_auto_fit` helpers.
- **`unsafe` justification:** the riskiest unsafe sites (the cross-process
  `FreeLibrary` transmute, the sampler's termination check, the keyboard
  hook's struct deref, and the broker's handle/SID ownership transfers) now
  carry `SAFETY:` comments stating the invariant they rely on.
- **Live-kernel verification tool:** added `python build.py --live-tests` to
  validate elevated NT kernel structure offsets and ETW payload decoders
  against live events.
