#!/usr/bin/env python3
"""Interleave 10K search blocks with a same-binary control on Linux or macOS."""
import argparse
from contextlib import ExitStack, contextmanager, suppress
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import selectors
import signal
from statistics import median
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
CASES = ("hybrid", "semantic", "keyword")
COMPARISONS = {"aa": ("b", "control"), "ab": ("a", "b")}
ITERATIONS = 11
MAX_SPREAD_PCT = 10
# Linux epoll accepts a signed 32-bit timeout in milliseconds. Use whole seconds.
MAX_TIMEOUT_SECONDS = (2**31 - 1) // 1000


def sha256_file(path: Path) -> str:
    hasher = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def snapshot():
    # The macOS host need not expose /proc. Counters describe the entire host.
    ticks = None
    with suppress(OSError):
        stat = Path("/proc/stat").read_text().partition("\n")[0].split()
        if len(stat) >= 9 and stat[0] == "cpu":
            ticks = list(map(int, stat[1:9]))
    load = None
    with suppress(OSError):
        load = os.getloadavg()
    return dict(time=time.time(), load=load, cpu_ticks=ticks)


def read_line(proc, timeout):
    """Bound the whole response, including a partial line with no newline."""
    deadline = time.monotonic() + timeout
    data = b""
    with selectors.DefaultSelector() as selector:
        selector.register(proc.stdout, selectors.EVENT_READ)
        while b"\n" not in data:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not selector.select(remaining):
                raise TimeoutError(f"worker {proc.pid} did not reply")
            chunk = os.read(proc.stdout.fileno(), 128)
            if not chunk or len(data) + len(chunk) > 64:
                raise ValueError(f"missing or oversized reply from worker {proc.pid}")
            data += chunk
    if data.count(b"\n") != 1 or not data.endswith(b"\n"):
        raise ValueError("expected exactly one response per request")
    return data[:-1]


def stop_worker(proc):
    # Never signal a process group after wait() has released the child PID.
    if proc.returncode is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except OSError as exc:
        # On macOS killpg can return EPERM for an exited, unreaped worker.
        if proc.poll() is None:
            if not isinstance(exc, (PermissionError, ProcessLookupError)):
                print(f"worker {proc.pid}: group cleanup failed: {exc}", file=sys.stderr)
            try:
                proc.kill()
            except OSError:
                if proc.poll() is None:
                    raise
    proc.wait()


@contextmanager
def worker(binary, output, label, args):
    env = {k: v for k, v in os.environ.items() if not k.startswith("ENGRAM_SEARCH_BENCH_")}
    env.update(ENGRAM_SEARCH_BENCH_BLOCKS="1", ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS="64")
    with (output / f"{label}.stderr").open("xb") as log, subprocess.Popen(
        [str(binary)], cwd=output, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=log, start_new_session=True, bufsize=0,
    ) as proc:
        try:
            if read_line(proc, args.ready_timeout) != b"ready":
                raise ValueError(f"{label}: bad handshake")
            yield proc
            proc.stdin.close()
            status = proc.wait(timeout=args.shutdown_timeout)
            os.set_blocking(proc.stdout.fileno(), False)
            if status != 0 or proc.stdout.read(1) != b"":
                raise ValueError(f"{label}: abnormal shutdown or unexpected output")
        except BaseException:
            try:
                stop_worker(proc)
            except OSError as cleanup_error:
                print(f"{label}: worker cleanup failed: {cleanup_error}", file=sys.stderr)
            raise


def ask(proc, case, timeout):
    proc.stdin.write((case + "\n").encode("ascii"))
    reply = read_line(proc, timeout)
    if not reply.isdigit() or int(reply) <= 0:
        raise ValueError(f"invalid {case} timing: {reply!r}")
    return int(reply)


