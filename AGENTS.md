# Agent Instructions

The program is called **TRusty Task Man** (`tm_core::APP_NAME`). Use that name
in everything a user sees. Files, folders, registry keys, the service, trace
sessions and packages keep `taskman`/`TaskMan`, because installed copies are
found by those names. The wiki and code comments may say TaskMan for short.

## Critical workflow

- **Platform/toolchain baseline:** Windows 11 dev machine, Git Bash, Rust
  nightly 1.103 (any 1.95+ works; edition 2024). Cargo lives in
  `~/.cargo/bin`; when it is not on PATH run
  `export PATH="$HOME/.cargo/bin:$PATH"` first. Python 3.10+ is available
  for `build.py`.
- **Default development loop:** iterate with
  `cargo test -p tm-core` / `cargo test -p tm-platform` (seconds each) and
  `cargo build -p tm-app` for type feedback (~5 s warm). Stay in this loop;
  do NOT run the full pipeline after every edit.
- **Close with exactly ONE gate.** The gates are nested — the heavy gate
  makes the light ones redundant:
  - Ordinary change → `cargo test -p <touched-crate>`.
  - Cross-crate changes, engine/model/settings/platform changes, or anything
    startup-sensitive → full gate: `python build.py --check` — fmt --check,
    clippy `-D warnings`, workspace tests, then the complete release set and
    the completeness check (see the release bullet below). `--host-only`
    narrows it to the host artifact.
- The light gate does NOT cover lint or cross-crate breakage.
- The heavy gate covers formatting, clippy with warnings-as-errors, all
  workspace tests (incl. Windows integration tests), and release packaging.
- The heavy gate runs clippy under the DEFAULT toolchain (nightly here); CI
  runs stable, and the two lint sets differ. Before pushing a change that
  adds or reshapes loops, indexing or matches, also run
  `cargo +stable clippy --workspace --all-targets --all-features --target-dir target/clippy-stable -- -D warnings`
  — see `llm-wiki/build.md` § CI.
- **Always end a code-change session with a release build**
  (`python build.py`; already covered when the heavy gate ran) so
  `target/release/taskman.exe` — the binary the user actually launches — is
  never stale relative to the commit, and `dist/` holds the complete release.
  `--host-only` is enough when only that binary matters, but it leaves `dist/`
  partial and skips the completeness check. The dev loop above only refreshes
  `target/debug`; a warm incremental release rebuild is cheap by design
  (thin LTO, parallel codegen).
- **Release/deployment:** `python build.py` builds the WHOLE release, on any
  host — native Windows, a WSL2 distro or native Linux: Windows x86_64 and
  ARM64 zips plus setup installers, Linux x86_64 and ARM64 tarballs, the
  pacman/deb/rpm packages, a `.sha256` sidecar each, then it fails while
  anything is missing. **A successful `python build.py` means `dist/` holds the
  complete release**; that is the expected end state of an agent session, so do
  not report success on a partial `dist/`. Each artifact comes from the
  environment that can build it (see `llm-wiki/build.md` § Release artifact
  set): the Linux build uses `cross` or `cargo-zigbuild` and falls back to the
  self-contained `rust-lld` musl path (x86_64, headless); the Windows build is
  native on Windows and `cargo-xwin` elsewhere; `makepkg` and the deb/rpm
  staging run in a WSL distro when the host is Windows. A missing toolchain
  fails the run with the command to fix it instead of skipping silently:
  `--allow-missing` (and every narrowing switch: `--host-only`,
  `--windows-only`, `--linux-only`, `--no-package`, `--no-arm64`,
  `--no-windows`, `--no-arch-package`, `--no-distro-packages`) opts out of the
  completeness requirement.
