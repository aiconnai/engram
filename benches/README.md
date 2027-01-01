# Benchmarks

Performance benchmarks for Engram's hot paths. Default [Criterion.rs](https://bheisler.github.io/criterion.rs/book/) benchmarks use in-memory SQLite to isolate CPU cost from disk I/O; explicit disk benchmarks (`storage_modes/disk_*`, `mcp_dispatch_memory_search_uncached/disk_wal`, and `search_index_v2_report`) use file-backed SQLite.

Historical benchmark snapshots live in [`results/`](results/). Ad hoc or
machine-generated benchmark output should go under `benches/results/generated/`
or `target/criterion/`, both of which stay out of normal source review.

## Quick Start

```bash
# Run all benchmarks
cargo bench

# Run a specific suite
cargo bench --bench memory_ops
cargo bench --bench search
cargo bench --bench mcp_dispatch
cargo bench --bench entity_extraction
cargo bench --bench community_detection
cargo bench --bench traversal

# Run RFC 0003 search scale package
ENGRAM_SEARCH_BENCH_SCALE=large cargo bench --bench search search_scale

# Generate RFC 0003 five-dimension report
ENGRAM_SEARCH_BENCH_REPORT=1 \
ENGRAM_SEARCH_BENCH_REPORT_SIZES=100000,1000000 \
ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS=384 \
ENGRAM_SEARCH_BENCH_REPORT_ITERS=100 \
cargo bench --bench search search_index_v2_report
```

## Benchmark Suites

| File | Layer | What it measures |
|------|-------|-----------------|
| [`memory_ops.rs`](memory_ops.rs) | Storage | Create, get, list, cross-reference, and stats queries (in-memory); `storage_modes/*` (in-memory vs on-disk WAL vs on-disk cloud-safe), `storage_concurrency/*` (WAL pool readers, readers + writer), opt-in `latency_percentiles` |
| [`search.rs`](search.rs) | Search | BM25, hybrid (BM25+vector), semantic-only scan, TF-IDF embedding, fuzzy correction, scale tests, RFC 0003 report |
| [`mcp_dispatch.rs`](mcp_dispatch.rs) | MCP | End-to-end tool dispatch latency (JSON params through handler to response); `memory_search_uncached` bypasses the result cache, in-memory vs disk WAL |
| [`entity_extraction.rs`](entity_extraction.rs) | Intelligence | NER construction cost and extraction throughput |
| [`community_detection.rs`](community_detection.rs) | Graph | Louvain-style community detection on clustered synthetic graphs |
| [`traversal.rs`](traversal.rs) | Graph | Multi-hop BFS traversal on balanced trees |

## Candidate evidence (Q7)

Local Criterion output is only candidate evidence when captured with
`scripts/capture-criterion-candidate.py` (fixed argv, marker bound to the
candidate SHA/tree, features, toolchain and supervisor) and verified by
`scripts/run-quality-candidate.py`; see
[`../docs/quality/retrieval-performance-policy.md`](../docs/quality/retrieval-performance-policy.md).
Storage groups are intentionally separate ids: never compare `in_memory` with
`disk_wal` or `disk_cloud_safe`. `storage_concurrency/*` times a fixed batch
(200 reads per thread), not one operation. For percentiles and an explicit
warmup:

```bash
ENGRAM_BENCH_PERCENTILES=1 ENGRAM_BENCH_PERCENTILE_WARMUP=200 \
ENGRAM_BENCH_PERCENTILE_SAMPLES=2000 cargo bench --bench memory_ops latency_percentiles
```

Criterion reports mean/median and confidence intervals, not percentiles; the
`percentile_report` lines are separate manual timings. Record host load
(`uptime`) with every run: results on a loaded machine are not comparable.
Reduced `--sample-size`/`--warm-up-time`/`--measurement-time` runs are for
smoke checks and must say so wherever their numbers are quoted. Results here are
local engineering evidence, not hosted SLOs.

## Performance Targets

| Operation | Target | Baseline (v0.19.0) | Status |
|-----------|--------|-------------------|--------|
| `memory_create/no_embedding` | < 200 us | 208 us | ~at target |
| `memory_get/by_id` | < 100 us | 55 us | well under |
| `hybrid_search` (any variant) | < 10 ms | 40-444 us | well under |
| `search_scale/hybrid_memories/10000` (`search_scale/10K memories` in v0.19.0) | < 10 ms | 2.2 ms | well under |
| `entity_extractor_new/default` | < 50 ms | 3.6 us | 740x under |
| `entity_extraction/extract_mixed` | < 50 ms | 13.5 us | well under |

