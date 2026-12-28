# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-10-21

The first release. This entry is written by hand — from `0.2.0` on, every
block is written by `ratchet release`.

### Added

- the gates: a count against a baseline that may only move in one declared
  direction
- the drift gates: the generated files, compared with their committed
  counterpart
- the findings registry: a list of findings becomes a number
- the Markdown report: a run rendered into one file
- the pre-release check: a command compared with its committed snapshot
- the GitHub Action: validate the gates, or move the baseline deliberately
- the self-update: the newest release, checksum verified

## [0.2.0] - 2026-10-21

### Added

- the release step — the version and the changelog from the history (release)

### Fixed

- the publish needs the repository, and the release can run again (release)
- the report says that it is generated — and how (report)

## [0.3.0] - 2026-10-21

### Added

- the drift gate creates the directory of the generated file (drift)

### Fixed

- the paths of a project may not leave the repository root (path)

## [0.3.1] - 2026-10-22

### Fixed

- the moving tag `v1` follows the action (action)
- the drift gate creates the directories the system needs (drift)

## [0.3.2] - 2026-10-23

### Fixed

- create verify and baseline directories at resolved paths (paths)
- compare linked snapshots at the resolved path (verify)
- roll back partial directory creation (drift)
- clean traversal directories behind links (verify)
- clean traversal directories during fixes (drift)
- revalidate snapshot restore paths (verify)
- resolve Windows-only clippy errors (ci)
- support config paths and pinning tests (windows)
- resolve action CI path failures (windows)
- resolve CI portability failures (windows)
- escape paths in report test config (windows)
- test deferred binary updates (windows)
- address approved-review follow-ups (verify)

## [0.3.3] - 2026-10-23

### Fixed

- build the linux assets on ubuntu 22.04 (release)

## [0.4.0] - 2026-10-24

### Added

- count GitHub findings as a backend (issues)
- add path-scoped metric gates (scopes)

## [0.5.0] - 2026-10-24

### Added

- use GitHub CLI token fallback (issues)

## [0.5.1] - 2026-10-24

### Fixed

- ignore unselected symlink files (file-metrics)

## [0.6.0] - 2026-10-30

### Added

- tolerate outdated exception artifacts and add --strict (#15) (stale)
- ship the agent-rules preset with built-in counters (#16) (config)

## [0.6.1] - 2026-10-30

### Fixed

- skip symlinked directories instead of failing (#19) (file_metrics)

## [0.6.2] - 2026-10-30

### Fixed

- do not count automation commits as unverified (#22) (agent-rules)

## [0.6.4] - 2026-11-09

### Fixed

- exclude git-ignored paths by default (#26) (file-metrics)

## [0.7.0] - 2026-11-17

### Added

- contain filesystem operations in a capability root (#29) (engine)

## [0.8.0] - 2026-11-18

### Added

- auto-tightening baselines: `check` moves an `auto` rule's ceiling down / floor
  up on a green run and writes the new value; `check --no-ratchet` runs without
  writing (#34) (baseline)
- per-rule `"baseline": "auto" | "fixed"` — `fixed` keeps a constant limit;
  `auto` is the new default and refuses `baseline raise` (#34) (config)

### Changed

- baselines now tighten by default. Rules that must stay at a
  constant limit — maximum line length, architecture rules — need an explicit
  `"baseline": "fixed"`; `baseline raise` applies only to fixed rules (#34)

## [0.8.1] - 2026-12-13

### Fixed

- --locked in CI, issues-counter serialize round-trip, tear-pbt MSRV pin (#42)

## [0.9.0] - 2026-12-17

### Added

- count source files over 600 lines (preset)
- existing projects: run `ratchet baseline init` once — the new
  `source-file-max-lines` preset rule is red (`missing-baseline`) until it
  has a baseline

## [Unreleased]

### Fixed

- ship the preset's `unverified-commits` rule with `"baseline": "fixed"` (#52)
  (preset): the whole-history count only grows, so `auto`-tightening could
  never fire and `baseline raise` was refused out of the box. Consumers that
  copied the preset rule into their config to flip the mode can remove the
  copy after upgrading; the recorded baseline value is unaffected.

- count the unverified-commits `since` date window, and fail closed on an
  unreadable git history instead of a silent zero — the false green is gone
  (#53) (agent-rules)
- propagate built-in counter measurement failures instead of counting them
  as zero: a failed tracked-file listing (`rule-file-name`), a failed read
  of the selected commit range (`gates-untouched`), and unreadable
  `docs/plans` entries or plan files (`plan-status-line`, invalid UTF-8
  included) are now operational errors; a successful empty result, a
  missing `docs/plans` directory, and `gates-untouched` without a selected
  range stay zero (#59) (counter)
- exclude Git metadata from `file_metrics` walks: entries named `.git` —
  a `.git` directory at any level and the `.git` file of a linked worktree
  or submodule — are no longer measured, even with broad globs and
  `respect_gitignore: false`, so local Git metadata cannot change a
  measurement of the same tree (#55) (counter)