- **Every release ships the Linux packages too, always:** the pacman package
  and the Debian/Ubuntu and Fedora packages belong to the release artifact set
  next to the tarballs and installers — a release missing any of them is
  incomplete and must not be published. `python build.py` builds them itself:
  `makepkg` natively on an Arch host or through `wsl.exe` in an Arch WSL
  distro, and the deb/rpm payload in a WSL distro when the host is Windows
  (`install-linux.sh --packaged` needs POSIX file modes). See
  `llm-wiki/build.md` § Release artifact set for the asset list.
- **Release-bump CI:** Keep version-bump commits metadata-only and create them
  locally with `[skip ci]` in the commit body. Run
  `python build.py --check --audit` on that exact bump tree and push `main`
  only after it passes, as documented in `llm-wiki/build.md` § Publishing a
  release. Never use the marker for code changes or to bypass a failed gate;
  normal commits and pull requests still run CI.
- Compile-time policy: profiles are tuned for fast iteration and fast
  releases (thin LTO, parallel codegen units, line-tables-only debuginfo).
  Do NOT reintroduce fat LTO / `codegen-units = 1`; the measured benefit was
  single-digit milliseconds of startup against minutes of serialized
  linking.
- Prefer quiet output for agent runs; cargo's warnings still surface on
  stderr and failures fail the command. Never infer success from exit status
  alone — inspect the diagnostics and confirm the changed behavior or
  artifact when practical.
- Read large logs, compiler/test output, traces, and dumps with targeted
  searches or head/tail ranges instead of loading thousands of lines into
  context; keep full output available when it is evidence.
- Always commit after code changes.
- Match the surrounding code's indentation, naming, comment density, and
  line endings (UTF-8, LF); keep edits narrowly scoped and inspect the diff
  before building. Do not reformat whole files.
- Before committing, run the relevant tests and ensure they pass.
- Commit only task-owned changes with plain git commands (`git status`,
  `git add -- <paths>`, `git commit -m "..."`). Broad `git add` only after
  verifying every worktree change is task-owned.
- Do not push to a remote unless explicitly requested.
- Every agent-created commit must pass the mandatory pre-commit and post-commit
  secret-leak checks in `llm-wiki/secret-leak-prevention.md`; never push a commit
  that has not passed the post-commit check.
- Maintain root `CHANGELOG.md` using `llm-wiki/changelog-guidelines.md`: record
  changelog-worthy task-owned changes in the current unreleased section before
  committing.
- Always consult `llm-wiki/` for non-trivial work in an unfamiliar area; for
  trivial localized work, read only the directly relevant page(s).
- Keep `llm-wiki/` current when durable project knowledge changes.
- Mistrust code, comments, and `llm-wiki` alike — verify against current
  behavior.
- **Environment gotchas:**
  - Long inline heredocs (>6 KB) get truncated in some shells here — write
    patch scripts to a file first, then execute them.
  - In the agent sandbox cargo cannot reach crates.io (Schannel TLS is blocked):
    a plain build dies at `Updating crates.io index`, and `--offline` fails for
    any crate the local registry lacks. Run the Linux half in WSL (real network),
    and on Windows wrap the command as
    `python tools/offline-crates.py -- cargo test -p tm-app`; see
    `llm-wiki/build.md` § "Building where cargo cannot reach crates.io".
  - The release artifact set is one command: `python build.py`. `build.py`
    starts `wsl.exe` itself for the packages that need POSIX, so the old
    three-step split is gone. If a sandbox does refuse that child process, the
    run fails naming the missing package instead of shipping a partial release;
    then run
    `wsl.exe -d <distro> -- python3 /mnt/c/<checkout>/tools/linux_packages.py`
    by hand (prefix `MSYS_NO_PATHCONV=1` in Git Bash) and
    `python build.py --finalize-dist`. `build.py` unpacks zig into `.zig/` and
    keeps the `cargo-zigbuild` and zig caches in `target/`, so nothing it runs
    writes outside the checkout. See `llm-wiki/build.md` § "Release artifact
    set".
  - Write multi-line scripts with the Write tool and change them with Edit;
    avoid `sed -i` for replacements that contain backslashes or quotes
    (Git Bash escaping mangles them).
  - Tests that flip process-global state (settings path override) must hold
    `TEST_OVERRIDE_LOCK`; two such tests exist in `tm-core/src/settings.rs`
    — follow that pattern for new ones.
  - GUI behavior cannot be verified headlessly; use the diagnostic env vars
    in `llm-wiki/debug-tools.md` and let the user confirm visuals.
  - Integration tests spawn/kill real processes; keep them short-lived.

