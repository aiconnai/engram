"""Offline tests for interleaved search benchmark blocks. No Rust build required."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

_SCRIPT = Path(__file__).resolve().with_name("bench-interleaved.py")
_SPEC = importlib.util.spec_from_file_location("bench_interleaved", _SCRIPT)
assert _SPEC is not None and _SPEC.loader is not None
interleaved = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(interleaved)


FAKE = r"""
import os, signal, sys, time
from pathlib import Path
assert os.environ["ENGRAM_SEARCH_BENCH_BLOCKS"] == "1"
assert os.environ["ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS"] == "64"
assert "ENGRAM_SEARCH_BENCH_SCALE" not in os.environ
path = Path(sys.argv[0])
state = path.with_suffix(".started")
with state.open("a") as log:
    log.write(f"{os.getpid()}\n")
instance = len(state.read_text().splitlines()) - 1
control = path.name == "b" and instance == 1
if MODE == "bad":
    print("debug", flush=True)
print("ready", flush=True)
for line in sys.stdin:
    if MODE == "exit":
        sys.exit(1)
    if MODE == "partial":
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        print("123", end="", flush=True)
        time.sleep(30)
    ns = 132000000 if path.name == "a" else 110000000
    if control and line.strip() == CASE:
        ns = CONTROL_NS
    print(ns, flush=True)
    if MODE == "extra":
        print("debug", flush=True)
if MODE == "eof":
    sys.exit(3)
