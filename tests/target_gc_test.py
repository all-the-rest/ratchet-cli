#!/usr/bin/env python3
"""Regression tests for scripts/target-gc.py (stdlib only, no Cargo invocation).

Run: python3 -m unittest discover -s tests -p 'target_gc_test.py' -v
"""

from __future__ import annotations

import importlib.util
import io
import os
import sys
import tempfile
import time
import unittest
from contextlib import redirect_stdout
from unittest import mock

SCRIPT = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts", "target-gc.py")
SPEC = importlib.util.spec_from_file_location("target_gc", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
gc = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = gc  # dataclasses look up sys.modules[cls.__module__]
SPEC.loader.exec_module(gc)

# Size unit for fixtures: 1 MiB files, with a 1-byte threshold so any file
# exceeds it and every eviction reaches the threshold when all are old.
UNIT = 1024 * 1024
LIMIT_GB = 1 / gc.GIB
NOW_PLUS_TWO_DAYS = time.time() + 2 * 86400


def write_file(path: str, size: int, age_days: float = 10) -> str:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as fh:
        fh.write(b"x" * size)
    old = time.time() - age_days * 86400
    os.utime(path, (old, old))
    return path


def fixture():
    tmp = tempfile.TemporaryDirectory()
    root = os.path.realpath(tmp.name)
    target = os.path.join(root, "target")
    os.makedirs(os.path.join(target, "debug", "deps"))
    with open(os.path.join(target, "CACHEDIR.TAG"), "w", encoding="utf-8") as fh:
        fh.write(f"Signature: {gc.CACHEDIR_SIGNATURE}\n")
    return tmp, root, target


def run_gc(target: str, *args, env=None):
    argv = ["--target-dir", target, "--max-gb", str(LIMIT_GB)] + list(args)
    with (
        mock.patch.object(gc.time, "time", return_value=NOW_PLUS_TWO_DAYS),
        mock.patch.object(gc, "detect_active_build", return_value=("clear", "test")),
        redirect_stdout(io.StringIO()) as out,
        mock.patch.dict(os.environ, env or {}, clear=True),
    ):
        status = gc.main(argv)
    return status, out.getvalue()


class DetectionTests(unittest.TestCase):
    def setUp(self):
        self.tmp, self.root, self.target = fixture()
        self.addCleanup(self.tmp.cleanup)

    def test_relative_invocation_from_repo_root_is_active(self):
        # Canonical `cargo build` run from the repo root has no path in argv.
        proc = gc.ProcessInfo(1234, ["cargo", "build", "--locked"], "cargo build --locked", self.root, {})
        self.assertTrue(gc.is_cargo_process(proc))
        self.assertIs(gc.classify_build_process(proc, self.root, self.target), True)
        state, _ = gc.detect_active_build(self.root, self.target, lister=lambda: [proc])
        self.assertEqual(state, "active")

    def test_relative_invocation_with_target_dir_env_is_active(self):
        proc = gc.ProcessInfo(
            1234, ["rustc", "--crate-name", "ratchet"], "rustc --crate-name ratchet",
            "/somewhere/else", {"CARGO_TARGET_DIR": self.target},
        )
        self.assertIs(gc.classify_build_process(proc, self.root, self.target), True)

    def test_manifest_path_from_other_cwd_is_active(self):
        outside = os.path.dirname(self.root)
        # Absolute manifest path inside the project, cwd elsewhere.
        absolute = gc.ProcessInfo(
            1234, ["cargo", "build", "--manifest-path", os.path.join(self.root, "Cargo.toml")],
            "cargo build --manifest-path <abs>", outside, {},
        )
        self.assertIs(gc.classify_build_process(absolute, self.root, self.target), True)
        # Relative manifest path resolved against cwd into the project.
        relative = gc.ProcessInfo(
            1234, ["cargo", "build", "--manifest-path", os.path.join(os.path.basename(self.root), "Cargo.toml")],
            "cargo build --manifest-path <rel>", outside, {},
        )
        self.assertIs(gc.classify_build_process(relative, self.root, self.target), True)

    def test_unknown_cwd_or_env_is_uncertain(self):
        no_cwd = gc.ProcessInfo(1234, ["cargo", "test"], "cargo test", None, {})
        no_env = gc.ProcessInfo(1234, ["cargo", "test"], "cargo test", "/somewhere/else", None)
        for proc in (no_cwd, no_env):
            self.assertIsNone(gc.classify_build_process(proc, self.root, self.target))

    def test_listing_failure_fails_closed(self):
        def broken():
            raise gc.DetectionUncertain("ps failed")

        state, _ = gc.detect_active_build(self.root, self.target, lister=broken)
        self.assertEqual(state, "uncertain")

    def test_refusal_keeps_files_on_active_or_uncertain_build(self):
        victim = write_file(os.path.join(self.target, "debug", "deps", "old.rlib"), UNIT)
        for state in ("active", "uncertain"):
            with (
                mock.patch.object(gc.time, "time", return_value=NOW_PLUS_TWO_DAYS),
                mock.patch.object(gc, "detect_active_build", return_value=(state, "test")),
                redirect_stdout(io.StringIO()),
            ):
                status = gc.main(["--target-dir", self.target, "--max-gb", str(LIMIT_GB)])
            self.assertEqual(status, gc.EXIT_REFUSED)
            self.assertTrue(os.path.exists(victim))


class TargetRootTests(unittest.TestCase):
    def setUp(self):
        self.tmp, self.root, self.target = fixture()
        self.addCleanup(self.tmp.cleanup)

    def test_rejects_unsafe_roots(self):
        unsafe = [
            os.sep,
            os.path.realpath(os.path.expanduser("~")),
            self.root,  # contains Cargo.toml
            os.path.dirname(self.root),  # ancestor of repo-like root
            os.path.join(self.root, "foreign"),  # no Cargo markers
        ]
        os.makedirs(os.path.join(self.root, "foreign"))
        for path in unsafe:
            with self.subTest(path=path):
                with self.assertRaises(gc.InvalidTargetRoot):
                    gc.validate_target_root(path, self.root)

    def test_rejects_bad_cachedir_tag(self):
        tag = os.path.join(self.target, "CACHEDIR.TAG")
        with open(tag, "w", encoding="utf-8") as fh:
            fh.write("Signature: not-cargo\n")
        with self.assertRaises(gc.InvalidTargetRoot):
            gc.validate_target_root(self.target, self.root)

    def test_custom_profile_dir_is_cargo_owned(self):
        with open(os.path.join(self.root, "Cargo.toml"), "w", encoding="utf-8") as fh:
            fh.write('[profile.dev-fulldebug]\ninherits = "dev"\n')
        os.makedirs(os.path.join(self.target, "dev-fulldebug"))
        roots = gc.validate_target_root(self.target, self.root)
        self.assertIn(os.path.join(self.target, "dev-fulldebug"), roots)

    def test_dry_run_creates_no_lock_and_deletes_nothing(self):
        victim = write_file(os.path.join(self.target, "debug", "deps", "old.rlib"), UNIT)
        status, out = run_gc(self.target, "--dry-run")
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(victim))
        self.assertFalse(os.path.exists(os.path.join(self.target, ".target-gc.lock")))
        self.assertIn("would free", out)
        self.assertNotIn(self.target, out)