## v0.19.0 Baseline

Captured on Apple Silicon. Median values from 100-sample Criterion runs.

### Storage (`memory_ops.rs`)

| Benchmark | Median |
|-----------|--------|
| `memory_create/no_embedding` | 208 us |
| `memory_get/by_id` | 55 us |
| `memory_list/limit/10` | 127 us |
| `memory_list/limit/50` | 495 us |
| `memory_list/limit/100` | 837 us |
| `memory_list/with_tag_filter/10` | 340 us |
| `memory_list/with_tag_filter/50` | 792 us |
| `memory_list/with_tag_filter/100` | 1.10 ms |
| `crossref/create` | 36 us |
| `crossref/get_related` | 22 us |
| `get_stats` | 334 us |

### Search (`search.rs`)

| Benchmark | Median |
|-----------|--------|
| `bm25_search/authentication` | 202 us |
| `bm25_search/database migration` | 229 us |
| `bm25_search/React hooks optimization` | 271 us |
| `bm25_search/API rate limiting Redis` | 306 us |
| `hybrid_search/short` | 40 us |
| `hybrid_search/medium` | 444 us |
| `hybrid_search/long` | 95 us |
| `tfidf_embedding/short` | 941 ns |
| `tfidf_embedding/medium` | 2.9 us |
| `tfidf_embedding/long` | 6.1 us |
| `tfidf_embedding/batch_100` | 253 us |
| `fuzzy_search/1_char_typo` | 21 us |
| `fuzzy_search/2_char_typo` | 21 us |
| `fuzzy_search/transposition` | 21 us |
| `search_scale/hybrid_memories/100` (`search_scale/100 memories` in v0.19.0) | 211 us |
| `search_scale/hybrid_memories/1000` (`search_scale/1K memories` in v0.19.0) | 516 us |
| `search_scale/hybrid_memories/10000` (`search_scale/10K memories` in v0.19.0) | 2.2 ms |

## RFC 0003 Search Index v2 Package

`search.rs` includes an opt-in benchmark package for the RFC 0003 backend
decision (`search_scale/hybrid_memories/*`, `search_scale/semantic_only_memories/*`,
and `search_index_v2_report`). Default `cargo bench --bench search` remains sized for
normal local development (`ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS` defaults to `64` in
`search_scale` and `search_index_v2_report`; set `ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS=384`
to match the 384-d `hybrid_search` baseline). Larger corpora are enabled by environment
variable:

| Command | Corpus sizes |
|---------|--------------|
| `cargo bench --bench search search_scale` | 100, 1K, 10K |
| `ENGRAM_SEARCH_BENCH_SCALE=medium cargo bench --bench search search_scale` | 100, 1K, 10K, 100K |
| `ENGRAM_SEARCH_BENCH_SCALE=large cargo bench --bench search search_scale` | 100, 1K, 10K, 100K, 1M |

To generate the RFC report:

```bash
ENGRAM_SEARCH_BENCH_REPORT=1 \
ENGRAM_SEARCH_BENCH_REPORT_SIZES=100000,1000000 \
ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS=384 \
ENGRAM_SEARCH_BENCH_REPORT_ITERS=100 \
cargo bench --bench search search_index_v2_report
```

Output:

```text
target/criterion/search-index-v2/report.md
```

The report covers quality, latency, rebuild time, delete lag, and disk growth.
Quality metrics use deterministic TF-IDF embeddings, so they validate benchmark
plumbing and synthetic-topic relevance rather than production semantic quality.
The report also includes a bench-only `sqlite-vec` spike with `vec0_ideal` and
`vec0_postfilter`; only `vec0_postfilter` is production-relevant because it
models KNN-first over-fetch followed by the same default search filters.
Use at least `ENGRAM_SEARCH_BENCH_EMBEDDING_DIMS=384` and
`ENGRAM_SEARCH_BENCH_REPORT_ITERS=100` for decision-grade latency.
Use `ENGRAM_SEARCH_BENCH_VEC0_OVERFETCH` to tune the post-filter over-fetch
multiplier; the default is `10`.
See [`../docs/rfcs/0003-search-index-v2-benchmark.md`](../docs/rfcs/0003-search-index-v2-benchmark.md).

### MCP Dispatch (`mcp_dispatch.rs`)