"""


class InterleavedTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.a = self.root / "a"
        self.b = self.root / "b"
        self.write(self.a)
        self.write(self.b)

    def write(self, path, mode="", case="", control_ns=110000000):
        path.write_text(f"#!{sys.executable}\n# {path.name}\n"
                        f"MODE={mode!r}\nCASE={case!r}\nCONTROL_NS={control_ns}\n" + FAKE)
        path.chmod(0o700)

    def execute(self, *extra):
        self.stderr = io.StringIO()
        args = ["--bin-a", self.a, "--bin-b", self.b, "--pairs", "2", "--sessions", "2",
                "--blocks-per-pair", "3", "--output-dir", self.root / "out", *extra]
        with mock.patch.dict(os.environ, ENGRAM_SEARCH_BENCH_SCALE="large"), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(self.stderr):
            return interleaved.main(list(map(str, args)))

    def load(self, name):
        return json.loads((self.root / "out" / f"{name}.json").read_text())

    def test_rotation_independent_sessions_and_units(self):
        self.assertEqual(self.execute("--sha256-a", interleaved.sha256_file(self.a)), 0)
        raw, summary = self.load("raw"), self.load("summary")
        self.assertTrue(raw["completed"])
        self.assertEqual(raw["binaries"]["b"], raw["binaries"]["control"])
        self.assertEqual(len(raw["sessions"]), 2)
        self.assertEqual(len(self.b.with_suffix(".started").read_text().splitlines()), 4)
        self.assertEqual(len(raw["blocks"]), 2 * 3 * 2 * 3)
        self.assertEqual([r["case"] for r in raw["blocks"][::6]][:3], list(interleaved.CASES))
        self.assertEqual([r["comparison"] for r in raw["blocks"][::6]][:4], ["aa", "aa", "ab", "ab"])
        for i, row in enumerate(raw["blocks"]):
            order = list(interleaved.COMPARISONS[row["comparison"]])
            self.assertEqual(row["order"], order if (i // 6) % 2 == 0 else order[::-1])
        self.assertEqual(summary["control_status"], "passed")
        for case in interleaved.CASES:
            report = summary["results"]["ab"][case]
            self.assertEqual(report["a_ms"], 12)
            self.assertEqual(report["b_ms"], 10)
            self.assertEqual(report["paired_ms"], -2)
            self.assertAlmostEqual(report["paired_pct"], -100 / 6)
            self.assertEqual(report["faster_pairs"], 2)
            self.assertEqual(report["by_order"]["A_first"], report["by_order"]["B_first"])

    def test_median_of_paired_changes(self):
        values = interleaved.stats([(10, 12), (20, 10), (40, 36)])
        self.assertAlmostEqual(values["paired_pct"], -10)
        self.assertEqual(values["max_pair_spread_pct"], 100)
        self.assertEqual(values["faster_pairs"], 2)

    def test_one_unstable_pair_per_case_fails_and_preserves_both_reports(self):
        for case in interleaved.CASES:
            with self.subTest(case=case):
                self.write(self.b, case=case, control_ns=121000001)
                self.assertEqual(self.execute(), 1)
                self.assertTrue(self.load("raw")["completed"])
                summary = self.load("summary")
                self.assertEqual(summary["failed_cases"], [case])
                self.assertTrue(summary["control_failed"])
                pairs = summary["results"]["aa"][case]["pairs"]
                self.assertGreater(pairs[0]["max_pair_spread_pct"], 10)
                self.assertEqual(pairs[1]["max_pair_spread_pct"], 0)
                self.b.with_suffix(".started").unlink()
                (self.root / "out").rename(self.root / case)

    def test_exact_boundary_passes(self):
        self.write(self.b, case="semantic", control_ns=121000000)
        self.assertEqual(self.execute(), 0)
        self.assertFalse(self.load("summary")["control_failed"])

    def assert_all_started_exited(self):
        for path in (self.a, self.b):
            log = path.with_suffix(".started")
            for pid in log.read_text().splitlines():
                with self.assertRaises(ProcessLookupError):
                    os.kill(int(pid), 0)
            log.unlink()

    def test_protocol_errors_timeout_and_cleanup(self):
        for mode in ("bad", "exit", "partial", "extra", "eof", "zero"):
            with self.subTest(mode=mode):
                self.write(self.b, mode=mode, case="keyword", control_ns=0 if mode == "zero" else 1)
                self.assertEqual(self.execute("--query-timeout", "0.5"), 2)
                raw, summary = self.load("raw"), self.load("summary")
                self.assertFalse(raw["completed"])
                self.assertEqual(summary["control_status"], "incomplete")
                self.assertEqual(raw["error"], summary["error"])
                self.assertNotIn("Operation not permitted", raw["error"])
                pids = raw["sessions"][0]["pids"]
                if mode == "bad":
                    # The two lines may arrive separately or in the same read.
                    self.assertIn(raw["error"], ("0-b: bad handshake", "expected exactly one response per request"))
                elif mode == "extra":
                    self.assertRegex(raw["error"], r"^(expected exactly one response per request|invalid \w+ timing: b'debug')$")
                elif mode == "zero":
                    self.assertEqual(raw["error"], "invalid keyword timing: b'0'")
                elif mode == "exit":
                    self.assertEqual(raw["error"], f"missing or oversized reply from worker {pids['b']}")
                elif mode == "partial":
                    self.assertEqual(raw["error"], f"worker {pids['b']} did not reply")
                elif mode == "eof":
                    self.assertEqual(raw["error"], "0-control: abnormal shutdown or unexpected output")
                self.assert_all_started_exited()
                (self.root / "out").rename(self.root / mode)

    def test_killpg_permission_error_preserves_error_and_cleans_up(self):
        # Exercise Darwin's EPERM path on Linux too, including the live siblings.
        self.write(self.b, mode="exit")
        with mock.patch.object(interleaved.os, "killpg", side_effect=PermissionError):
            self.assertEqual(self.execute("--query-timeout", "2"), 2)
        raw, summary = self.load("raw"), self.load("summary")
        pid = raw["sessions"][0]["pids"]["b"]
        self.assertEqual(raw["error"], f"missing or oversized reply from worker {pid}")
        self.assertEqual(summary["error"], raw["error"])
        self.assertFalse(summary["completed"])
        self.assert_all_started_exited()

    def test_group_signal_error_still_stops_unresponsive_worker(self):
        self.write(self.b, mode="partial")
        with mock.patch.object(interleaved.os, "killpg", side_effect=OSError("signal failed")):
            self.assertEqual(self.execute("--query-timeout", "0.5"), 2)
        self.assertIn("group cleanup failed: signal failed", self.stderr.getvalue())
        raw = self.load("raw")
        pid = raw["sessions"][0]["pids"]["b"]
        self.assertEqual(self.load("summary")["error"], f"worker {pid} did not reply")
        self.assert_all_started_exited()

    def test_worker_signal_lifetime(self):
        proc = mock.Mock()
        with mock.patch.object(interleaved.os, "killpg", side_effect=PermissionError) as killpg:
            proc.returncode = 1
            interleaved.stop_worker(proc)
            killpg.assert_not_called()
            proc.returncode = None
            proc.poll.return_value = 1
            interleaved.stop_worker(proc)
            proc.kill.assert_not_called()
            proc.poll.return_value = None
            interleaved.stop_worker(proc)
            proc.kill.assert_called_once_with()
            self.assertEqual(proc.wait.call_count, 2)

            # The child can disappear between the fallback poll and kill.
            proc.kill.side_effect = PermissionError
            proc.poll.side_effect = [None, 1]
            interleaved.stop_worker(proc)
            proc.poll.side_effect = [None, None]
            with self.assertRaises(PermissionError):
                interleaved.stop_worker(proc)

    def test_preflight_validation(self):
        for args in [("--pairs", "3"), ("--sessions", "0"), ("--sessions", "3"),
                     ("--blocks-per-pair", "1"), ("--query-timeout", "nan"),
                     ("--ready-timeout", "0"), ("--query-timeout", "inf"),
                     ("--shutdown-timeout", "-1"),
                     ("--bin-b", self.a), ("--sha256-b", "bad"),
                     ("--output-dir", self.root), ("--output-dir", interleaved.ROOT / "results")]:
            with self.subTest(args=args):
                self.assertEqual(self.execute(*args), 2)
        self.assertFalse((self.root / "out").exists())
        self.assertFalse(self.a.with_suffix(".started").exists())
        self.assertFalse(self.b.with_suffix(".started").exists())

    def test_cli_excessive_timeouts_fail_preflight(self):
        out = self.root / "out"
        for flag in ("--ready-timeout", "--query-timeout", "--shutdown-timeout"):
            for value in ("2147484", "3000000", "1e10"):
                with self.subTest(flag=flag, value=value):
                    result = subprocess.run(
                        [sys.executable, _SCRIPT, "--bin-a", self.a, "--bin-b", self.b,
                         "--pairs", "2", "--blocks-per-pair", "3", "--output-dir", out, flag, value],
                        capture_output=True, text=True, timeout=15,
                    )
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn(flag, result.stderr)
                    self.assertNotIn("Traceback", result.stderr)
                    self.assertFalse(out.exists())
        self.assertFalse(self.a.with_suffix(".started").exists())
        self.assertFalse(self.b.with_suffix(".started").exists())

    def test_runtime_timeout_overflow_preserves_error_and_cleans_up(self):
        real_select = interleaved.selectors.DefaultSelector.select
        real_wait = subprocess.Popen.wait

        def overflow_select(selector, timeout=None):
            # Let all workers finish the handshake before forcing a query error.
            if timeout is not None and timeout <= 5:
                raise OverflowError("timeout is too large")
            return real_select(selector, timeout)

        def overflow_wait(proc, timeout=None):
            if timeout is not None:
                raise OverflowError("timeout is too large")
            return real_wait(proc)

        for name, patcher in (
            ("select", mock.patch.object(interleaved.selectors.DefaultSelector, "select",
                                         new=overflow_select)),
            ("wait", mock.patch.object(subprocess.Popen, "wait", new=overflow_wait)),
        ):
            with self.subTest(point=name):
                with patcher:
                    self.assertEqual(self.execute("--query-timeout", "5"), 2)
                self.assertIn("interleaved benchmark failed: timeout is too large", self.stderr.getvalue())
                raw, summary = self.load("raw"), self.load("summary")
                self.assertFalse(raw["completed"])
                self.assertFalse(summary["completed"])
                self.assertEqual(summary["control_status"], "incomplete")
                self.assertIsNone(summary["control_failed"])
                self.assertEqual(raw["error"], "timeout is too large")
                self.assertEqual(summary["error"], "timeout is too large")
                self.assert_all_started_exited()
                (self.root / "out").rename(self.root / name)

    def test_no_proc_counters(self):
        with mock.patch.object(Path, "read_text", side_effect=OSError):
            self.assertIsNone(interleaved.snapshot()["cpu_ticks"])


if __name__ == "__main__":
    unittest.main()