def measure(workers, session, pair, args, blocks):
    for block in range(args.blocks_per_pair):
        seq = pair * args.blocks_per_pair + block
        # Reverse comparison order independently of arm order, so neither
        # order always follows a particular preceding comparison.
        comparisons = ("aa", "ab") if (seq // 2) % 2 == 0 else ("ab", "aa")
        offset = seq % len(CASES)
        for comparison in comparisons:
            left, right = COMPARISONS[comparison]
            order = (left, right) if seq % 2 == 0 else (right, left)
            for case in CASES[offset:] + CASES[:offset]:
                ns = {arm: ask(workers[arm], case, args.query_timeout) for arm in order}
                blocks.append(dict(session=session, pair=pair, block=block, comparison=comparison,
                                   case=case, order=order, a_ns=ns[left], b_ns=ns[right]))


def stats(samples):
    """Each observation is one pair of medians, not one timed query."""
    return dict(count=len(samples),
                a_ms=median(a for a, b in samples) / (ITERATIONS * 1e6),
                b_ms=median(b for a, b in samples) / (ITERATIONS * 1e6),
                paired_ms=median(b - a for a, b in samples) / (ITERATIONS * 1e6),
                paired_pct=median((b / a - 1) * 100 for a, b in samples),
                faster_pairs=sum(b < a for a, b in samples),
                max_pair_spread_pct=max(100 * abs(b - a) / min(a, b) for a, b in samples))


def pair_medians(rows):
    return median(r["a_ns"] for r in rows), median(r["b_ns"] for r in rows)


def summarize(raw):
    grouped = {}
    for row in raw["blocks"]:
        key = (row["comparison"], row["case"], row["pair"])
        grouped.setdefault(key, []).append(row)
    result = {"aa": {}, "ab": {}}
    for comparison, arms in COMPARISONS.items():
        for case in CASES:
            pairs = []
            by_order = {"A_first": [], "B_first": []}
            for pair in range(raw["pairs"]):
                rows = grouped[comparison, case, pair]
                pairs.append(pair_medians(rows))
                for arm, subset in zip(arms, by_order.values()):
                    first = [r for r in rows if r["order"][0] == arm]
                    if first:
                        subset.append(pair_medians(first))
            report = stats(pairs)
            report["by_order"] = {key: stats(subset) for key, subset in by_order.items()}
            report["pairs"] = [stats([pair]) for pair in pairs]
            if comparison == "aa":
                report["control_status"] = ("failed" if report["max_pair_spread_pct"] > MAX_SPREAD_PCT
                                            else "passed")
            result[comparison][case] = report
    failed = [case for case in CASES if result["aa"][case]["control_status"] == "failed"]
    return dict(schema_version=1, completed=True, results=result, failed_cases=failed,
                control_status="failed" if failed else "passed", control_failed=bool(failed))


def run(args):
    if args.pairs < 2 or args.pairs % 2 or args.sessions < 1 or args.pairs % args.sessions:
        raise ValueError("pairs must be positive, even and divisible by the number of sessions")
    if args.blocks_per_pair < 2:
        raise ValueError("at least two blocks per pair are needed to measure both orders")
    for flag, value in (
        ("--ready-timeout", args.ready_timeout),
        ("--query-timeout", args.query_timeout),
        ("--shutdown-timeout", args.shutdown_timeout),
    ):
        if not math.isfinite(value) or value <= 0 or value > MAX_TIMEOUT_SECONDS:
            raise ValueError(
                f"{flag} must be finite, positive, and at most {MAX_TIMEOUT_SECONDS} seconds"
            )
    output = args.output_dir.resolve()
    if ROOT == output or ROOT in output.parents or any((p / ".git").exists() for p in output.parents):
        raise ValueError("store results outside the worktrees")
    paths = {"a": args.bin_a.resolve(), "b": args.bin_b.resolve()}
    binaries = {}
    for arm, path in paths.items():
        if not path.is_file() or not os.access(path, os.X_OK):
            raise ValueError(f"not an executable file: {path}")
        digest = sha256_file(path)
        if getattr(args, "sha256_" + arm) not in (None, digest):
            raise ValueError(f"SHA-256 mismatch: {path}")
        binaries[arm] = dict(path=str(path), sha256=digest)
    if binaries["a"]["sha256"] == binaries["b"]["sha256"]:
        raise ValueError("A/B requires distinct binaries")
    paths["control"] = paths["b"]
    binaries["control"] = binaries["b"]
    output.mkdir(parents=True, exist_ok=False)
    host = dict(os=platform.system(), kernel=platform.release(), arch=platform.machine(),
                cpus=os.cpu_count(), cpu=platform.processor())
    if hasattr(os, "sched_getaffinity"):
        host.update(affinity=sorted(os.sched_getaffinity(0)))
    raw = dict(schema_version=1, completed=False, binaries=binaries, host=host,
               dimensions=64, corpus_size=10000, iterations=ITERATIONS, warmup_per_block=1,
               warmup_per_case=50, pairs=args.pairs, blocks_per_pair=args.blocks_per_pair,
               comparisons=COMPARISONS, max_spread_pct=MAX_SPREAD_PCT, sessions=[], blocks=[])
    per_session = args.pairs // args.sessions
    summary = dict(schema_version=1, completed=False, control_status="incomplete", control_failed=None)
    try:
        for session in range(args.sessions):
            info = dict(session=session, before=snapshot(), pids={})
            raw["sessions"].append(info)
            with ExitStack() as stack:
                workers = {}
                for arm, path in paths.items():
                    if sha256_file(path) != binaries[arm]["sha256"]:
                        raise ValueError(f"binary changed: {path}")
                    proc = stack.enter_context(worker(path, output, f"{session}-{arm}", args))
                    workers[arm] = proc
                    info["pids"][arm] = proc.pid
                for pair in range(session * per_session, (session + 1) * per_session):
                    measure(workers, session, pair, args, raw["blocks"])
                    print(f"pair {pair + 1}/{args.pairs}", flush=True)
            info["after"] = snapshot()
        summary = summarize(raw)
        raw["completed"] = True
    except Exception as exc:
        summary["error"] = raw["error"] = str(exc)
        raise
    finally:
        for name, report in (("raw", raw), ("summary", summary)):
            (output / f"{name}.json").write_text(json.dumps(report, allow_nan=False, indent=2) + "\n")
    print(f"control {summary['control_status']}", flush=True)
    return int(summary["control_failed"])


def parse_args(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog=f"All timeouts must be positive and at most {MAX_TIMEOUT_SECONDS} seconds.",
    )
    parser.add_argument("--bin-a", type=Path, required=True, help="Baseline search benchmark executable")
    parser.add_argument(
        "--bin-b",
        type=Path,
        required=True,
        help="Candidate search benchmark executable (also spawned as A/A control)",
    )
    parser.add_argument("--output-dir", type=Path, required=True, help="Fresh output directory outside git worktrees")
    parser.add_argument("--pairs", type=int, default=10, help="Total balanced pairs (even, >= 2)")
    parser.add_argument("--sessions", type=int, default=2, help="Independent process sessions")
    parser.add_argument(
        "--blocks-per-pair",
        type=int,
        default=31,
        help="Interleaved blocks per pair (default: 31)",
    )
    parser.add_argument("--sha256-a", help="Expected SHA-256 digest of --bin-a")
    parser.add_argument("--sha256-b", help="Expected SHA-256 digest of --bin-b")
    parser.add_argument("--ready-timeout", type=float, default=120.0, help="Handshake timeout in seconds")
    parser.add_argument("--query-timeout", type=float, default=30.0, help="Per-block query timeout in seconds")
    parser.add_argument("--shutdown-timeout", type=float, default=15.0, help="Graceful EOF exit timeout in seconds")
    return parser.parse_args(argv)


def main(argv=None):
    """Reserve exit code 1 for a completed, failed A/A control."""
    try:
        return run(parse_args(argv))
    except (OSError, ValueError, OverflowError, subprocess.SubprocessError) as exc:
        print(f"interleaved benchmark failed: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
