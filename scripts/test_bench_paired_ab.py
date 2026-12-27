"""Offline tests for paired search diagnostics. No Rust build is required."""
import contextlib
from decimal import Decimal
from fractions import Fraction
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

SCRIPT = Path(__file__).with_name("bench-paired-ab.py")
spec = importlib.util.spec_from_file_location("paired", SCRIPT)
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

    def summary(self, output=None):
        return json.loads(((output or self.output) / "summary.json").read_text())

    def cli_env(self):
        bin_dir = self.root / "bin"
        rustc = bin_dir / "rustc"
        if not rustc.exists():
            bin_dir.mkdir(exist_ok=True)
            toolchain = (paired.ROOT / "rust-toolchain.toml").read_text()
            channel = re.search(r'(?m)^channel\s*=\s*"([^"]+)"', toolchain)[1]
            rustc.write_text(f"#!{sys.executable}\nprint('release: {channel}')\n")
            rustc.chmod(0o700)
        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
        env["ENGRAM_SEARCH_BENCH_SCALE"] = "large"
        return env

    def run_cli(self, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *map(str, args)],
            env=self.cli_env(),
            capture_output=True,
            text=True,
            timeout=20,
        )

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
                                 ("sample", "iters", [True] * 50),
                                 ("sample", "times", [float("inf")] * 50),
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

    def test_exact_pair_spread_without_epsilon(self):
        self.assertEqual(paired.pair_spread_pct(9, 9.9), Fraction(10, 1))
        self.assertEqual(paired.control_status("aa", paired.pair_spread_pct(9, 9.899999)), "passed")
        self.assertEqual(paired.control_status("aa", paired.pair_spread_pct(9, 9.9)), "passed")
        self.assertEqual(paired.control_status("aa", paired.pair_spread_pct(9, 9.900001)), "failed")
        sub_ulp_over = paired.pair_spread_pct(10**18, 11 * 10**17 + 1)
        self.assertEqual(float(sub_ulp_over), 10.0)
        self.assertEqual(paired.control_status("aa", sub_ulp_over), "failed")

    def test_aa_phases_spread_boundary_around_ten_percent(self):
        base = self.a.read_text()
        cases = [
            (9.899999, 0, "passed", False),
            (9.9, 0, "passed", False),
            (9.900001, 1, "failed", True),
        ]
        for index, (b_ms, expected_code, expected_status, expected_failed) in enumerate(cases):
            with self.subTest(b_ms=b_ms):
                binary = self.root / f"phase-boundary-{index}"
                binary.write_text(base + f"""
if "ENGRAM_SEARCH_BENCH_PHASES" in os.environ:
    cases = {{"hybrid": 5, "semantic": 5, "keyword": {b_ms!r} if Path.cwd().name.endswith("b") else 9}}
    report = dict(dimensions=64, iterations=11,
                  statements=[dict(phase=k, vm_steps=42, plan=["SCAN m"]) for k in ("bm25", "vector")],
                  samples=[dict(case=k, ms=v, block=i) for k, v in cases.items() for i in range(1, 13)])
    Path(os.environ["ENGRAM_SEARCH_BENCH_PHASES"]).write_text(json.dumps(report))
""")
                binary.chmod(0o700)
                out_dir = self.root / f"out-boundary-{index}"
                code = self.execute("--mode", "aa", "--phases", "--bin-a", binary, "--output-dir", out_dir)
                self.assertEqual(code, expected_code)
                report = self.summary(out_dir)
                self.assertIs(report["control_failed"], expected_failed)
                self.assertEqual(report["control_status"], expected_status)
                keyword = report["results"]["keyword"]
                self.assertEqual(keyword["control_status"], expected_status)
                if b_ms == 9.9:
                    self.assertEqual(keyword["max_pair_spread_pct"], 10.0)
                elif b_ms < 9.9:
                    self.assertLess(keyword["max_pair_spread_pct"], 10.0)
                else:
                    self.assertGreater(keyword["max_pair_spread_pct"], 10.0)
                for other in ("hybrid_memories", "semantic_only_memories", "hybrid", "semantic"):
                    self.assertEqual(report["results"][other]["control_status"], "passed")

    def test_cli_subprocess_exit_codes(self):
        broken = self.root / "failing-child"
        broken.write_text(f"#!{sys.executable}\nraise SystemExit(1)\n")
        broken.chmod(0o700)
        cases = [
            ("ab", self.a, ["--bin-b", self.b], 0, "not_run"),
            ("pass", self.a, ["--mode", "aa"], 0, "passed"),
            ("drift", self.b, ["--mode", "aa"], 1, "failed"),
            ("bad-sha", self.a, ["--mode", "aa", "--sha256-a", "wrong"], 2, None),
            ("missing-phases", self.a, ["--mode", "aa", "--phases"], 2, None),
            ("child-failed", broken, ["--mode", "aa"], 2, None),
        ]
        for name, binary, args, expected, status in cases:
            with self.subTest(name=name):
                out = self.root / name
                run = self.run_cli("--bin-a", binary, "--output-dir", out, "--pairs", "2", *args)
                self.assertEqual(run.returncode, expected, run.stderr)
                if status is None:
                    self.assertIn("paired benchmark failed:", run.stderr)
                    self.assertFalse((out / "summary.json").exists())
                    if name == "child-failed":
                        self.assertIn("non-zero exit status 1", run.stderr)
                else:
                    self.assertEqual(self.summary(out)["control_status"], status)
        self.assertEqual(self.run_cli("--unknown-option").returncode, 2)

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
                                    dict(samples=[dict(s, ms=True) for s in report["samples"]]),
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

    def test_positive_and_pair_spread_numeric_types(self):
        for valid in (1, 1.5, Decimal("3.10"), Fraction(31, 10)):
            self.assertEqual(paired.positive(valid), valid)
        for invalid in (
            True, False, 0, -1, 0.0, -0.5, float("nan"), float("inf"), float("-inf"),
            Decimal("0"), Decimal("-1.5"), Decimal("NaN"), Decimal("sNaN"),
            Decimal("Infinity"), Decimal("-Infinity"),
            Fraction(0, 1), Fraction(-1, 2), "3.1", None,
        ):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                paired.positive(invalid)

        for a_ms, b_ms in (
            (Decimal("3.10"), Decimal("3.41")),
            (Fraction(31, 10), Fraction(341, 100)),
            (Fraction(3_000_001, 1_000_000), Fraction(33_000_011, 10_000_000)),
            (9, Decimal("9.9")),
        ):
            spread = paired.pair_spread_pct(a_ms, b_ms)
            self.assertIsInstance(spread, Fraction)
            self.assertEqual(spread, Fraction(10, 1))
        for bad in (True, float("nan"), Decimal("NaN"), Decimal("Infinity")):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                paired.pair_spread_pct(bad, 10)

        self.assertEqual(paired.control_status("aa", Decimal("10")), "passed")
        self.assertEqual(paired.control_status("aa", Decimal("10.000000000000001")), "failed")

    def test_cli_aa_phases_exact_ten_percent_boundary(self):
        base = self.a.read_text()
        cases = [
            ("below", [3.409997, 3.410002], 0, "passed", False),
            ("exact", [3.409998, 3.410002], 0, "passed", False),
            ("above", [3.409998, 3.410003], 1, "failed", True),
        ]
        for name, b_mid, expected_code, expected_status, expected_failed in cases:
            with self.subTest(name=name):
                binary = self.root / f"cli-phase-{name}"
                binary.write_text(base + f"""
if "ENGRAM_SEARCH_BENCH_PHASES" in os.environ:
    mid = {b_mid!r} if Path.cwd().name.endswith("b") else [3.099995, 3.100005]
    series = [2.7, 2.8, 2.9, 3, 3.05] + mid + [3.45, 3.5, 3.6, 3.7, 3.8]
    report = dict(
        dimensions=64,
        iterations=11,
        statements=[dict(phase=p, vm_steps=42, plan=["SCAN m"]) for p in ("bm25", "vector")],
        samples=[dict(case=k, ms=v if k == "hybrid" else 2, block=i)
                 for k in ("keyword", "hybrid", "semantic")
                 for i, v in enumerate(series, 1)],
    )
    Path(os.environ["ENGRAM_SEARCH_BENCH_PHASES"]).write_text(json.dumps(report))
""")
                binary.chmod(0o700)
                out_dir = self.root / f"out-cli-phase-{name}"
                run = self.run_cli("--mode", "aa", "--phases", "--bin-a", binary,
                                   "--pairs", "2", "--output-dir", out_dir)
                self.assertEqual(run.returncode, expected_code, run.stderr)
                report = self.summary(out_dir)
                self.assertIs(report["control_failed"], expected_failed)
                self.assertEqual(report["control_status"], expected_status)
                hybrid = report["results"]["hybrid"]
                self.assertEqual(hybrid["control_status"], expected_status)
                if name == "exact":
                    self.assertEqual(hybrid["a_ms"], 3.1)
                    self.assertEqual(hybrid["b_ms"], 3.41)
                    self.assertEqual(hybrid["max_pair_spread_pct"], 10.0)
                elif name == "below":
                    self.assertLess(hybrid["max_pair_spread_pct"], 10.0)
                else:
                    self.assertGreater(hybrid["max_pair_spread_pct"], 10.0)
                for other in ("hybrid_memories", "semantic_only_memories", "keyword", "semantic"):
                    self.assertEqual(report["results"][other]["control_status"], "passed")
                run_data = json.loads((out_dir / "01-a" / "run.json").read_text())
                self.assertEqual(set(run_data["hybrid"].keys()), {"ms"})
                self.assertIs(type(run_data["hybrid"]["ms"]), float)

    def test_cli_aa_criterion_exact_ten_percent_boundary(self):
        self.check_criterion_boundary((10, 30_000_010, 30_000_010), (10, 33_000_011, 33_000_011))

    def test_cli_aa_criterion_distinct_central_samples(self):
        # Each arm has a repeating-decimal median. Their ratio is exactly 11/10.
        self.check_criterion_boundary((3, 9_000_001, 9_000_003), (15, 49_500_009, 49_500_013))

    def check_criterion_boundary(self, a, b):
        for offset, expected in [(-1, "passed"), (0, "passed"), (1, "failed")]:
            with self.subTest(offset=offset):
                iters, low, high = b
                changed = (iters, low + offset, high + offset)
                script = FAKE.replace("TIME_B", "9").replace("    ns = ms * 1e6", f"""
    n, left, right = {a!r} if Path.cwd().name.endswith("a") else {changed!r}
    ns = (left + right) / (2 * n)
""").replace("iters=[2]*50, times=[2*ns]*50", "iters=[n]*50, times=[left, right]*25")
                self.a.write_text(f"#!{sys.executable}\n" + script)
                out = self.root / f"boundary-{offset}"
                run = self.run_cli("--mode", "aa", "--bin-a", self.a, "--pairs", "2", "--output-dir", out)
                self.assertEqual(run.returncode, int(offset > 0), run.stderr)
                report = self.summary(out)
                self.assertIs(report["control_failed"], offset > 0)
                self.assertEqual(report["control_status"], expected)
                for case in paired.CASES:
                    result = report["results"][case]
                    self.assertEqual(result["control_status"], expected)
                    spread = result["max_pair_spread_pct"]
                    self.assertEqual((spread > 10) - (spread < 10), offset)
                    self.assertIs(type(report["runs"][0]["a"][case]["ms"]), float)

    def test_host_counters_and_threshold(self):
        data = paired.telemetry({"ticks": [0]*8}, {"ticks": list(range(8))})
        self.assertEqual((data["steal_ticks"], data["iowait_ticks"]), (7, 4))
        self.assertEqual(paired.verdict(9, 9.99, 10), "below")
        self.assertEqual(paired.verdict(10, 11, 10), "at_or_above")
        self.assertEqual(paired.verdict(9, 10, 10), "inconclusive")


if __name__ == "__main__":
    unittest.main()
