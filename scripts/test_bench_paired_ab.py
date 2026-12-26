"""Offline tests for paired search diagnostics. No Rust build is required."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location("paired", Path(__file__).with_name("bench-paired-ab.py"))
paired = importlib.util.module_from_spec(spec)
spec.loader.exec_module(paired)

FAKE = r'''
import json, os, sys
from pathlib import Path
assert "--bench" in sys.argv and "--noplot" in sys.argv
assert os.environ["ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS"] == "64"
assert "ENGRAM_SEARCH_BENCH_SCALE" not in os.environ
for name in ("hybrid_memories", "semantic_only_memories"):
    key = "search_scale/" + name + "/10000"
    path = Path(os.environ["CRITERION_HOME"]) / key / "new"
    path.mkdir(parents=True)
    ms = 9 if Path.cwd().name.endswith("a") else TIME_B
    ns = ms * 1e6
    interval = dict(lower_bound=ns - 1e5, upper_bound=ns + 1e5, confidence_level=0.95)
    data = dict(median=dict(point_estimate=ns, confidence_interval=interval))
    sample = dict(iters=[2]*50, times=[2*ns]*50, sampling_mode="Flat")
    (path / "benchmark.json").write_text(json.dumps(dict(full_id=key)))
    (path / "estimates.json").write_text(json.dumps(data))
    (path / "sample.json").write_text(json.dumps(sample))
'''


class PairedTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.a = self.root / "a"
        self.b = self.root / "b"
        self.output = self.root / "out"
        for path in (self.a, self.b):
            path.write_text(f"#!{sys.executable}\n" + FAKE.replace("TIME_B", "9" if path == self.a else "10"))
            path.chmod(0o700)

    def args(self, *args):
        return paired.parse_args(["--bin-a", str(self.a), "--output-dir", str(self.output),
                                  "--pairs", "2", *map(str, args)])

    def execute(self, *args):
        with mock.patch.object(paired, "environment", return_value={}), \
                mock.patch.dict("os.environ", ENGRAM_SEARCH_BENCH_SCALE="large"), \
                contextlib.redirect_stdout(io.StringIO()):
            return paired.run(self.args(*args))

    def summary(self):
        return json.loads((self.output / "summary.json").read_text())

    def test_balance_raw_files_and_absolute_vs_paired(self):
        self.assertEqual(self.execute("--bin-b", self.b), 0)
        report = self.summary()
        self.assertIsNone(report["control_failed"])
        self.assertEqual(report["control_status"], "not_run")
        self.assertEqual(report["results"]["hybrid_memories"]["control_status"], "not_run")
        self.assertEqual([p["order"] for p in report["runs"]], ["ab", "ba"])
        hybrid = report["results"]["hybrid_memories"]
        self.assertEqual(hybrid["paired_ms"], 1)
        self.assertAlmostEqual(hybrid["paired_pct"], 100 / 9)
        self.assertEqual(hybrid["b_below_threshold"], 0)
        self.assertEqual(hybrid["b_inconclusive"], 2)
        self.assertEqual(len(list(self.output.rglob("sample.json"))), 8)
        with self.assertRaises(FileExistsError):
            self.execute("--bin-b", self.b)

    def test_aa(self):
        self.assertEqual(self.execute("--mode", "aa"), 0)
        self.assertIs(self.summary()["control_failed"], False)
        self.assertEqual(self.summary()["control_status"], "passed")

    def test_same_executable_with_drift_fails_control(self):
        self.assertEqual(self.execute("--mode", "aa", "--bin-a", self.b), 1)
        self.assertIs(self.summary()["control_failed"], True)
        self.assertEqual(self.summary()["control_status"], "failed")

    def test_identity_balance_and_directory_are_checked_before_execution(self):
        for args in [("--bin-b", self.a), ("--mode", "aa", "--bin-b", self.b),
                     ("--mode", "aa", "--sha256-a", "0" * 64),
                     ("--mode", "aa", "--sha256-a", ""), ("--pairs", 3),
                     ("--mode", "aa", "--output-dir", paired.ROOT / "out"),
                     ("--threshold-ms", "nan"), ("--measurement-time", "inf")]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                self.execute(*args)
        self.assertFalse(self.output.exists())

    def test_corrupt_sample_and_wrong_identity(self):
        self.execute("--mode", "aa")
        home = self.output / "01-a/criterion"
        case = paired.CASES[0]
        raw = home / "search_scale" / case / "10000/new"
        for file, key, value in [("sample", "times", [float("nan")] * 50),
                                 ("sample", "iters", [1] * 50),
                                 ("benchmark", "full_id", "wrong")]:
            path = raw / (file + ".json")
            original = path.read_text()
            path.write_text(json.dumps(dict(json.loads(original), **{key: value})))
            with self.assertRaises(ValueError):
                paired.criterion(home, case, 10)
            path.write_text(original)

    def test_point_below_target_with_overlapping_interval_is_inconclusive(self):
        self.b.write_text(self.b.read_text().replace("else 10", "else 9.95"))
        self.execute("--bin-b", self.b)
        hybrid = self.summary()["results"]["hybrid_memories"]
        self.assertLess(hybrid["b_ms"], 10)
        self.assertEqual(hybrid["b_below_threshold"], 0)
        self.assertEqual(hybrid["b_inconclusive"], 2)

    def test_inconsistent_confidence_interval(self):
        self.execute("--mode", "aa")
        home = self.output / "01-a/criterion"
        case = paired.CASES[0]
        path = home / "search_scale" / case / "10000/new/estimates.json"
        data = json.loads(path.read_text())
        for low, high in [(7, 8), (10, 11)]:
            data["median"]["confidence_interval"].update(lower_bound=low * 1e6,
                                                         upper_bound=high * 1e6)
            path.write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, "median inconsistent with 95% interval"):
                paired.criterion(home, case, 10)

    def test_only_a_requested_phase_drifts(self):
        self.a.write_text(self.a.read_text() + """
