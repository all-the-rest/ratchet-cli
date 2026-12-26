#!/usr/bin/env python3
"""target-gc.py — keep a Cargo target/ directory below a size threshold.

WHY
---
Cargo has no native size limit for target/, and nothing ever removes
stale artefacts: every feature combination, profile, target triple and
rustc version leaves its outputs behind. Measured locally (2026-12-26):
prime-photos/target 32G, hex/target 45G, ratchet-cli/target 4.9G for a
single crate. The [profile.dev] snippet in Cargo.toml (line-tables-only
debug info, none for dependencies) shrinks new builds; this script bounds
the total by evicting the oldest untouched files whenever the directory
grows past the threshold.

HONEST LIMITS
-------------
This is a threshold cleanup AFTER successful gates, not a hard cap DURING
a build: a single cargo invocation can still write past the limit while it
runs. The next invocation of this script brings it back below. There is no
stable native Cargo knob for a hard cap (checked against the official
Cargo book, profiles/build-cache chapters, 2026-12-26). Reclaimed bytes
count unique inodes fully unlinked, so hardlinks never inflate the number.

SAFETY (fail closed)
--------------------
- Target root must be a plausible Cargo target directory (Cargo markers or
  Cargo-owned profile directories), never /, $HOME, the repo root or an
  ancestor of it, and never a directory with a Cargo.toml at its root.
- Only regular files inside Cargo-owned profile roots are evicted. Symlinks,
  special files and foreign top-level directories are never touched, and
  empty-directory pruning is restricted to those same Cargo-owned roots.
- Active Cargo/rustc detection inspects process cwd, argv and Cargo env
  (Linux /proc; macOS ps/lsof with env treated as unknown). Relative-path
  invocations are caught via cwd. Any unreadable process metadata, listing
  failure or ambiguous attribution refuses deletion (exit 3).
- Only files untouched for at least --min-age-days (default 1, both mtime
  and ctime) are candidates, oldest first. Externally hardlinked files are
  skipped; for hardlinks wholly inside target/ bytes are counted once.
- The self-gate executable target/debug/ratchet (and .exe), the Cargo
  markers, the lock and any --protect paths (plus their hardlinks) are
  protected.  --protect / $TARGET_GC_PROTECT covers project-specific
  non-disposable outputs.
- A lock file serialises gc runs; a stale lock (dead PID) is reclaimed.
  --dry-run makes no filesystem changes at all, including no lock.
- Exit codes: 0 = ok / below threshold / skipped, 2 = invalid arguments or
  unsafe target root, 3 = refused (active or uncertain Cargo/rustc).

USAGE
-----
  scripts/target-gc.py [--max-gb N] [--min-age-days N] [--dry-run]
                       [--target-dir DIR] [--protect REL_PATH ...]
Defaults: max from $TARGET_GC_MAX_GB or 5 GiB, target from
$CARGO_TARGET_DIR or ./target next to the workspace root (this script's
parent directory's parent, falling back to ./target).

INTEGRATION (no daily GC)
-------------------------
Invoke only after a successful canonical gate (scripts/short.sh or
scripts/full.sh), never before it and never on a schedule. Preserve the
gate's exit code; GC's fail-closed exit must not turn a green gate red:

    status=0
    # ... canonical gate commands, accumulating status ...
    if [ "$status" -eq 0 ]; then
        python3 "$ROOT/scripts/target-gc.py" || true
    fi
    exit "$status"

With `set -euo pipefail` in short.sh / full.sh, reaching the last line means
all gates passed, so appending `python3 "$ROOT/scripts/target-gc.py" || true`
after the final `info "... gate passed"` is sufficient; `|| true` keeps GC's
fail-closed exit (2/3) from changing the gate's exit code. Because full.sh
calls short.sh, defer GC in that nested call so GC runs once at the end of
the outermost gate:

    # short.sh, after all gates passed:
    if [ "${TARGET_GC_DEFER:-0}" -ne 1 ]; then
        python3 "$ROOT/scripts/target-gc.py" || true
    fi
    # full.sh: TARGET_GC_DEFER=1 "$ROOT/scripts/short.sh" "$@"
    # full.sh, after all gates passed:
    python3 "$ROOT/scripts/target-gc.py" || true

Alternative considered: cargo-sweep (external tool, fingerprint-aware).
This script stays dependency-free on purpose; use cargo-sweep instead
if you prefer its exact semantics.
"""

