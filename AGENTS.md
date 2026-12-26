# AGENTS.md — ratchet-cli

`ratchet` is a standalone binary that enforces **ratchet gates**: quality gates
that compare a **count** against a **baseline** that may only move in one
declared direction, plus **drift gates** for generated files.

**Rules only, no decisions.** Durable decisions live in `SPEC.md`; open work in
GitHub Issues. English — code, comments, docs, commit messages.

## Green commands (the gate)

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build && ./target/debug/ratchet check --no-ratchet
python3 scripts/target-gc.py || true
```

The first four commands are the gate and must all pass before a commit;
run the block under `set -e` (or check each exit), so the advisory final
`|| true` line cannot mask a gate failure. `cargo fmt` (without `--check`)
fixes formatting — never hand-format. `cargo test` needs Node.js on `PATH`:
without it the node-gated tests skip silently (CI installs it for exactly
this).

The fourth command is the repo's own gate: `cargo build` produces `target/debug/`,
`ratchet check` runs from the repo root; rules in `ratchet.config.jsonc`,
counters in `scripts/count.sh`, baselines in `ratchet.baseline.json`.
The final `target-gc.py` line is post-gate housekeeping only: it bounds
`target/` at 5 GiB (`$TARGET_GC_MAX_GB`), never runs on a schedule, and its
fail-closed exit cannot turn a green gate red (`|| true`); the self-gate
binary is protected by default. Its tests: `python3 -m unittest discover
-s tests -p 'target_gc_test.py'`.
Ceilings only decrease, floors only increase: `check` tightens `auto`
baselines on a green run; `fixed` ones move only via `baseline update` /
`baseline raise` (+reason).

## Dependencies

Keep them few and justified: every dependency is a supply-chain and build-time
cost; prefer the standard library over a crate for anything small. Runtime
network use is the optional once-a-day update check (independent of `issues`)
and the opt-in `issues` counter; an unconfigured `issues` counter never connects.

## Design rules that are not negotiable

1. **Gate evaluation must not mutate source files.** `--fix` only regenerates
   generated files. A green `check` can update the baseline even without
   `--fix`; `release` separately writes the manifest and changelog.
2. **Deterministic output**: sorted, no timestamps, no absolute paths, no
   machine names; the same tree produces the same bytes.
3. **A baseline is machine-written**, never hand-edited, and may only move in
   the direction the rule declares.
4. **A counter is project-specific, the mechanic is not.** The binary owns
   baseline handling, direction, monotonicity and reporting; the project
   owns the counting.
5. **Fail closed**: an unreadable config, a crashed counter or an empty
   selection is a failure, never a green.

## Branches, commits, pull requests, issues

Never commit to `main`. Branches use `<type>/<slug>`. One Conventional Commit
per self-contained change (`feat|fix|docs|refactor|test|chore|perf` + optional
scope); `git add` explicit paths only — never `git add -A`; verify with
`git show --stat`. The merge queue squashes, so `main` carries one commit per
PR; amend only unpushed commits. Merge only through the merge queue with
`gh pr merge`; never `--admin`, never push directly to `main`. Required CI
checks are the three matrix jobs (`ubuntu-latest`, `macos-latest`,
`windows-latest`).

Every actionable item is a GitHub issue with a Conventional-commit-style title,
one severity label (`severity:critical|high|medium|low|info`) and an assignee;
a PR closes it with `Closes #N` and names its verification. There is no
`AGENTS.todo.md` here.

## Release

`ratchet release [--dry-run] [--from <tag>]` computes the next version and
changelog block since the last release tag (or `--from`); options combine. It
writes the configured version file and changelog unless `--dry-run`, never a
tag. A version tag `vX.Y.Z` matching `Cargo.toml` triggers
`.github/workflows/release.yml`: raw per-OS/arch binaries, archives (`.tar.gz`,
`.zip` on Windows) and `checksums.txt` in a draft release. `ratchet update`
verifies the raw binary's SHA-256 before replacing the installed binary.
`cargo build --release` builds locally.
