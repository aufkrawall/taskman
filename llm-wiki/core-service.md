# Protected Core Service

Last cross-checked: 2027-01-02

Primary sources:

- `crates/tm-platform/src/win/core_service.rs`
- `crates/tm-platform/src/win/broker_caller.rs` (who is asking, and what for)
- `crates/tm-platform/src/win/win32/pipe.rs` (the server end of the pipe)
- `crates/tm-platform/src/win/process_ops.rs`
- `crates/tm-service/src/main.rs`
- `crates/tm-app/src/main.rs`
- `build.py`

## Boundary

TaskMan uses a split-process design on Windows:

- `taskman.exe` remains an ordinary interactive process. It owns sampling,
  settings, rendering, dialogs, tray state, user-selected output paths, and
  module inventory.
- `taskman-service.exe` is an auto-start SCM service running as LocalSystem
  (plain `Automatic`, not delayed: the broker must be ready as soon as the
  desktop is, because privileged actions are exactly what a user needs right
  after boot).
  It owns a small allowlist of privileged controls, bounded read-only process
  evidence (token, hardening, modules, sampled module execution, and thread
  handles), protected loader rundown, and on-demand per-process
  disk/network/profile ETW counters. It does not render, parse arbitrary
  command lines, choose output paths, or create dumps.
- If the service is absent or genuinely unavailable, the GUI tries the same
  identity-checked operation under its own token. An explicit broker rejection
  never falls back, because that would turn a safety decision into permission.

The service exists for reliable protected actions without elevating the whole
GUI. Task Scheduler remains suitable for an occasional trusted launch, but is
not the primary boundary: it would still elevate the complete GUI/parser and
does not provide the service's narrow request schema or readiness/recovery
contract.

## IPC and authorization

- Protocol v21 uses `\\.\pipe\Taskman.Core.v1` with fixed 12-byte framed JSON.
  Requests are capped at 64 KiB and responses at 512 KiB; unknown request
  fields are rejected. v12 makes the creation-time identity token explicit
  100-ns ticks; a GUI and service from different versions fail at the
  handshake instead of misreading the token as seconds.
- The pipe rejects remote clients and uses first-instance creation to prevent
  pre-creation/squatting. Its protected DACL denies Network, grants full access
  to System/Administrators, and grants the one installing user
  `FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE`
  (`USER_PIPE_ACCESS`). npfs silently requires FILE_READ_ATTRIBUTES beyond the
  requested data rights for pipe client ends, so an ACE with only the data
  bits denies every non-elevated client — elevated clients only worked
  through the generic Administrators ACE. Do not "simplify" either side of
  that mask/request pair.
- The broker gets the kernel-reported client PID, resolves its executable, and
  requires the protected installed GUI path. The client likewise gets the
  kernel-reported server PID and requires the protected installed service
  path. Resolving the server image via `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`
  is denied to non-elevated GUI tokens on a LocalSystem process, so the client
  first resolves the server PID via handle-free
  `NtQuerySystemInformation(SystemProcessIdInformation)` (`image_path::of_pid`,
  checking for a translated DOS drive prefix to avoid four synchronous SCM RPCs
  on every pipe call), and falls back to the SCM view only when the kernel query
  cannot yield a DOS path: the pipe server PID must be the PID the SCM reports
  for `TaskmanCore` and the configured image (quotes stripped; windows-service
  keeps them) must be the protected path.
  `live_service_identity_verifies_without_elevation` covers this against a
  running service and self-skips when the pipe is unreachable.
- The worker then identifies the account from the token the kernel attached to
  the connection (`ImpersonateNamedPipeClient`, `broker_caller.rs`), after the first
  read, because Windows knows it only then. The client connects with
  `SECURITY_IDENTIFICATION`, which shows the token without letting the server act
  as the user, and the service needs no `SeImpersonatePrivilege` for it. Served are
  the enrolled SID, elevated administrators and SYSTEM; never an AppContainer or a
  token below medium integrity.