from __future__ import annotations

import argparse
import math
import os
import re
import shlex
import stat
import subprocess
import sys
import time
from collections import Counter
from dataclasses import dataclass

GIB = 1024 ** 3
CACHEDIR_SIGNATURE = "8a477f597d28d172789f06886806bc55"
CARGO_BINARIES = frozenset({"cargo", "rustc", "rustdoc", "rust-lld", "rustc-driver"})
KNOWN_CARGO_TOP_LEVEL = frozenset({"debug", "release", "doc", "package", "tmp", "examples"})
CARGO_PROFILE_SUBDIRS = frozenset({"deps", "build", "incremental", ".fingerprint", "examples"})
DEFAULT_PROTECTED = (
    "debug/ratchet",
    "debug/ratchet.exe",
    "release/ratchet",
    "release/ratchet.exe",
    ".target-gc.lock",
    "CACHEDIR.TAG",
    ".rustc_info.json",
)
TRIPLE_RE = re.compile(r"^[a-z0-9_]+-[a-z0-9_]+-[a-z0-9_-]+$")
PROFILE_HEADER_RE = re.compile(r"^\s*\[profile\.([A-Za-z0-9_-]+)\]\s*$")

EXIT_OK = 0
EXIT_INVALID = 2
EXIT_REFUSED = 3


class DetectionUncertain(Exception):
    """Active Cargo/rustc detection could not be completed confidently."""


class InvalidTargetRoot(Exception):
    """The requested target root is unsafe or not a Cargo target dir."""


@dataclass(frozen=True)
class ProcessInfo:
    pid: int
    argv: list[str]
    command: str
    cwd: str | None
    env: dict[str, str] | None


@dataclass(frozen=True)
class FileEntry:
    mtime: float
    ctime: float
    size: int
    path: str
    key: tuple[int, int]
    nlink: int


def log(msg: str) -> None:
    """Deterministic output: no timestamps, absolute paths or host names."""
    print(f"target-gc: {msg}", flush=True)


def fmt_bytes(n: int) -> str:
    if n >= GIB:
        return f"{n / GIB:.2f} GiB"
    if n >= 1024 ** 2:
        return f"{n / 1024 ** 2:.2f} MiB"
    if n >= 1024:
        return f"{n / 1024:.2f} KiB"
    return f"{n} B"


def rel(path: str, root: str) -> str:
    if path == root:
        return "<root>"
    return os.path.relpath(path, root)


def is_within(path: str, parent: str) -> bool:
    if parent == os.sep:
        return path.startswith(os.sep)
    return path == parent or path.startswith(parent + os.sep)


# --- active Cargo/rustc detection ------------------------------------------


def _parse_env(parts) -> dict[str, str]:
    env: dict[str, str] = {}
    for part in parts:
        if "=" in part:
            key, val = part.split("=", 1)
            env[key] = val
    return env


def _procfs_processes() -> list[ProcessInfo] | None:
    if not os.path.isdir("/proc"):
        return None
    try:
        pids = [int(name) for name in os.listdir("/proc") if name.isdigit()]
    except OSError as exc:
        raise DetectionUncertain(f"cannot list /proc: {exc}") from exc
    procs: list[ProcessInfo] = []
    for pid in pids:
        base = f"/proc/{pid}"
        try:
            with open(f"{base}/cmdline", "rb") as fh:
                raw = fh.read()
        except FileNotFoundError:
            continue  # process exited while scanning
        except OSError as exc:
            raise DetectionUncertain(f"cannot read cmdline of pid {pid}: {exc}") from exc
        argv = [p.decode("utf-8", "surrogateescape") for p in raw.split(b"\0") if p]
        try:
            cwd = os.path.realpath(os.readlink(f"{base}/cwd"))
        except FileNotFoundError:
            continue
        except OSError:
            cwd = None
        try:
            with open(f"{base}/environ", "rb") as fh:
                env = _parse_env(p.decode("utf-8", "surrogateescape") for p in fh.read().split(b"\0") if p)
        except FileNotFoundError:
            continue
        except OSError:
            env = None
        procs.append(ProcessInfo(pid, argv, " ".join(argv), cwd, env))
    return procs