if "ENGRAM_SEARCH_BENCH_PHASES" in os.environ:
    cases = {"hybrid": 5, "semantic": 5, "keyword": 12 if Path.cwd().name.endswith("b") else 9}
    report = dict(dimensions=64, iterations=11,
                  statements=[dict(phase=k, vm_steps=42, plan=["SCAN m"]) for k in ("bm25", "vector")],
                  samples=[dict(case=k, ms=v, block=i) for k, v in cases.items() for i in range(1, 13)])
    Path(os.environ["ENGRAM_SEARCH_BENCH_PHASES"]).write_text(json.dumps(report))
""")
        self.assertEqual(self.execute("--mode", "aa", "--phases"), 1)
        report = self.summary()
        self.assertIs(report["control_failed"], True)
        self.assertEqual(report["control_status"], "failed")
        self.assertAlmostEqual(report["results"]["keyword"]["max_pair_spread_pct"], 100 / 3)
        for case, result in report["results"].items():
            self.assertEqual(result["control_status"], "failed" if case == "keyword" else "passed")
        self.assertEqual(self.execute("--mode", "aa", "--output-dir", self.root / "no-phases"), 0)

    def test_control_boundary(self):
        self.assertEqual(paired.control_status("aa", 10), "passed")
        self.assertEqual(paired.control_status("aa", 10.01), "failed")
        self.assertEqual(paired.control_status("ab", 0), "not_run")

    def test_phase_report(self):
        report = dict(dimensions=64, iterations=11,
                      statements=[dict(phase=key, vm_steps=42, plan=["SCAN m"])
                                  for key in ("bm25", "vector")],
                      samples=[dict(case=case, ms=block, block=block)
                               for case in ("keyword", "semantic", "hybrid")
                               for block in range(1, 13)])
        original = self.a.read_text()

        def emit(data):
            self.a.write_text(original + '\nPath(os.environ["ENGRAM_SEARCH_BENCH_PHASES"])'
                              + f'.write_text({json.dumps(data)!r})\n')

        emit(report)
        self.assertEqual(self.execute("--mode", "aa", "--phases"), 0)
        for case in ("keyword", "semantic", "hybrid"):
            self.assertEqual(self.summary()["results"][case]["b_ms"], 6.5)
        for i, change in enumerate([dict(dimensions=32), dict(iterations=0),
                                    dict(statements=[]), dict(samples=report["samples"][1:]),
                                    dict(samples=[dict(s, ms=float("nan")) for s in report["samples"]])]):
            emit(dict(report, **change))
            with self.subTest(i=i), self.assertRaises(ValueError):
                self.execute("--mode", "aa", "--phases", "--output-dir", self.root / str(i))

    def test_missing_phase_report_and_failed_child(self):
        with self.assertRaises(FileNotFoundError):
            self.execute("--mode", "aa", "--phases")
        self.a.write_text("#!/bin/sh\nexit 3\n")
        with self.assertRaises(subprocess.CalledProcessError):
            self.execute("--mode", "aa", "--output-dir", self.root / "other")

    def test_host_counters_and_threshold(self):
        data = paired.telemetry({"ticks": [0]*8}, {"ticks": list(range(8))})
        self.assertEqual((data["steal_ticks"], data["iowait_ticks"]), (7, 4))
        self.assertEqual(paired.verdict(9, 9.99, 10), "below")
        self.assertEqual(paired.verdict(10, 11, 10), "at_or_above")
        self.assertEqual(paired.verdict(9, 10, 10), "inconclusive")


if __name__ == "__main__":
    unittest.main()
