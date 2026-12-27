#!/usr/bin/env python3
"""Run already built Criterion search binaries in balanced pairs, offline."""
import argparse
from decimal import Decimal
from fractions import Fraction
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
from statistics import median
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
CASES = ("hybrid_memories", "semantic_only_memories")
PHASES = ("keyword", "hybrid", "semantic")
CONTROL_MAX_SPREAD_PCT = 10
NS_PER_MS = 1_000_000
FILTER = "^search_scale/(" + "|".join(CASES) + ")/10000$"


def digest(binary):
    hasher = hashlib.sha256()
    with binary.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            hasher.update(block)
    return hasher.hexdigest()


def identify(binary, expected, repo):
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError(f"not an executable file: {binary}")
    identity = {"path": str(binary), "sha256": digest(binary)}
    if expected is not None and identity["sha256"] != expected:
        raise ValueError(f"SHA-256 mismatch: {binary}")
    if repo:
        def git(*args):
            return subprocess.check_output(["git", "-C", repo, *args], text=True).strip()

        if git("status", "--porcelain", "--untracked-files=all"):
            raise ValueError(f"dirty worktree: {repo}")
        identity.update(commit=git("rev-parse", "HEAD"), tree=git("rev-parse", "HEAD^{tree}"))
    return identity


def read(path):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return None


def environment():
    # This describes the runner. A binary's build provenance must be recorded
    # by the builder, and cannot be inferred from rustc on this machine.
    rustc = subprocess.check_output(["rustc", "-Vv"], text=True, cwd=ROOT)
    channel = re.search(r'(?m)^channel\s*=\s*"([^"]+)"', (ROOT / "rust-toolchain.toml").read_text())
    if not channel or f"release: {channel[1]}" not in rustc.splitlines():
        raise ValueError("runner rustc differs from rust-toolchain.toml")
    cpu = read("/proc/cpuinfo") or ""
    return dict(os=platform.system(), kernel=platform.release(), arch=platform.machine(),
                cpus=os.cpu_count(), cpu=cpu.split("\n\n")[0], runner_rustc=rustc)


def snapshot():
    freq = "/sys/devices/system/cpu/cpu0/cpufreq/"
    stat = (read("/proc/stat") or "").split("\n")[0].split()
    mem = (read("/proc/meminfo") or "").splitlines()
    return dict(time=time.time(), load=read("/proc/loadavg"),
                memory=[line for line in mem if line.startswith(("MemTotal:", "MemAvailable:"))],
                frequency_khz=read(freq + "scaling_cur_freq"),
                governor=read(freq + "scaling_governor"),
                ticks=list(map(int, stat[1:9])) if len(stat) >= 9 and stat[0] == "cpu" else None)


def telemetry(before, after):
    data = {"before": before, "after": after}
    if before["ticks"] and after["ticks"]:
        diff = [y - x for x, y in zip(before["ticks"], after["ticks"])]
        data.update(total_ticks=sum(diff), iowait_ticks=diff[4], steal_ticks=diff[7])
    return data


def positive(value):
    if type(value) not in (int, float, Decimal, Fraction):
        raise ValueError(f"expected a finite positive number, got {value!r}")
    # Reject extreme exponents before constructing a potentially huge Fraction.
    # Reports must still be representable as finite, positive JSON floats.
    if isinstance(value, Decimal) and not value.is_finite():
        raise ValueError(f"expected a finite positive number, got {value!r}")
    if not math.isfinite(value) or float(value) <= 0:
        raise ValueError(f"expected a finite positive number, got {value!r}")
    return value


def to_fraction(value):
    value = positive(value)
    return Fraction(str(value)) if isinstance(value, float) else Fraction(value)


def verdict(low, high, target):
    if high < target:
        return "below"
    if low >= target:
        return "at_or_above"
    return "inconclusive"