def _run_ps(args: list[str], timeout: int = 10) -> str:
    try:
        res = subprocess.run(["ps"] + args, capture_output=True, text=True, timeout=timeout, check=False)
    except (OSError, subprocess.SubprocessError) as exc:
        raise DetectionUncertain(f"ps failed: {exc}") from exc
    if res.returncode != 0:
        raise DetectionUncertain(f"ps exited {res.returncode}")
    return res.stdout


def _ps_cwd(pid: int) -> str | None:
    try:
        res = subprocess.run(
            ["lsof", "-a", "-p", str(pid), "-d", "cwd", "-F", "n"],
            capture_output=True, text=True, timeout=5, check=False,
        )
        for line in res.stdout.splitlines():
            if line.startswith("n") and len(line) > 1:
                return os.path.realpath(line[1:])
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def _ps_processes() -> list[ProcessInfo] | None:
    try:
        out = _run_ps(["-axww", "-o", "pid=", "-o", "command="])
    except DetectionUncertain:
        return None
    procs: list[ProcessInfo] = []
    for line in out.splitlines():
        line = line.strip()
        if not line:
            continue
        parts = line.split(None, 1)
        if not parts[0].isdigit():
            raise DetectionUncertain("unparseable ps output")
        pid = int(parts[0])
        command = parts[1] if len(parts) > 1 else ""
        try:
            argv = shlex.split(command)
        except ValueError:
            argv = command.split()
        # env=None on ps-based platforms: any Cargo/rustc process that cannot
        # be tied to this project via cwd/argv is treated as uncertain. Only
        # query lsof for Cargo/rustc candidates to keep enumeration fast.
        cwd = _ps_cwd(pid) if _is_cargo_tokens(argv if argv else command.split()) else None
        procs.append(ProcessInfo(pid, argv, command, cwd, None))
    return procs


def list_processes(lister=None) -> list[ProcessInfo]:
    if lister is not None:
        return lister()
    if sys.platform.startswith("linux"):
        procs = _procfs_processes()
        if procs is not None:
            return procs
    procs = _ps_processes()
    if procs is None:
        raise DetectionUncertain("no supported process listing")
    return procs


def _is_cargo_tokens(tokens: list[str]) -> bool:
    for token in tokens[:8]:
        base = os.path.basename(token.strip("\"'"))
        if base in CARGO_BINARIES or base.startswith("cargo-"):
            return True
    return False


def is_cargo_process(proc: ProcessInfo) -> bool:
    return _is_cargo_tokens(proc.argv if proc.argv else proc.command.split())


def _resolve_from(value: str, base: str | None) -> str | None:
    if not value or value.startswith("-"):
        return None
    path = os.path.expanduser(value)
    if not os.path.isabs(path):
        if base is None:
            return None
        path = os.path.join(base, path)
    return os.path.realpath(path)


def classify_build_process(proc: ProcessInfo, repo_root: str, target_abs: str) -> bool | None:
    """True = uses this project, False = unrelated, None = uncertain."""
    if proc.cwd is None:
        return None
    # cwd covers canonical relative-path `cargo build` invocations.
    if is_within(proc.cwd, repo_root) or is_within(proc.cwd, target_abs):
        return True
    if proc.env is None:
        return None
    tokens = proc.argv if proc.argv else proc.command.split()
    for idx, token in enumerate(tokens):
        candidates = [token]
        if "=" in token:
            candidates.append(token.split("=", 1)[1])
        if token in ("--target-dir", "--manifest-path") and idx + 1 < len(tokens):
            candidates.append(tokens[idx + 1])
        for candidate in candidates:
            resolved = _resolve_from(candidate, proc.cwd)
            if resolved and (is_within(resolved, repo_root) or is_within(resolved, target_abs)):
                return True
    for key in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_MANIFEST_DIR"):
        resolved = _resolve_from(proc.env.get(key, ""), proc.cwd)
        if resolved and (is_within(resolved, repo_root) or is_within(resolved, target_abs)):
            return True
    return False