- `reach_of` states for every request what it changes. For a caller who is not in
  Administrators (a UAC-filtered administrator still counts as one), only their own
  processes up to their own integrity level and their own session are within reach.
  Service control, the Task Manager replacement and kernel addresses are not. That
  refusal (`NEEDS_ADMINISTRATOR_DETAIL`) is the one the client treats like an absent
  service: the GUI then tries with the user's own rights, which is all an attacker
  would have as well.
- A client has 5 s to send its request and 5 s to read the answer (`CLIENT_IO_LIMIT`).
  The server end uses overlapped I/O for that (`ServerPipe`). Do not replace it with blocking I/O
  and `CancelSynchronousIo`: that call deadlocked in the kernel with the read it was to end
  (2026-12-27, once in a handful of test runs).
- After writing a response (or a rejection) the broker drops its pipe handle
  without `DisconnectNamedPipe`: disconnecting discards outbound bytes the
  client has not read yet, which raced the client's read and made roughly
  every second response vanish (the state display flapped between Running and
  "authentication failed"). Dropping the handle lets the client drain the
  response; the instance is released when the client's end closes.
- A protected manifest pins protocol/schema, authorized user SID, exact GUI and
  service paths, and SHA-256 hashes. The service validates it before listening.
- The installing helper receives `--core-service-user=<sid>` on its elevated
  command line, so a well-formed SID is not enough: `install` additionally
  requires `LookupAccountSidW` to classify it as `SidTypeUser`. A group or
  alias SID (`S-1-5-32-545`, `S-1-1-0`) would widen the pipe ACE to that whole
  group. The GUI always passes its own token's SID, so the check costs nothing
  legitimate and closes a crafted-elevated-invocation widening path.
- File logging is best-effort and never gates the broker:
  `prepare_service_log_dir` returns `None` when `%ProgramData%\TaskMan\logs`
  cannot be proven safe (foreign entry, reparse point, hard link, or an ACL
  that cannot be applied), and the service starts the broker without a file
  appender. Failing the service instead would let an unelevated user who
  pre-creates a file under `ProgramData` (writable to Users before the first
  install) disable the privileged control plane until an administrator removes
  it. The security property is preserved: no appender is opened at all while
  the directory is unproven.
- Two workers, a bounded queue of 16, and a matching 20-instance pipe cap keep
  request load finite (the cap covers the queue, both workers, the instance
  the accept thread is still resolving, and the fresh listener it has already
  armed). Queue/auth refusals return framed errors instead of looking like a
  missing service; repeated rejection logging is rate-limited.
- The accept thread arms the NEXT listening instance immediately after
  `ConnectNamedPipe` returns and BEFORE it resolves the accepted client's
  identity. A pipe with no instance in listening state answers every opener
  with `ERROR_PIPE_BUSY`, and `process_image_path` is slow enough that the old
  accept-then-re-arm order put a busy window in front of a large share of
  calls. Measured against the v0.1.7 service, a single-threaded client opening
  the pipe back to back saw `ERROR_PIPE_BUSY` on roughly half its attempts.
- No per-connection error may terminate the broker. `connect_pipe` returns
  `AcceptOutcome`, and `ERROR_NO_DATA` — the client closed its handle before
  the server accepted it — is `ClientVanished`, an ordinary outcome that
  simply spends the instance. npfs connects an opener to a listening instance
  BEFORE the server calls `ConnectNamedPipe`, so every client reaches this
  state: a call abandoned during identity verification, a GUI shutting down,
  the stop thread's own synthetic wake. Until v0.1.7 it propagated out of
  `run_broker` and exited the service with a service-specific error; SCM
  recovery then restarted it 5 / 15 / 60 s later, and the GUI reported the gap
  as a service that had randomly stopped being recognised. Any client that
  could open the pipe could repeat this at will. Accept-path failures that are
  NOT a vanished client are logged and skipped, and only
  `MAX_CONSECUTIVE_ACCEPT_FAILURES` (16) in a row returns `Err` so a listener
  that can never be armed again stays visible instead of spinning forever.