def criterion(home, case, threshold):
    case_id = f"search_scale/{case}/10000"
    raw = home / case_id / "new"
    if json.loads((raw / "benchmark.json").read_text())["full_id"] != case_id:
        raise ValueError(f"wrong Criterion identity for {case_id}")
    sample = json.loads((raw / "sample.json").read_text(), parse_float=Decimal)
    if len(sample["iters"]) != 50 or len(sample["times"]) != 50:
        raise ValueError(f"expected 50 samples for {case_id}")
    times = [to_fraction(t) / to_fraction(n) for t, n in zip(sample["times"], sample["iters"])]
    sample_median_ns = median(times)
    estimate = json.loads((raw / "estimates.json").read_text(), parse_float=Decimal)["median"]
    point = to_fraction(estimate["point_estimate"])
    if not math.isclose(point, sample_median_ns, rel_tol=1e-8):
        raise ValueError(f"median inconsistent with raw samples for {case_id}")
    ci = estimate["confidence_interval"]
    low_ns, high_ns = [to_fraction(ci[key]) for key in ("lower_bound", "upper_bound")]
    if low_ns > high_ns or ci["confidence_level"] != Decimal("0.95"):
        raise ValueError(f"invalid 95% interval for {case_id}")
    if not low_ns <= point <= high_ns:
        raise ValueError(
            f"median inconsistent with 95% interval for {case_id}: "
            f"{float(point / NS_PER_MS)} ms outside "
            f"[{float(low_ns / NS_PER_MS)}, {float(high_ns / NS_PER_MS)}] ms"
        )
    ms = sample_median_ns / NS_PER_MS
    low, high = low_ns / NS_PER_MS, high_ns / NS_PER_MS
    return dict(ms=ms, ci95_ms=[float(low), float(high)],
                target=verdict(low, high, to_fraction(threshold)),
                sampling=sample["sampling_mode"])


def run_arm(directory, binary, settings):
    directory.mkdir()
    home = directory / "criterion"
    env = {k: v for k, v in os.environ.items() if not k.startswith("ENGRAM_SEARCH_BENCH_")}
    env.update(CRITERION_HOME=str(home), ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS="64")
    if settings.phases:
        env["ENGRAM_SEARCH_BENCH_PHASES"] = str(directory / "phases.json")
    cmd = [str(binary), "--bench", FILTER, "--noplot", "--warm-up-time", str(settings.warm_up_time),
           "--measurement-time", str(settings.measurement_time), "--sample-size", "50"]
    before = snapshot()
    with (directory / "stdout.log").open("w") as out, (directory / "stderr.log").open("w") as err:
        subprocess.run(cmd, cwd=directory, env=env, stdout=out, stderr=err, check=True)
    result = dict(command=cmd, host=telemetry(before, snapshot()))
    for case in CASES:
        result[case] = criterion(home, case, settings.threshold_ms)
    if settings.phases:
        phases = json.loads((directory / "phases.json").read_text(), parse_float=Decimal)
        if phases["dimensions"] != 64 or phases["iterations"] != 11:
            raise ValueError("unexpected phase corpus or iteration count")
        measured = {s["phase"] for s in phases["statements"] if positive(s["vm_steps"]) and s["plan"]}
        if not {"bm25", "vector"} <= measured:
            raise ValueError("missing SQL trace or step counters")
        for case in PHASES:
            samples = [s for s in phases["samples"] if s["case"] == case]
            values = [to_fraction(s["ms"]) for s in samples]
            if sorted(s["block"] for s in samples) != list(range(1, 13)):
                raise ValueError("incomplete phase samples")
            result[case] = {"ms": median(values)}
    return result


def pair_spread_pct(a_ms, b_ms):
    """Compute exact relative pair spread (%) from rational or decimal inputs."""
    low, high = sorted((to_fraction(a_ms), to_fraction(b_ms)))
    return 100 * (high - low) / low


def compare(pairs, case):
    a = [to_fraction(pair["a"][case]["ms"]) for pair in pairs]
    b = [to_fraction(pair["b"][case]["ms"]) for pair in pairs]
    changes = [(y / x - 1) * 100 for x, y in zip(a, b)]
    result = dict(a_ms=float(median(a)), b_ms=float(median(b)), paired_pct=float(median(changes)),
                  paired_ms=float(median(y - x for x, y in zip(a, b))),
                  max_pair_spread_pct=max(pair_spread_pct(x, y) for x, y in zip(a, b)),
                  faster_pairs=sum(y < x for x, y in zip(a, b)))
    if case in CASES:
        verdicts = [pair["b"][case]["target"] for pair in pairs]
        result.update(b_below_threshold=verdicts.count("below"),
                      b_at_or_above=verdicts.count("at_or_above"),
                      b_inconclusive=verdicts.count("inconclusive"))
    return result