def detect_active_build(repo_root: str, target_abs: str, lister=None) -> tuple[str, str]:
    """Return ('active'|'uncertain'|'clear', short reason)."""
    try:
        procs = list_processes(lister)
    except DetectionUncertain as exc:
        return "uncertain", str(exc)
    uncertain: str | None = None
    for proc in procs:
        if not is_cargo_process(proc):
            continue
        verdict = classify_build_process(proc, repo_root, target_abs)
        if verdict is True:
            return "active", f"cargo/rustc pid {proc.pid}"
        if verdict is None and uncertain is None:
            uncertain = f"cargo/rustc pid {proc.pid} has unknown cwd or env"
    if uncertain is not None:
        return "uncertain", uncertain
    return "clear", "no cargo/rustc for this project"


# --- target root validation and Cargo-owned layout -------------------------


def _custom_profiles(repo_root: str) -> set[str]:
    names: set[str] = set()
    try:
        with open(os.path.join(repo_root, "Cargo.toml"), encoding="utf-8", errors="replace") as fh:
            for line in fh:
                match = PROFILE_HEADER_RE.match(line)
                if match:
                    names.add(match.group(1))
    except OSError:
        pass
    return names


def _has_cargo_subdirs(path: str) -> bool:
    try:
        entries = list(os.scandir(path))
    except OSError:
        return False
    return any(
        e.name in CARGO_PROFILE_SUBDIRS and not e.is_symlink() and e.is_dir(follow_symlinks=False)
        for e in entries
    )


def _owned_children(parent: str, profiles: set[str]) -> list[str]:
    try:
        entries = list(os.scandir(parent))
    except OSError:
        return []
    out: list[str] = []
    for entry in sorted(entries, key=lambda e: e.name):
        if entry.is_symlink() or not entry.is_dir(follow_symlinks=False):
            continue
        if entry.name in KNOWN_CARGO_TOP_LEVEL or entry.name in profiles or _has_cargo_subdirs(entry.path):
            out.append(os.path.realpath(entry.path))
    return out


def discover_cargo_roots(target_abs: str, repo_root: str) -> list[str]:
    """Sorted absolute paths of top-level Cargo-owned profile/output roots."""
    profiles = _custom_profiles(repo_root)
    try:
        top = list(os.scandir(target_abs))
    except OSError as exc:
        raise InvalidTargetRoot("cannot list target dir") from exc
    roots: set[str] = set()
    for entry in sorted(top, key=lambda e: e.name):
        if entry.name.startswith("."):
            continue
        if entry.is_symlink() or not entry.is_dir(follow_symlinks=False):
            continue
        real = os.path.realpath(entry.path)
        if not is_within(real, target_abs):
            continue
        name = entry.name
        if name in KNOWN_CARGO_TOP_LEVEL or name in profiles or _has_cargo_subdirs(real):
            roots.add(real)
        elif TRIPLE_RE.fullmatch(name):
            roots.update(_owned_children(real, profiles))
    return sorted(roots)