## Engineering rules

- Prefer root-cause fixes over workarounds; never hide or weaken failures.
- Think through the actual root cause before proposing a fix; if the proper
  fix is bigger, do the bigger change.
- No sleeps/timing bandaids as race fixes; no racy or timing-sensitive
  behavior. Engine tests use event-driven waits (`wait_for`) with deadlines.
- No enforced file-size ceiling; keep modules focused like the existing tab
  modules.
- Preserve intended features, compatibility guarantees, performance
  characteristics, and public contracts unless the requested change
  explicitly alters them.
- Keep behavioral fixes reviewable: do not bundle unrelated formatting,
  cleanup, generated churn, or opportunistic refactoring with them.
- Missing telemetry must render as unavailable ("—"/"Unknown"), NEVER as a
  fabricated zero/false (core product invariant).
- Treat logs, dumps, captures, and user data as sensitive; never commit
  secrets, dumps, logs, or large generated artifacts (`dist/`, `target/`,
  `*.png` are gitignored).

## Changelog and release notes

- Maintain root `CHANGELOG.md` using `llm-wiki/changelog-guidelines.md`.
- Describe the observable issue, behavior change, compatibility effect, or
  capability first; keep internal implementation detail secondary.
- Prefer concise bold lead-in anchors (`- **<Anchor>:** <details>`) and standard
  Keep a Changelog categories (`New`, `Improved`, `Fixed`, `Changed`, `Security`)
  so entries remain highly scannable.
- Record changelog-worthy task-owned changes in the current unreleased section
  before committing; keep release notes aligned with the changelog.

## Secret leak prevention

- Treat secret safety as a commit gate, not an optional security-audit task.
- Every agent-created commit must pass the mandatory pre-commit and post-commit
  secret-leak checks in `llm-wiki/secret-leak-prevention.md`; never push a commit
  that has not passed the post-commit check.
- Before committing, inspect staged/untracked task-owned files, the staged patch
  (`git diff --staged`), and the planned commit message; run repository-provided
  (`python build.py --audit` / `gitleaks detect`) or available local scanning.
- After committing, inspect the exact created commit (`git show --stat --patch HEAD`),
  and run commit/history secret scanning when available.
- If scanners are unavailable, perform the documented manual fallback; scanner
  absence never means the check may be skipped.
- Stop before push on any suspected leak. Remove/redact it, rewrite affected local
  commits as appropriate, and rotate/revoke real credentials according to project
  policy.
- Never reproduce full discovered secrets in logs, reports, changelogs, issues,
  PRs, or commit messages.

## Project-specific constraints

- Windows 11 is the primary host; the Linux/macOS backends are built by
  `build.py` and must remain valid.
- Normal GUI startup must not require UAC. Machine-wide writes go through the
  LocalSystem broker (`llm-wiki/core-service.md`), and an explicit broker
  rejection never falls back to the GUI token.
- The service must never run from a user-writable directory.

## Build, diagnostics, and tests

- Fix newly introduced errors/warnings plus pre-existing issues in touched
  files; no unrelated repo-wide cleanup.
- Regression coverage and diagnosability are first-class deliverables, not
  optional polish. For bug fixes or behavioral corrections, explicitly assess
  both regression coverage and diagnostics even when existing tests pass;
  strongly prefer a focused automated regression test that fails before the fix
  and passes after it. The repo has unit tests per module plus Windows
  integration tests in `crates/tm-platform/tests/integration.rs`.