- A full pipe is back-pressure, not a fault (2026-10-03). When every one of
  the `PIPE_INSTANCE_CAP` instances is held (queued/working clients, or
  rejected clients that have not closed their end — their instance is only
  released then), `CreateNamedPipeW` fails with `ERROR_PIPE_BUSY`;
  `create_pipe_instance` keeps that as the raw OS error and the accept loop
  waits `PIPE_REARM_BACKOFF` (50 ms; npfs offers no release event) without
  counting it toward `MAX_CONSECUTIVE_ACCEPT_FAILURES`. Counting it let ~20
  lingering client handles exhaust the limit in microseconds and exit the
  service. Pinned by `a_full_pipe_reports_busy_not_failure`.
- A broker-hosted ETW trace whose consumer ended underneath it (session
  stopped by `logman` or a name collision) is replaced in place on the next
  request, so the slot's single watchdog keeps covering it; that tick is
  unknown. `etw::Session` skips its by-name stop in `Drop` once the consumer
  has ended, because the name may belong to another process's session by
  then.
- The client retries `ERROR_PIPE_BUSY` until `PIPE_BUSY_RETRY` (1 s) instead of
  once. `WaitNamedPipeW` reports only that AN instance became free, so another
  client can still take it first; a single retry loses that race often enough
  to report a healthy service as missing. This is an eventful wait on instance
  availability, not a timing bandaid. A stopped service still fails instantly
  (`ERROR_FILE_NOT_FOUND`), so the sampler never stalls on an absent broker.

Every process-changing broker request needs a positive sampled creation time.
The service rejects PID 0–4, itself, the requesting GUI, and critical Windows
processes. The action handle rechecks the exact PID+creation-time identity and
critical state before use. Tree termination refuses descendants whose creation
identity could not be captured; it never falls back to an unverified child PID.
Descendants, parent links and creation times come from ONE
`SystemProcessInformation` snapshot, and a "child" created before its
recorded parent is not part of the tree (its parent's PID was recycled by the
selected root); children that exit on their own mid-operation count as done.

Allowlisted operations are process/tree termination, suspend/resume, priority,
affinity, efficiency mode, UAC virtualization, guarded module unload, service
control, user-session control, Task Manager replacement integration, and narrow
read-only queries for network counters, process hardening state, token
identity, exact PID+creation-time-bound module inventory and sampled module
execution, exact PID+creation-time-bound thread evidence, and the target-less
kernel module map. Module inventory
exists specifically so the pinned GUI can inspect SYSTEM/service and protected
processes without elevating the whole UI; it is capped by module count,
aggregate text bytes, and the 512 KiB response frame. The sampled-module read
returns only module bases plus bounded counts and completeness fields after
an exact identity check; it carries no instruction pointers or stacks. The
token identity read serves the same goal for the User name
/ Elevated columns: it answers one bounded payload (account name, SID,
elevation, UAC virtualization) for one PID bound to its sampled creation time.
The thread-evidence read returns only TID, thread creation time, start address,
and cycle counter for threads where at least one of those handle-derived values
is readable. The GUI merges it only when both process and thread identities
match its handle-free snapshot. There is deliberately no generic Win32 call,
shell command, file write, or dump path.

### Read-only diagnostics endpoints