def validate_target_root(target_abs: str, repo_root: str) -> list[str]:
    """Reject unsafe roots and return the Cargo-owned roots inside them."""
    home = os.path.realpath(os.path.expanduser("~"))
    if target_abs in (os.sep, home, repo_root) or is_within(repo_root, target_abs):
        raise InvalidTargetRoot("refusing unsafe target root (/, $HOME, repo root or its ancestor)")
    if os.path.exists(os.path.join(target_abs, "Cargo.toml")):
        raise InvalidTargetRoot("target root contains Cargo.toml — refusing")
    tag = os.path.join(target_abs, "CACHEDIR.TAG")
    marker = False
    if os.path.isfile(tag):
        try:
            with open(tag, encoding="utf-8", errors="replace") as fh:
                signature = fh.readline().strip()
            if signature != f"Signature: {CACHEDIR_SIGNATURE}":
                raise InvalidTargetRoot("CACHEDIR.TAG signature does not match Cargo's")
            marker = True
        except OSError as exc:
            raise InvalidTargetRoot("cannot read CACHEDIR.TAG") from exc
    markers = marker or os.path.isfile(os.path.join(target_abs, ".rustc_info.json"))
    roots = discover_cargo_roots(target_abs, repo_root)
    if not roots and not markers:
        raise InvalidTargetRoot("target root has no Cargo markers or Cargo-owned directories")
    return roots


# --- protected paths and file scanning -------------------------------------


def _extra_protect_paths(specs: list[str], target_abs: str, repo_root: str) -> list[str]:
    paths: list[str] = []
    for spec in specs:
        for item in spec.split(os.pathsep):
            if not item:
                continue
            path = os.path.expanduser(item)
            if not os.path.isabs(path):
                path = os.path.join(target_abs, path)
            real = os.path.realpath(path)
            self_gate = os.path.join(repo_root, "target", "debug")
            if not (is_within(real, target_abs) or is_within(real, self_gate)):
                raise InvalidTargetRoot("protect path escapes the target dir")
            paths.append(real)
    return paths


def protected_set(target_abs: str, repo_root: str, extra: list[str]) -> tuple[set[tuple[int, int]], set[str]]:
    """Inodes and paths that must never be evicted (including their hardlinks)."""
    paths = [os.path.join(target_abs, name) for name in DEFAULT_PROTECTED]
    paths.extend(_extra_protect_paths(extra, target_abs, repo_root))
    # The documented self-gate executable lives at <repo>/target/debug/ratchet
    # even when GC is pointed at a custom CARGO_TARGET_DIR.
    paths.append(os.path.join(repo_root, "target", "debug", "ratchet"))
    paths.append(os.path.join(repo_root, "target", "debug", "ratchet.exe"))
    inodes: set[tuple[int, int]] = set()
    protected_paths: set[str] = set()
    for path in paths:
        try:
            st = os.lstat(path)
        except OSError:
            continue
        real = os.path.realpath(path)
        if stat.S_ISREG(st.st_mode):
            inodes.add((st.st_dev, st.st_ino))
            protected_paths.add(real)
        elif stat.S_ISDIR(st.st_mode) and is_within(real, target_abs):
            protected_paths.add(real)
            stack = [real]
            while stack:
                cur = stack.pop()
                try:
                    entries = list(os.scandir(cur))
                except OSError:
                    continue
                for entry in entries:
                    if entry.is_symlink():
                        continue
                    try:
                        est = entry.stat(follow_symlinks=False)
                    except OSError:
                        continue
                    if stat.S_ISDIR(est.st_mode):
                        stack.append(os.path.realpath(entry.path))
                    elif stat.S_ISREG(est.st_mode):
                        inodes.add((est.st_dev, est.st_ino))
                        protected_paths.add(os.path.realpath(entry.path))
    return inodes, protected_paths


def scan_files(roots: list[str], target_abs: str) -> list[FileEntry]:
    """Regular files under Cargo-owned roots; symlinks and traversal are skipped."""
    entries: list[FileEntry] = []
    for root in roots:
        stack = [root]
        while stack:
            cur = stack.pop()
            try:
                children = list(os.scandir(cur))
            except OSError:
                continue
            for entry in children:
                if entry.is_symlink():
                    continue
                try:
                    st = entry.stat(follow_symlinks=False)
                except OSError:
                    continue
                if stat.S_ISDIR(st.st_mode):
                    real = os.path.realpath(entry.path)
                    if is_within(real, target_abs):
                        stack.append(real)
                elif stat.S_ISREG(st.st_mode):
                    real = os.path.realpath(entry.path)
                    if not is_within(real, target_abs):
                        continue
                    entries.append(FileEntry(
                        st.st_mtime, st.st_ctime, st.st_size, entry.path,
                        (st.st_dev, st.st_ino), st.st_nlink,
                    ))
    return entries


