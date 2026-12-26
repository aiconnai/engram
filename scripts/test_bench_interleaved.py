"""Offline tests for interleaved search benchmark blocks. No Rust build required."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

_SPEC = importlib.util.spec_from_file_location(
    "bench_interleaved", Path(__file__).with_name("bench-interleaved.py")
)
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
        args = ["--bin-a", self.a, "--bin-b", self.b, "--pairs", "2", "--sessions", "2",
                "--blocks-per-pair", "3", "--output-dir", self.root / "out", *extra]
        with mock.patch.dict(os.environ, ENGRAM_SEARCH_BENCH_SCALE="large"), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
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

    def test_protocol_errors_timeout_and_cleanup(self):
        for mode in ("bad", "exit", "partial", "extra", "eof", "zero"):
            with self.subTest(mode=mode):
                self.write(self.b, mode=mode, case="keyword", control_ns=0 if mode == "zero" else 1)
                self.assertEqual(self.execute("--query-timeout", "0.5"), 2)
                self.assertFalse(self.load("raw")["completed"])
                self.assertEqual(self.load("summary")["control_status"], "incomplete")
                for path in (self.a, self.b):
                    log = path.with_suffix(".started")
                    for pid in log.read_text().splitlines():
                        with self.assertRaises(ProcessLookupError):
                            os.kill(int(pid), 0)
                    log.unlink()
                (self.root / "out").rename(self.root / mode)

    def test_preflight_validation(self):
        for args in [("--pairs", "3"), ("--sessions", "0"), ("--sessions", "3"),
                     ("--blocks-per-pair", "1"), ("--query-timeout", "nan"),
                     ("--bin-b", self.a), ("--sha256-b", "bad"),
                     ("--output-dir", self.root), ("--output-dir", interleaved.ROOT / "results")]:
            with self.subTest(args=args):
                self.assertEqual(self.execute(*args), 2)
        self.assertFalse(self.a.with_suffix(".started").exists())

    def test_no_proc_counters(self):
        with mock.patch.object(Path, "read_text", side_effect=OSError):
            self.assertIsNone(interleaved.snapshot()["cpu_ticks"])


if __name__ == "__main__":
    unittest.main()