The broker started with no telemetry endpoints. `ProcessNetworkCounters` was
added deliberately in protocol v2; protocol v3 additionally carries bounded,
identity-bound process security and module inspection needed by Process
Properties; protocol v4 adds `ProcessDiskCounters`, the same read-only shape
for per-process disk service time (`win/disk_etw.rs`) for exactly the same
reason — the disk trace is an ETW session and would otherwise force the whole
GUI to run elevated to fill one column. Protocol v6 adds `ProcessIdentity`, the
same identity-bound read-only shape for one process's token identity, because
an interactive token cannot open the tokens of SYSTEM/service processes at
all and the User name / Elevated columns of those rows would otherwise stay
blank. Protocol v7 splits the disk service time by physical disk (`disks` per
entry, `disk_totals` per window) because Disk active time is now a per-disk
share; its frame budget is two caps (`DISK_MAX_ENTRIES`,
`DISK_MAX_DISK_TIMES`), pinned by `a_capped_disk_response_fits_the_frame_limit`.
A window that exceeds either cap is answered as unknown and held, then measured
together with the next request's window, because the drain has already reset
the accumulators and discarding it undercounted the following shares. The same
rule makes a network sample unknown when its session was just started or
replaced: the GUI cannot tell a session that measured no traffic from one that
has delivered nothing yet, so an `active` sample with no rows would render as a
measured zero for every process.
Protocol v8 introduced `ProcessThreadDetails`, a read-only request for the
handle-derived start address and cycle counter of each thread in one exact
process. It is bounded to 4096 returned records and the normal 512 KiB frame,
and it exists because an unelevated GUI cannot open elevated targets such as
Windows Task Manager. Protected-process threads may still refuse even
LocalSystem; missing values remain absent. Protocol v9 adds
`ProcessModuleCodeSamples`, a read-only drain of one privileged
system-profile window for one exact PID + creation time. It returns sample
counts only for current module ranges, plus decoded/lost/tracked-thread
completeness evidence; it never returns instruction pointers, stacks, or path
contents. The same v9 service path also serves protected module inventory
through kernel loader events when ToolHelp is denied. It decodes known
Image_Load versions 1–3 plus the load-only version-0 layout, and rejects ETW
loss or a target-record decode failure that could make the rundown partial.
Unknown future versions stay unavailable. Protocol v10 adds
`ProcessFileIo`, a read-only identity-bound open file handle enumeration and
accounting query for one exact PID + creation time. Protocol v11 adds
identity-bound parent process evidence (`ProcessParentInfo`) inside
`ProcessSecurityInfo`, allowing the unelevated GUI to resolve the parent process
handle, image path, binary name, FileDescription, and live status for services
and elevated targets without requiring elevated GUI tokens. Protocol v12 makes
the creation-time token 100-ns ticks (previously Unix seconds) and bumps the
version so a new GUI against an older running service fails at the handshake
with "unsupported broker protocol version" instead of reporting every
protected target as exited. Protocol v13 adds the per-file trace's coverage
to `FileIoAccounting` (`traced_since_process_start`,
`counter_window_read_bytes`/`counter_window_write_bytes`). Protocol v14 adds `ProcessFileIo::idle_ms`, the time from a row's last measured
transfer to the answer. Protocol v15 adds `SyncFileIoTracking` (`on_demand`,
`renew_lease`, `enable_always`, `release_lease`) and a protected
`%ProgramData%\TaskMan\service-policy.json` file (`SERVICE_DATA_SDDL`) so the
per-file trace supports three user-selectable lifecycles: `OnDemand` (starts
only on `ProcessFileIo`, stops after `FILE_TRACE_IDLE` = 60 s), `WhileRunning`
(default: kept alive by a 25 s off-UI-thread GUI lease while TaskMan runs,
including in the tray, and torn down immediately on `ReleaseLease` at clean
exit), and `Always` (persisted in `service-policy.json` and started by the
service at boot off the accept loop). Background starts (`WhileRunning` lease
and `Always` boot start) use `FileEtw::try_start_private` (private `SystemFile`
only) and never claim the exclusive singleton `NT Kernel Logger`. A dialog that
had to fall back to that logger holds it only while it polls: neither a lease nor
`Always` extends such a session (`FileTrace::should_stop`). Watchdog
thread `tm-file-maint` / `tm-file-app-maint` polls every 15 s while active and
ends when the slot holds a trace with another id. The
service and elevated GUI also keep
`SeDebugPrivilege`, `SeSystemProfilePrivilege` and
`SeIncreaseBasePriorityPrivilege` disabled while idle,
enabling them only inside ref-counted RAII guards (`acquire_debug_privilege` /
`acquire_system_profile_privilege` / `acquire_base_priority_privilege`) for
operations that require them, and fail
closed on Protected Process (PPL) targets using minimal
`PROCESS_QUERY_LIMITED_INFORMATION` before requesting intrusive rights. The
counter
endpoints take no parameters, can change nothing, drain or prune server-side
against the service's own idea of which PIDs are live, are capped per
response, and stop their trace on an idle watchdog once the GUI stops polling.
These reads are allowed for the same pinned GUI that already has stronger
process-control capabilities, and they remain narrow rather than becoming a
generic cross-session query interface. Protocol v16 adds
`KernelModuleBases`, the target-less kernel module map (`name`, `path`,
`base_address`) needed by the Drivers tab: Windows 11 24H2 and later zero
`ImageBase` in `SystemModuleInformation` and in `EnumDeviceDrivers` unless
`SeDebugPrivilege` is ENABLED in the calling token, so the default unelevated
window could not fill that column at all. Elevation alone is not the gate — an
administrator token holds the privilege disabled, which is why the enumeration
takes `acquire_debug_privilege()` (the scoped guard the service already uses
for intrusive targets) around its own read, in both the GUI and the broker
path. The broker's LocalSystem token can always enable it; an ordinary token
cannot, and then the answer is a complete module list with zero addresses. It is
the one endpoint whose value is disclosure rather than capability, and that was
a deliberate decision, not an oversight: the pipe restricts itself to the
pinned, hash-verified GUI image, and the same broker already lets that client
stop a running kernel driver — strictly more powerful than reading the address
it was loaded at. It stays bounded (1024 entries plus an encoded-size check
under the 512 KiB frame) and is served from the service's own
`SystemModuleInformation` read, never from a client-supplied list. A driver
that is not mapped keeps rendering "—", and an absent or older service leaves
the whole column "—" with the page saying so, because unknown must never look
like "not loaded". The original network decision was
based on:

- Per-process network bytes come from an ETW session, which Windows grants only
  to administrators. Keeping it GUI-side meant the whole GUI had to run
  elevated to show one column — exactly what this service exists to avoid
  ("reliable protected actions without elevating the whole GUI").
- The stated risk of a telemetry endpoint is cross-user disclosure. The same
  broker already lets the pinned user terminate, suspend, reprioritize,
  re-affinitize and unload modules from arbitrary processes including other
  users'. Reading a byte counter for those processes is strictly less powerful
  than killing them.
- The network response is a bounded aggregate: a pid and two counters, no
  paths, content, or command lines. Read-only endpoints can change nothing;
  each still has its own exact-identity and bounded-payload contract rather
  than becoming a generic cross-session query.

Protocol v19 adds `SetAutorunEnabled { id, enabled }` and the read `ScheduledTasks`
(both `Reach::Machine`). The id names an entry, never a registry path to write to:
`autoruns_switch::Target::parse` accepts only the keys of the tables in
`autoruns_places.rs` and a few fixed forms, and `ids_reach_only_scanned_places` pins
that. The broker refuses entries of a user (`is_machine_wide` is false: for the service
"the current user" is LocalSystem), what Windows cannot start without, and its own
service. It needs no further privilege for this; KnownDLLs belongs to TrustedInstaller
and stays read-only instead of giving the service `SeRestorePrivilege`.

Protocol v20 adds the read `ProcessInfluence { pid, expected_start_epoch_s, probe }` for the
Influences page (`influence_probes::run_probe`): handle audit, memory walk, debugger, hardware
breakpoints, code patches, loader environment. It is `Reach::Process`, not `Harmless`, because it
looks into memory and environment: a standard user gets it for their own processes only. Bounds:
named loader variables only (never the whole block), 2048 memory findings, the encoded-size check.
It refuses protected processes before it asks for memory rights, and opens only files directly in
System32 or SysWOW64, because module paths come out of the target's own memory. The client
(`influence_answer`) tries its own rights first and asks for what stayed incomplete; the handle
audit goes to the service first.

Protocol v21 adds `DeleteAutorun { id }` (`Reach::Machine`), permanently removing a machine-wide
autorun registration (both active and `AutorunsDisabled` copies) using the same allowlisted
`autoruns_switch::Target::parse` validation as `SetAutorunEnabled`. User-scoped entries are
rejected by the broker and deleted directly in the GUI process; required Windows/TaskMan entries,
KnownDLLs, packaged Store tasks, and Winsock catalog entries are refused.