| Benchmark | Median |
|-----------|--------|
| `memory_create` | 215 us |
| `memory_search` | 584 us |
| `memory_list` | 321 us |
| `memory_stats` | 127 us |
| `unknown_tool` (error path) | 284 ns |

### Entity Extraction (`entity_extraction.rs`)

| Benchmark | Median |
|-----------|--------|
| `entity_extractor_new/default` | 3.6 us |
| `entity_extraction/extract_mixed` | 13.5 us |

### Graph (`community_detection.rs`, `traversal.rs`)

| Benchmark | Median |
|-----------|--------|
| `community_detection/500 nodes` | 7.5 ms |
| `traversal/bfs_depth_3` (156 nodes) | 1.2 ms |

## Test Data Shapes

Each benchmark constructs its own dataset to control for variance:

| Suite | Corpus | Structure |
|-------|--------|-----------|
| `memory_ops` | 100-1000 memories | Flat, 10 tag groups, mixed Note/Todo types |
| `search` | 100-10000 memories by default; opt-in 100K/1M | 10 software-engineering topics, rotated content |
| `mcp_dispatch` | 100 memories | Flat, synthetic content for dispatch overhead |
| `entity_extraction` | 1 sentence | Mixed entities: persons, orgs, dates, URLs |
| `community_detection` | 500 nodes | 10 clusters of 50, 5% inter-cluster density |
| `traversal` | 156 nodes | Balanced tree, branching factor 5, depth 3 |

## Adding a New Benchmark

1. Create `benches/your_bench.rs` with a module doc explaining what it measures
2. Register it in `Cargo.toml`:
   ```toml
   [[bench]]
   name = "your_bench"
   harness = false
   ```
3. Add function-level doc comments to each `bench_*` function
4. Run it: `cargo bench --bench your_bench`
5. Add the baseline results to this file

## Paired search measurements on Linux

Use two **trusted, prebuilt** Criterion executables on one idle runner with the
pinned toolchain. Build each revision with `cargo bench --locked --bench search
--no-run --message-format=json` and keep the reported executables in separate
target directories. Preserve the build logs and the output of `rustc -Vv`.
Use the same CPU flags, lockfile and benchmark sources. To measure an earlier
revision with phase tracing, apply only the benchmark instrumentation to it.

Set `A` and `B` to the absolute executable paths and `OUT` to a directory outside
both checkouts. Each command needs a fresh destination. Start with the control.

```bash
python3 -m unittest scripts/test_bench_paired_ab.py scripts/test_bench_interleaved.py
python3 scripts/bench-paired-ab.py --mode aa --bin-a "$A" --output-dir "$OUT/control" --phases
python3 scripts/bench-paired-ab.py --bin-a "$A" --bin-b "$B" --output-dir "$OUT/paired" --phases
```

- The default runs ten pairs in alternating AB and BA order. Use identical
  binaries for A/A and distinct binaries for A/B. Use the same options for
  both runs. Optional `--sha256-a`, `--sha256-b`, `--repo-a` and `--repo-b`
  check supplied hashes and record commit and tree IDs from clean sources.
  The runner's compiler version and source metadata alone cannot establish
  how a binary was built.
- Each arm uses the normal synthetic 10K corpus, 64 dimensions, 50 samples,
  3 seconds of warmup and 5 seconds of measurement. Shorter diagnostics can
  set `--warm-up-time` and `--measurement-time` in seconds. Each directory
  retains stdout, stderr, Criterion samples, estimates and Linux host counters.
  Missing kernel counters remain unavailable. The CPU frequency, if visible,
  is for CPU 0. Tick differences describe the host during the whole invocation.
- Read `summary.json` for absolute medians and the median of pairwise
  `100 × (B/A − 1)` changes. Negative means faster. The default target is
  strictly below 10 ms. Each run records the 95% Criterion interval for its
  median. An interval spanning the threshold is inconclusive. A successful
  A/B run means the comparison completed, regardless of the measured latency.
  Read `control_status` at the top level and on each case. A/A reports
  `passed` or `failed`. A/B reports `not_run` and sets `control_failed` to
  `null`. Check the separate A/A report before interpreting an A/B result.
- The command exits `0` for a completed A/B comparison or a passing A/A
  control. It writes `summary.json` and exits `1` if any A/A pair differs by
  more than 10% of the faster arm in either Criterion case or any requested
  phase. Exactly 10% passes. The check uses exact medians of decimal phase
  samples and Criterion time/iteration ratios. The JSON reports round to
  floating point, so use the control status for borderline values.
  Invalid inputs and execution errors exit `2`.