def unique_total(entries: list[FileEntry]) -> int:
    seen: set[tuple[int, int]] = set()
    total = 0
    for entry in entries:
        if entry.key in seen:
            continue
        seen.add(entry.key)
        total += entry.size
    return total


def prune_empty_dirs(roots: list[str], target_abs: str) -> None:
    """Remove empty directories only inside Cargo-owned roots, bottom-up."""
    for root in roots:
        stack = [root]
        dirs: list[str] = []
        while stack:
            cur = stack.pop()
            dirs.append(cur)
            try:
                children = list(os.scandir(cur))
            except OSError:
                continue
            for entry in children:
                if entry.is_symlink():
                    continue
                real = os.path.realpath(entry.path)
                if entry.is_dir(follow_symlinks=False) and is_within(real, target_abs):
                    stack.append(real)
        for path in reversed(dirs):
            if path == root or path == target_abs:
                continue
            try:
                os.rmdir(path)  # only succeeds when empty
            except OSError:
                pass


# --- locking ----------------------------------------------------------------


def _pid_is_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def _reclaim_stale_lock(lock_path: str) -> bool:
    try:
        st = os.stat(lock_path)
        with open(lock_path, encoding="utf-8", errors="replace") as fh:
            pid = int(fh.read().strip())
    except (OSError, ValueError):
        pid = 0
    if pid > 0 and _pid_is_alive(pid):
        return False  # a live PID may be a concurrent gc: never break the lock
    try:
        if os.stat(lock_path).st_ino != st.st_ino:
            return False
        os.unlink(lock_path)
        return True
    except OSError:
        return False