Constraints that keep it honest:

- `active` is part of the response. A pid missing from `entries` means
  "measured zero" only when `active` is true; otherwise the answer is unknown
  and the UI must render "—". Fabricating a zero is a product invariant
  violation, not a cosmetic one.
- Only non-zero entries are sent, capped at `NET_MAX_ENTRIES` (5,000); disk
  entries are capped at 3,400. Worst-case serialization tests pin both below
  `MAX_RESPONSE_BYTES`. If either cap is exceeded, `active` is false for that
  answer so omitted active processes cannot appear as measured zeros.
- The GUI sends telemetry requests through one worker with a two-second
  response deadline. A service that accepts a request but never replies can
  occupy that worker, but the sampler continues with unavailable telemetry;
  no additional worker threads are created while it is stuck.
- The service owns the trace lifecycle: started on the first request, stopped
  by a watchdog after `NET_TRACE_IDLE` (30 s) without one, so it is not
  tracing when no window is showing the column. That watchdog is the only
  thing that ever stops a network or disk session, so a session is kept only
  when the watchdog thread actually started; otherwise it is dropped and the
  answer is unknown, never a live session nothing can stop.
- Counters are pruned to processes that still exist, using the SERVICE's own
  ToolHelp snapshot. A pid list supplied by the client would let the client
  shape the answer.

## Filesystem and SCM installation

Installation is the only UAC-requiring step and is handled by a short-lived
headless helper before GUI startup. The helper uses memory/console-only early
logging, never opens the interactive user's file log with an elevated token,
and does not mutate per-user redirect state (important for over-the-shoulder
UAC credentials).

- `%ProgramFiles%\TaskMan` has a protected inherited DACL: System and
  Administrators full control; Built-in Users read/execute only.
- `ensure_data_directory` only accepts `%ProgramData%\TaskMan` and its `logs` if it
  created them or finds them owned by and open to administrators and SYSTEM alone. Any user
  can create folders in `%ProgramData%`, and repairing the DACL of such a folder does
  not help: a handle opened before keeps `WRITE_DAC`. Setup renames a foreign folder to
  `TaskMan.untrusted-<time>`; the service refuses it. `load_manifest` checks the
  manifest's own owner and DACL through its open handle.
- The service enforces redirection trust (`distrust_user_links`): it does not follow
  junctions that ordinary users created.
- `%ProgramData%\TaskMan` has a protected DACL granting only System and
  Administrators full control, with protected Administrator owner/group. The
  installer/service pins each directory against conflicting write/delete
  handles while assigning owner, group, and DACL. The manifest and service
  logs live here. Log startup accepts only TaskMan's exact daily service-log
  filename shape and rejects reparse/nested/non-file entries. Each existing
  file is likewise pinned and checked by handle, rejected if hard-linked, then
  assigned the complete protected security descriptor. At most 14 daily files
  are retained.
- Existing/install-source reparse points are rejected. Source binaries are
  opened without write/delete sharing and hashed through that pinned handle.
  Existing installed binaries are also pinned, rejected if hard-linked, and
  fully secured before their hash is trusted. Replacement uses synchronized/
  write-through staging files, protected security, atomic move, and a final
  destination hash check.
- Upgrade stops the old service and waits for SCM `Stopped` before pinning
  retained logs or replacing binaries, so the old appender cannot conflict
  with security repair. The manifest is replaced atomically only after both
  protected binaries are ready.
- SCM configuration is own-process, plain automatic start (the delayed flag is
  explicitly cleared on install because service-config updates never touch it),
  LocalSystem, unrestricted service SID, required privilege list limited to
  `SeDebugPrivilege`, `SeSystemProfilePrivilege` and
  `SeIncreaseBasePriorityPrivilege`, and restart failure
  actions at 5/15/60 seconds. The last one is for the realtime priority class:
  without it `SetPriorityClass` sets High and reports success, so
  `set_priority_checked` also reads the class back.