- For features, cover the new contract and important edge cases when suitable
  test infrastructure exists.
- Do not add low-value tests solely to satisfy a blanket testing rule; prefer
  tests that pin an invariant or reproduce the defect.
- If additional regression coverage or diagnostics are deliberately not added
  for a non-trivial behavioral change, state the reason.
- No sleeps in tests; poll conditions with bounded deadline loops.

## Debugging and logging

- High-signal, rate-limited logging only (see `tracing::warn!` on slow
  ticks/actions); no hot-path noise.
- Improve diagnostic logging only when it materially explains state
  transitions or failures; never log secrets or unnecessary user data.
- Startup phases are marked through `StartupTrace::mark` (tm-app/main.rs);
  keep new startup-relevant milestones marked there.

## Debugging tools and paths

| Tool | Purpose | Invocation |
| --- | --- | --- |
| `tools/discover-debug-tools.ps1` | Non-mutating Windows SDK/MSVC/Sysinternals/Rust tool discovery | `powershell -ExecutionPolicy Bypass -File .\tools\discover-debug-tools.ps1` |
| Discovery regression test | Regression test for generic debug-tool discovery | `powershell -ExecutionPolicy Bypass -File .\tools\tests\test-debug-tool-discovery.ps1` |
| `--selfcheck` | Headless sampling smoke test, prints JSON summary | `target/release/taskman.exe --selfcheck [--mock]` |
| `TASKMAN_RENDERER=cpu\|d3d12\|vulkan\|metal\|opengl\|software\|wgpu` | Pin one compiled renderer backend | env var before launch |
| `TASKMAN_GPU=cpu\|d3d12\|vulkan\|metal` | Override the saved renderer preference for one run (fallbacks allowed) | env var before launch |
| `TASKMAN_FPS_PROBE=1` | Continuous repaints + fps overlay vs display Hz | env var |
| `TASKMAN_SCROLL_PROBE=<s>` | Scripted wheel scroll + page cycling (headless-safe) | env var |
| `TASKMAN_DIALOG=settings\|run` | Open a dialog at startup (UI tests) | env var |
| `TASKMAN_PERF=<key>` | Preselect Performance resource (`cpu`, `mem`, ...) | env var |
| `TASKMAN_DATA_DIR` / `TASKMAN_CONFIG_DIR` | Isolate data/config dirs (tests) | env var |
| `tools/capture.ps1` | Window capture automation | see script header |

- When `tools/discover-debug-tools.ps1` and `debug-tool-manifest.json` exist on
  Windows, use the manifest as machine-specific path evidence instead of
  duplicating SDK/MSVC discovery logic.
- Verify tool availability before relying on a documented path; hardcoded
  paths are local examples, not guarantees.
- Never mutate global debugger flags, registry/system settings, binaries,
  symbols, or persistent environment state unless explicitly requested and
  justified.
- Dump, symbol, and binary-inspection inventory and rules:
  `llm-wiki/debug-tools-security-audit.md`.

## `llm-wiki/` workflow

- Canonical derived memory, not source of truth. Start at `index.md`;
  orient via `repo-map.md` before touching unfamiliar subsystems; check
  `log/recent.md` for active areas.
- Read `log/` archives only for historical context; keep chronology, partial
  investigations, and one-off notes in `log/recent.md`.
- Mark unverified claims explicitly as open questions or stale-risk.
- Prefer updating existing pages over creating new ones; add a page only for
  a reusable topic, and never paste raw logs or long command output into
  durable pages.
- Update pages when durable knowledge changes: architecture, behavior,
  build/test/package/deploy/debug workflows, root causes, invariants,
  conventions, rejected approaches, and important follow-ups. Skip trivial
  edits.
- After wiki + code changes, semantically check for contradictions, stale
  claims, duplicates, orphan pages, broken links, missing source anchors, and
  merge/delete/archive candidates.