class EvictionTests(unittest.TestCase):
    def setUp(self):
        self.tmp, self.root, self.target = fixture()
        self.addCleanup(self.tmp.cleanup)

    def test_hardlinks_inside_target_count_once(self):
        a = write_file(os.path.join(self.target, "debug", "deps", "a.rlib"), UNIT)
        b = os.path.join(self.target, "debug", "incremental", "b.rlib")
        os.makedirs(os.path.dirname(b))
        os.link(a, b)
        status, out = run_gc(self.target)
        self.assertEqual(status, gc.EXIT_OK)
        self.assertFalse(os.path.exists(a))
        self.assertFalse(os.path.exists(b))
        self.assertIn("freed 1.00 MiB", out)

    def test_external_hardlink_is_skipped(self):
        outside = write_file(os.path.join(self.root, "external.bin"), UNIT)
        inside = os.path.join(self.target, "debug", "deps", "linked.bin")
        os.link(outside, inside)
        status, out = run_gc(self.target)
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(inside))
        self.assertTrue(os.path.exists(outside))
        self.assertIn("1 external-hardlink skips", out)
        self.assertIn("freed 0 B", out)

    def test_self_gate_executable_and_its_hardlinks_are_protected(self):
        exe = write_file(os.path.join(self.target, "debug", "ratchet"), UNIT)
        link = os.path.join(self.target, "debug", "deps", "ratchet-abc123")
        os.link(exe, link)
        victim = write_file(os.path.join(self.target, "debug", "deps", "stale.rlib"), UNIT)
        status, _ = run_gc(self.target)
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(exe))
        self.assertTrue(os.path.exists(link))
        self.assertFalse(os.path.exists(victim))

    def test_age_guard_keeps_recent_and_future_files(self):
        recent = write_file(os.path.join(self.target, "debug", "deps", "recent.rlib"), UNIT, age_days=0)
        with (
            mock.patch.object(gc.time, "time", return_value=time.time()),
            mock.patch.object(gc, "detect_active_build", return_value=("clear", "test")),
            redirect_stdout(io.StringIO()) as out,
        ):
            status = gc.main(["--target-dir", self.target, "--max-gb", str(LIMIT_GB), "--min-age-days", "1"])
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(recent))
        self.assertIn("freed 0 B", out.getvalue())
        future = write_file(os.path.join(self.target, "debug", "deps", "future.rlib"), UNIT, age_days=-10)
        status, out = run_gc(self.target, "--min-age-days", "1")
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(future))
        self.assertIn("still above threshold", out)

    def test_symlinks_and_foreign_dirs_are_untouched(self):
        outside = write_file(os.path.join(self.root, "outside.bin"), UNIT)
        os.symlink(outside, os.path.join(self.target, "debug", "deps", "symlink.bin"))
        sym_dir = os.path.join(self.root, "outside-dir")
        os.makedirs(sym_dir)
        write_file(os.path.join(sym_dir, "nested.bin"), UNIT)
        os.symlink(sym_dir, os.path.join(self.target, "debug", "link-to-dir"))
        foreign = write_file(os.path.join(self.target, "notes", "keep.bin"), UNIT)
        victim = write_file(os.path.join(self.target, "debug", "deps", "stale.rlib"), UNIT)
        status, _ = run_gc(self.target)
        self.assertEqual(status, gc.EXIT_OK)
        self.assertFalse(os.path.exists(victim))
        for path in (outside, os.path.join(sym_dir, "nested.bin"), foreign):
            self.assertTrue(os.path.exists(path))
        self.assertTrue(os.path.islink(os.path.join(self.target, "debug", "deps", "symlink.bin")))
        self.assertTrue(os.path.islink(os.path.join(self.target, "debug", "link-to-dir")))
        self.assertTrue(os.path.isdir(os.path.join(self.target, "notes")))

    def test_prune_empty_dirs_is_restricted_to_cargo_roots(self):
        write_file(os.path.join(self.target, "debug", "deps", "stale.rlib"), UNIT)
        os.makedirs(os.path.join(self.target, "debug", "empty", "nested"))
        status, _ = run_gc(self.target)
        self.assertEqual(status, gc.EXIT_OK)
        self.assertFalse(os.path.isdir(os.path.join(self.target, "debug", "empty")))
        self.assertTrue(os.path.isdir(os.path.join(self.target, "debug")))

    def test_protect_option_and_env(self):
        keep = write_file(os.path.join(self.target, "debug", "deps", "keep.bin"), UNIT)
        victim = write_file(os.path.join(self.target, "debug", "deps", "stale.rlib"), UNIT)
        status, _ = run_gc(self.target, "--protect", "debug/deps/keep.bin")
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(keep))
        self.assertFalse(os.path.exists(victim))
        write_file(os.path.join(self.target, "debug", "deps", "stale.rlib"), UNIT)
        status, _ = run_gc(self.target, env={"TARGET_GC_PROTECT": "debug/deps/keep.bin"})
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(keep))
        self.assertFalse(os.path.exists(os.path.join(self.target, "debug", "deps", "stale.rlib")))
        status, _ = run_gc(self.target, "--protect", "../outside.bin")
        self.assertEqual(status, gc.EXIT_INVALID)

    def test_stale_lock_reclaimed_and_live_lock_respected(self):
        victim = write_file(os.path.join(self.target, "debug", "deps", "stale.rlib"), UNIT)
        lock = os.path.join(self.target, ".target-gc.lock")
        with open(lock, "w", encoding="utf-8") as fh:
            fh.write("99999999\n")
        status, _ = run_gc(self.target)
        self.assertEqual(status, gc.EXIT_OK)
        self.assertFalse(os.path.exists(victim))
        self.assertFalse(os.path.exists(lock))
        write_file(os.path.join(self.target, "debug", "deps", "stale.rlib"), UNIT)
        with open(lock, "w", encoding="utf-8") as fh:
            fh.write(f"{os.getpid()}\n")
        status, _ = run_gc(self.target)
        self.assertEqual(status, gc.EXIT_OK)
        self.assertTrue(os.path.exists(os.path.join(self.target, "debug", "deps", "stale.rlib")))

    def test_invalid_threshold_rejected(self):
        status, _ = run_gc(self.target, "--max-gb", "0")
        self.assertEqual(status, gc.EXIT_INVALID)
        status, _ = run_gc(self.target, "--min-age-days", "-1")
        self.assertEqual(status, gc.EXIT_INVALID)


if __name__ == "__main__":
    unittest.main()
