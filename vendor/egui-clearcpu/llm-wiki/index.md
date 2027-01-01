# llm-wiki Index

Last cross-checked: 2026-12-22 (rebase onto upstream `main` after 0.38.1)

`llm-wiki` is compact, derived project memory for maintainers and agents. It covers only what this
fork adds; upstream's own documentation is in `ARCHITECTURE.md`, `CONTRIBUTING.md` and the crate
docs. When the wiki and the code disagree, the code wins.

## Read order

1. `../FORK.md` for what diverges from upstream, why, and how to rebase.
2. `repo-map.md` before changing an unfamiliar part.
3. The topic page below.

## Pages

- `repo-map.md` - where the fork's code lives and which files are risky at a rebase.
- `render-pipeline.md` - sub-pixel text, the CPU renderer, the wgpu text path and the rules that
  must not break.
- `build.md` - the gate, the manual GPU suite, CI, releases and use from another project.
- `known-debt.md` - accepted limitations and open questions.
- `changelog-guidelines.md` - how to write `FORK-CHANGELOG.md`.
- `secret-leak-prevention.md` - mandatory checks before and after every commit.
- `log/recent.md` - recent work.

## Maintenance

- Update a page when durable behaviour changes, and its date with it.
- Accepted limitations go to `known-debt.md`, not into scattered TODO comments.