def control_status(mode, spread):
    """A/B deltas are measurements, not a same-binary stability check."""
    if mode != "aa":
        return "not_run"
    return "passed" if spread <= CONTROL_MAX_SPREAD_PCT else "failed"


def write(path, data):
    # Keep raw medians rational until the JSON serialization boundary.
    path.write_text(json.dumps(data, default=float, allow_nan=False, indent=2) + "\n")


def run(args):
    if args.pairs < 2 or args.pairs % 2:
        raise ValueError("--pairs must be even and at least 2")
    for value in (args.warm_up_time, args.measurement_time, args.threshold_ms):
        positive(value)
    if args.mode == "ab" and not args.bin_b:
        raise ValueError("--bin-b is required for A/B")
    output = args.output_dir.resolve()
    for repo in (ROOT, args.repo_a, args.repo_b):
        if repo and (repo.resolve() == output or repo.resolve() in output.parents):
            raise ValueError("store results outside the worktrees")
    binaries = {"a": args.bin_a.resolve(), "b": (args.bin_b or args.bin_a).resolve()}
    provenance = {key: identify(path, getattr(args, "sha256_" + key), getattr(args, "repo_" + key))
                  for key, path in binaries.items()}
    equal = provenance["a"]["sha256"] == provenance["b"]["sha256"]
    if equal != (args.mode == "aa"):
        raise ValueError("A/A requires identical binaries and A/B requires distinct binaries")
    meta = dict(mode=args.mode, binaries=provenance, host=environment(), pairs=args.pairs,
                threshold_ms=args.threshold_ms, dimensions=64, phases=args.phases)
    output.mkdir(parents=True, exist_ok=False)
    write(output / "environment.json", meta)
    pairs = []
    for index in range(args.pairs):
        order = "ab" if index % 2 == 0 else "ba"
        pair = {"order": order}
        for label in order:
            binary = binaries[label]
            if digest(binary) != provenance[label]["sha256"]:
                raise ValueError(f"binary changed: {binary}")
            directory = output / f"{index + 1:02}-{label}"
            pair[label] = run_arm(directory, binary, args)
            write(directory / "run.json", pair[label])
            print(directory.name, float(pair[label]["hybrid_memories"]["ms"]), flush=True)
        pairs.append(pair)
    cases = CASES + (PHASES if args.phases else ())
    results = {case: compare(pairs, case) for case in cases}
    # Decide on exact rational spreads before rounding the reports for JSON.
    worst = max(result["max_pair_spread_pct"] for result in results.values())
    for result in results.values():
        spread = result["max_pair_spread_pct"]
        result["control_status"] = control_status(args.mode, spread)
        result["max_pair_spread_pct"] = float(spread)
    status = control_status(args.mode, worst)
    failed = None if status == "not_run" else status == "failed"
    write(output / "summary.json", dict(meta=meta, runs=pairs, results=results,
                                        control_status=status, control_failed=failed))
    print(json.dumps(results, allow_nan=False, indent=2))
    return 1 if failed else 0


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("aa", "ab"), default="ab")
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--pairs", type=int, default=10)
    parser.add_argument("--threshold-ms", type=float, default=10.0)
    parser.add_argument("--warm-up-time", type=float, default=3.0)
    parser.add_argument("--measurement-time", type=float, default=5.0)
    parser.add_argument("--phases", action="store_true", help="require opt-in fixed-work phase reports")
    for label in "ab":
        parser.add_argument("--bin-" + label, type=Path, required=label == "a")
        parser.add_argument("--sha256-" + label)
        parser.add_argument("--repo-" + label, type=Path)
    return parser.parse_args(argv)


def main(argv=None):
    """Reserve exit code 1 for a completed, failed A/A control."""
    try:
        return run(parse_args(argv))
    except (OSError, ValueError, KeyError, TypeError, ArithmeticError, subprocess.SubprocessError) as exc:
        print(f"paired benchmark failed: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