def acquire_lock(target_abs: str) -> str | None:
    lock_path = os.path.join(target_abs, ".target-gc.lock")
    for attempt in (0, 1):
        try:
            fd = os.open(lock_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        except FileExistsError:
            if attempt == 0 and _reclaim_stale_lock(lock_path):
                continue
            return None
        try:
            os.write(fd, f"{os.getpid()}\n".encode())
        finally:
            os.close(fd)
        return lock_path
    return None


def release_lock(lock_path: str) -> None:
    try:
        os.unlink(lock_path)
    except OSError:
        pass


# --- eviction ---------------------------------------------------------------


def evict(
    entries: list[FileEntry], total: int, target_abs: str, max_bytes: int,
    min_age_s: float, now: float, protected_inodes: set[tuple[int, int]],
    protected_paths: set[str], dry_run: bool,
) -> tuple[int, int, int, int]:
    """Remove oldest eligible files; return (freed_bytes, removed_paths, remaining, skipped_external)."""
    links_per_key = Counter(entry.key for entry in entries)
    external = {entry.key for entry in entries if entry.nlink > links_per_key[entry.key]}
    groups: dict[tuple[int, int], list[FileEntry]] = {}
    for entry in entries:
        if entry.key in protected_inodes or entry.path in protected_paths or entry.key in external:
            continue
        groups.setdefault(entry.key, []).append(entry)

    def group_age(paths: list[FileEntry]) -> float:
        return min(min(e.mtime, e.ctime) for e in paths)

    ordered = sorted(groups.items(), key=lambda item: (group_age(item[1]), [e.path for e in item[1]]))
    freed = 0
    removed = 0
    for key, paths in ordered:
        if total <= max_bytes:
            break
        age = group_age(paths)
        if age > now or now - age < min_age_s:
            continue
        size = paths[0].size
        group_removed = 0
        for entry in sorted(paths, key=lambda e: e.path):
            if not dry_run:
                try:
                    st = os.lstat(entry.path)
                    expected_links = links_per_key[key] - group_removed
                    if (not stat.S_ISREG(st.st_mode) or (st.st_dev, st.st_ino) != key
                            or st.st_nlink != expected_links):
                        log(f"WARN: skipping changed path: {rel(entry.path, target_abs)}")
                        continue
                    os.unlink(entry.path)
                except OSError as exc:
                    log(f"WARN: cannot remove {rel(entry.path, target_abs)}: {exc}")
                    continue
            removed += 1
            group_removed += 1
        if group_removed == len(paths):
            # Every link inside target/ is gone and no external link existed:
            # the unique inode's bytes are genuinely reclaimed.
            total -= size
            freed += size
    return freed, removed, total, len(external)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--max-gb", type=float,
                    default=float(os.environ.get("TARGET_GC_MAX_GB", "5")),
                    help="threshold in GiB (default: $TARGET_GC_MAX_GB or 5)")
    ap.add_argument("--min-age-days", type=float, default=1.0,
                    help="never evict files touched more recently (default 1)")
    ap.add_argument("--target-dir", default=None,
                    help="default: $CARGO_TARGET_DIR or <repo>/target")
    ap.add_argument("--protect", action="append", default=[], metavar="REL_PATH",
                    help="additional file or directory under target/ to protect (repeatable)")
    ap.add_argument("--dry-run", action="store_true",
                    help="report only; create no lock and change nothing")
    args = ap.parse_args(argv)

    if not math.isfinite(args.max_gb) or args.max_gb <= 0:
        log("REFUSED: --max-gb must be a positive finite number")
        return EXIT_INVALID
    if not math.isfinite(args.min_age_days) or args.min_age_days <= 0:
        log("REFUSED: --min-age-days must be a positive finite number")
        return EXIT_INVALID

    script_dir = os.path.dirname(os.path.realpath(__file__))
    repo_root = os.path.dirname(script_dir)
    target = args.target_dir or os.environ.get("CARGO_TARGET_DIR") or os.path.join(repo_root, "target")
    target_abs = os.path.realpath(target)
    max_bytes = int(args.max_gb * GIB)
    min_age_s = args.min_age_days * 86400

    if not os.path.isdir(target_abs):
        log("no target dir — nothing to do")
        return EXIT_OK

    protect = list(args.protect)
    env_protect = os.environ.get("TARGET_GC_PROTECT", "")
    if env_protect:
        protect.extend(env_protect.split(os.pathsep))
    try:
        roots = validate_target_root(target_abs, repo_root)
        protected_inodes, protected_paths = protected_set(target_abs, repo_root, protect)
    except InvalidTargetRoot as exc:
        log(f"REFUSED: {exc}")
        return EXIT_INVALID

    lock_path = None if args.dry_run else acquire_lock(target_abs)
    if args.dry_run is False and lock_path is None:
        log("another target-gc run holds the lock — skipping")
        return EXIT_OK
    try:
        entries = scan_files(roots, target_abs)
        total = unique_total(entries)
        log(f"target {fmt_bytes(total)} (limit {args.max_gb:g} GiB, {len(entries)} files, "
            f"dry_run={args.dry_run})")
        if total <= max_bytes:
            log("below threshold — nothing to do")
            return EXIT_OK

        state, reason = detect_active_build(repo_root, target_abs)
        if state != "clear":
            log(f"REFUSED: active or uncertain Cargo/rustc detection ({state}: {reason}) — "
                "no files deleted")
            return EXIT_REFUSED

        freed, removed, remaining, skipped_external = evict(
            entries, total, target_abs, max_bytes, min_age_s, time.time(),
            protected_inodes, protected_paths, args.dry_run,
        )
        if not args.dry_run:
            prune_empty_dirs(roots, target_abs)
        verb = "would free" if args.dry_run else "freed"
        log(f"{verb} {fmt_bytes(freed)} ({removed} paths, {skipped_external} external-hardlink "
            f"skips); remaining ~{fmt_bytes(remaining)}")
        if remaining > max_bytes:
            log("note: still above threshold — remaining files are too young, protected "
                "or externally hardlinked; rerun later")
        return EXIT_OK
    finally:
        if lock_path is not None:
            release_lock(lock_path)


if __name__ == "__main__":
    sys.exit(main())