- `ControlService` accepts every name the SCM allows (no `/`, `\`, control
  characters; at most 256 UTF-16 units) except the broker's own. A stricter list
  is a dead end for the user, because a refusal never falls back.
- Broker exit codes are machine-readable failure classes: `1` generic broker
  failure, `2` install-integrity failure (the installation does not match its
  pinned manifest — only Repair/Install helps). Windows renders
  service-specific codes in event 7024 as meaningless Win32 error text, so
  the GUI reads the code back through SCM and reports "integrity check
  failed" for code 2 instead of a bare "stopped".
- The service reports `RUNNING` only after manifest validation, ACL creation,
  workers, and the first listening pipe are ready.

Successful installation writes a per-user HKCU marker only after the elevated
helper has submitted the SCM start successfully. Readiness is reported
independently by SCM only after the broker is listening. A later matching
portable/package launch redirects before any window is created to the
protected Program Files GUI and safely forwards arguments. A different package
hash stays in place so it can repair/upgrade the protected generation. An
already elevated launch does not redirect, so elevation is never silently
preserved. Existing autostart and owned Task Manager-replacement registrations
are retargeted to the protected GUI during migration.

Service-only uninstall waits for SCM `Stopped` and deletes the registration;
the original interactive GUI
then clears its own per-user marker. Protected binaries/data intentionally remain: deleting a running GUI
or security-sensitive tree in place is not required to remove privileged
capability and would make rollback less reliable.

Full program removal is owned by `tm-installer`, which additionally restores
an owned Task Manager replacement naming the installed GUI, removes the files,
and removes the ARP entry last. Service opt-out during setup upgrade removes
the old service before calling the shared protected-copy routine. See `installer.md`.

## Operational behavior

- The GUI and service use above-normal process/control-thread priority. High or
  realtime priority is intentionally avoided because it can starve input,
  storage, or recovery work during overload. Background ETW consumer and
  maintenance threads (`tm-*-etw`, `tm-file-start`, `tm-file-maint`) explicitly
  drop to `THREAD_PRIORITY_LOWEST` (base priority 8 in an
  `ABOVE_NORMAL_PRIORITY_CLASS` process — normal OS priority without
  `THREAD_MODE_BACKGROUND_BEGIN`'s memory-priority penalty) so machine-wide
  telemetry never preempts boot, updates, or interactive workloads on
  low-core-count CPUs.
- Shutdown coordinates `BROKER_STOPPING` between `run_broker`, `TraceCleanup`,
  `tm-file-maint` and the file, network and disk requests, which check it under
  their slot's lock, so teardown clears service-hosted trace
  slots cleanly and cannot race into starting an orphaned kernel ETW session;
  the Windows service panic hook also calls `stop_live_etw_sessions()` before
  aborting and flushes the file appender on orderly exit.
- In `file_etw.rs`, per-PID reverse indices (`open_by_pid`, `pending_counts`,
  `unresolved_by_pid`) avoid full-table scans on `Process/End`, `evict`, and
  `sample_from`; eviction skips unevictable PIDs with a close-gated cooldown
  and walks eligible candidates at the session cap; `OpEnd` and `other_request`
  bypass the mutex when `pending_len == 0`; `FILE_DIRECTORY_FILE` creates skip
  path decoding/insertion; `resolve_name` reuses scratch buffers and filters
  known non-volume pseudo-devices from drive rescans; and cleared/pruned maps
  shrink dead bucket arrays.
- Broker client authorization is image-PATH based: any session running outside
  the protected install location (dev tree, portable copy) is rejected with
  "client is not the protected TaskMan GUI" even when the service is healthy.
  `service_state` classifies this as `CoreServiceState::ForeignClient` instead
  of a generic auth failure, and the Advanced settings surface offers a
  "switch to installed copy" action
  (`core_service::relaunch_into_installed_gui`) that spawns the installed GUI
  with `--single-instance-handoff` and closes the foreign session. A successful
  repair/upgrade from a foreign session therefore needs this switch (or an app
  restart, which the startup redirect handles) before the service is usable;
  repair itself does not fail. An elevated session may switch too: this is an
  explicit click, and the installed GUI inherits the elevation on purpose. Only
  the redirect at startup leaves an elevated session alone.
- `service_state` keeps the two ways a ping can fail apart. A broker that
  ANSWERS and refuses is `"broker authentication failed"`; a pipe that never
  answered while SCM reports RUNNING is `"its control pipe did not answer"`.
  Both stay `Degraded` — a reachable service with a silent control pipe is a
  real fault — but the old code reported every failure as authentication and
  sent users to a repair that cannot help.
- The GUI recovers from a service that starts AFTER it without a restart, and
  this is deliberate: `BrokeredActions` is always the Windows action surface,
  every broker call opens the pipe fresh, Advanced settings re-queries state
  every 3 s, and the sampler asks the broker again on EVERY tick while its
  source is `Unavailable` — `NET_SOURCE_RETRY` (30 s) throttles only the
  expensive LOCAL ETW start, because an absent broker costs one `CreateFileW`
  that fails immediately. Backing both off together is what made a service
  installed from Advanced settings take up to 30 s to start filling the
  columns. What remains is inherent: a rate needs two cumulative samples, and
  the first drained disk window is discarded below `MIN_WINDOW_MS` (100 ms),
  so the columns fill about two ticks after the broker answers. The sampler
  additionally tolerates
  `BROKER_MISS_TOLERANCE` (3) consecutive unreachable ticks before giving up a
  working broker source for that 30 s window, so one collision or a broker
  restarting under SCM recovery no longer blanks the network and disk columns.
  A REJECTION is still final on the first occurrence: that is a policy
  decision, not a transient. Missed ticks report unknown ("—"), never zero.
- GUI actions run in two independent bounded executor lanes (32 each), so one
  wedged OS API cannot stall every action and overload is surfaced explicitly.
  Platform calls are never run inline on the renderer thread if worker startup
  or bounded dispatch fails.
- SCM stop and the synchronous accept loop coordinate through a condition
  variable: the stop thread waits eventfully for the current listener before
  connecting to wake it, so a stop racing listener creation cannot strand
  service shutdown.
- Service-mode panics abort the whole broker process rather than silently
  losing one worker; SCM then applies the configured clean-image recovery.
- GUI startup is lazy and single-instance. Explicit elevation performs a
  bounded mutex-ownership handoff so the old instance cannot reject or strand
  the replacement, and programmatic exit bypasses close-to-tray. Tray objects
  are created only when needed; close-to-tray and per-user autostart are
  optional settings. Autostart migration only rewrites command lines TaskMan
  can prove it generated; conflicting third-party values remain untouched.
- Renderer policy is independent: Windows WGPU is D3D12-only and low-power by
  default, with Glow as the compatibility fallback. Vulkan is not shipped in
  the Windows WGPU feature set.

## Validation and manual checks

Headless checks:

- `cargo test -p tm-platform --lib`
- `target/release/taskman-service.exe --selfcheck`
- final `python build.py --check`, then `python build.py --host-only`

The self-check does not install/start the service or mutate ACL/registry/SCM
state. Installation, UAC, tray behavior, visual tree interaction, ACL readback,
service recovery, multi-user denial, and upgrade/rollback need a disposable
Windows VM/manual session. Do not exercise those on an active desktop when the
user requested window-free testing.

The final 2026-08-31 headless run passed all 166 workspace tests and returned
protocol v1 with 65,536-byte request/response caps from the release service
self-check. The packaged service is 1,378,816 bytes.

## Open questions / stale risk

- Production signing and an installer/update chain should verify publisher
  signatures in addition to protected paths/hashes.
- Authorization intentionally binds one installing user SID. A future
  multi-user design needs explicit per-user enrollment/revocation, not a broad
  `Authenticated Users` pipe ACE.
- Pipe workers use bounded synchronous I/O. An authenticated client can occupy
  both workers by connecting and stalling, although it cannot create unbounded
  threads, buffers, or queues. The GUI's telemetry deadline limits its own
  sampling freeze, but service workers and action requests still need
  installed-service fault injection before per-request cancellation is added.
- Processor-group-aware affinity (>64 logical CPUs) needs a versioned protocol
  extension; the current `u64` mask must not silently truncate.
