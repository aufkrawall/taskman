# Agent Instructions

This repository is a fork of [emilk/egui](https://github.com/emilk/egui): one upstream version
plus a series of topic commits on the branch `clearcpu`. `FORK.md` is the inventory of what
diverges and holds the rebase runbook. Read it before changing fork code.

## Critical workflow

- **Toolchain:** `rust-toolchain` pins upstream's Rust version; rustup picks it up on its own.
  Cargo lives in `~/.cargo/bin`.
- **Development loop:** iterate with `cargo test -p <crate>` for the crate you touch. The
  software renderer is not a default feature of eframe; test it with
  `cargo test -p eframe --no-default-features --features accesskit,default_fonts,software,wayland,x11`.
- **Close with exactly one gate:** `python scripts/check_fork.py`. It runs fmt, clippy and the
  tests for the crates this fork changes, including the software-renderer build. It does not
  cover the demo, plot and example crates.
- Changes to LCD or grayscale text on the GPU also need the manual hardware suite; see
  `llm-wiki/build.md`. CI has no suitable GPU.
- Never infer success from the exit status alone; read the diagnostics.
- Commit after code changes, with plain git commands and only task-owned files. Split larger work
  into small, self-contained commits that each build on their own. The gate runs once, at the end.
- **Shell:** on Windows, use `pwsh` 7 rather than `powershell.exe` 5.1. Write multi-line content
  with the file tools instead of passing it on the command line, which can truncate it or drop
  backslashes.
- Do not push unless explicitly asked. Never push to, open issues at or open pull requests
  against `emilk/egui` unless explicitly asked.
- Every commit must pass the pre-commit and post-commit checks in
  `llm-wiki/secret-leak-prevention.md`.
- Record notable changes in the unreleased section of `FORK-CHANGELOG.md`, following
  `llm-wiki/changelog-guidelines.md`. `CHANGELOG.md` and the per-crate changelogs belong to
  upstream; do not edit them.
- Mistrust code, comments and `llm-wiki` alike; verify against current behaviour.

## Rules for fork changes

- **New files over edits.** Every edit to an upstream file is work at each rebase and has to earn
  its place. Do not reformat, rename or clean up upstream code in passing.
- **Off means unchanged.** With the fork's features switched off, output stays byte-identical to
  upstream. Behaviour changes that apply anyway are listed in `FORK.md` and in the changelog.
- **No platform policy.** The fork does not depend on the `windows` crate. Reading system text
  settings, monitor layout or DPI awareness is the app's job; it hands plain values to the fork.
- **Mark edits in upstream files** with `CLEARCPU:` or `CLEARCPU (#n)`, where `n` is the section
  in `FORK.md`. Update that section in the same commit.
- **Name the topic.** End the commit message with `Topic: <subject of the topic commit it belongs
  to>`, so the next rebase can fold it in. A new topic gets a new section in `FORK.md`.
- **Do not rewrite `clearcpu` outside a rebase onto a newer upstream version,** and never move or
  delete a published `*-clearcpu.*` tag. Other projects build from them.
- Write public documentation for any egui user, not for one app.

## Engineering rules

- Prefer root-cause fixes over workarounds; never hide or weaken failures.
- No sleeps or timing bandaids as race fixes, and none in tests.
- For a bug fix, add a regression test that fails without it where the test infrastructure allows
  it. Otherwise say why there is none.
- Presenting, surfaces and window visibility cannot be verified headlessly. Say what was not
  checked and let the user confirm it.
- If a bug would be hard to diagnose when it comes back, add logging for the relevant state changes
  and failures along with the fix.
- Keep logging rate-limited; no output on hot paths.
- Treat logs, dumps and captures as sensitive and never commit them.

## Test apps

- Prefer headless or scripted runs. Open a visible window only when presenting, focus, DPI or other
  real window behaviour is what is being tested, and disturb the user's desktop as briefly as
  possible.
- Keep runs short and give every started process a stop condition.
- Shut down everything that was started, including child processes and after a failure, and check
  that nothing is left running. Leave processes alone that you did not start.

## `llm-wiki/` workflow

- `llm-wiki/` is derived memory, not the source of truth. Start at `llm-wiki/index.md` and check
  `llm-wiki/log/recent.md` for recent work.
- Update the affected page when durable knowledge changes: design, invariants, build and test
  steps, root causes, rejected approaches. Skip it for trivial edits.
- Mark unverified claims as open. Never paste raw logs.