- `--phases` requires both binaries to support `ENGRAM_SEARCH_BENCH_PHASES`.
  Each arm writes a new `phases.json` with query plans, SQLite virtual machine
  step counts and 12 rotating blocks of 11 queries per case after warmup.
  These are separate public API calls. Keyword top 10 requests 20 BM25 hits,
  semantic top 20 uses a zero cutoff, and hybrid returns 10. Their durations
  are not additive. Tracing runs once outside the timed sections. Without the
  flag the harness also accepts uninstrumented binaries from older revisions.

### Interleaved fixed-work blocks

Use this optional protocol to measure relative search cost when successive
Criterion processes drift. Build both trusted binaries with the same
instrumentation as above. For a revision that predates this protocol, copy
`benches/search.rs`, `benches/search/blocks.rs` and
`benches/search/diagnostics.rs` from the candidate into a disposable build of
that revision. Keep the original product code on each side. Record both source
revisions, any instrumentation patch, compiler flags and executable hashes.

```bash
# Linux example with logical CPU 2
taskset -c 2 python3 scripts/bench-interleaved.py --bin-a "$A" --bin-b "$B" --output-dir "$OUT/blocks"

# macOS
python3 scripts/bench-interleaved.py --bin-a "$A" --bin-b "$B" --output-dir "$OUT/blocks"
```

The driver sets `ENGRAM_SEARCH_BENCH_BLOCKS=1` only for its workers. Each
worker builds the same 10K corpus with a 64-dimensional query, warms up each
case 50 times, prints `ready` and waits for a case name on stdin. A line
containing `hybrid`, `semantic` or `keyword` requests one untimed search and
11 timed searches. The reply is the total elapsed time in nanoseconds. EOF
closes the worker. The cases use the same limits as the phase diagnostics.

Use an idle host. On Linux, choose an available logical CPU with `taskset -c N`.
Workers inherit the driver's affinity. Check that `host.affinity` in `raw.json`
contains only the chosen CPU (for example, `[2]`). macOS lacks `taskset` and
`os.sched_getaffinity`, so the driver omits this field. Repeat the experiment
with fresh sessions and record the host conditions.

The default is ten pairs of 31 blocks across two sessions. Each session starts
three processes, one for A and two from the same B executable.
The A/A comparison runs B against its
second instance. The A/B comparison runs the baseline against B. Each block
rotates the case order and alternates which arm goes first. The comparison
order flips every two blocks. Workers share a session across pairs, so pairs
are dependent.

Use `--sha256-a` and `--sha256-b` to check build hashes. Set `--pairs` to an
even total divisible by `--sessions`. Use at least two `--blocks-per-pair`.
Set `--ready-timeout`, `--query-timeout` and `--shutdown-timeout` to positive,
finite values up to 2,147,483 seconds (the whole-second limit for a signed
32-bit millisecond timeout on Linux). Invalid values fail before worker startup.
Keep both JSON files outside the worktrees.

- `raw.json` records hashes, host metadata, PIDs, order and total nanoseconds
  per block. Divide by 11 and by one million for milliseconds per search.
- `summary.json` reports the median of each arm within each pair, the median
  of within-pair changes, wins and the breakdown by first arm. For A/A, the
  spread is the absolute difference divided by the faster arm. Preserve the
  evidence and withhold the performance claim if the control fails.
- The command exits `0` if the run completes and A/A passes. If any A/A pair
  exceeds 10% in any strategy, it exits `1` and lists the failed cases in
  `summary.json`. Validation, protocol and subprocess errors exit `2`.
  Partial reports are marked incomplete and retain the original error.

### Interpreting small differences

In a three-process session, the shared candidate `B` serves both A/B and A/A.
It gets twice as many requests as the baseline and the second candidate.
Repeated runs showed a small directional offset between the two candidates
in lexical search. Unequal request load could contribute to that offset.
The experiments have not established its cause.

Pairs within a session share workers. The 10% A/A rule screens for instability
and gives no estimate of statistical significance. Even a passing spread can
exceed the estimated gain. Repeat with fresh sessions, inspect `by_order` and
per-pair spreads, and check the order in `raw.json`. For small effects, try
separate processes for A/A and A/B (four total) or compare with the second
candidate across blocks as an indirect check. Use ordinary Criterion on the
intended platform for the absolute 10 ms target.
