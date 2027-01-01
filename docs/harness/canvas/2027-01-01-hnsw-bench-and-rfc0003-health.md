# Review Canvas: hnsw-bench-and-rfc0003-health

Date: 2027-01-01
Owner: engram-agent (for human operator review)
Scope: Wire runtime `SearchConfig` HNSW parameters into server/app startup, isolate HNSW checkpoints and pruning by `(model, dimensions, metric)`, report `hnsw_checkpoints` in SQLite derived-index health, and add real HNSW latency/recall/tombstone legs to `benches/search.rs`.

## Trigger

| Trigger | Evidence |
|---|---|
| >200 non-generated lines changed | `7925e73d`: 8 files, `+682/-18` (276 lines in `benches/search.rs`, 230 lines in `health.rs`/`tests.rs`, plus `hnsw.rs`, `mod.rs`, `hnsw_checkpoint.rs`, `app_state.rs`, `server.rs`). |
| Embeddings / derived-index health behavior | Modifies HNSW checkpoint lookup/pruning, runtime `HnswConfig` wiring, and `sqlite_derived_index_health`. |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Mutate existing `get_latest_hnsw_checkpoint` / `prune_old_hnsw_checkpoints` signatures | Rejected | Breaks existing callers and external/crate API compatibility. |
| Add metric-scoped `*_for_metric` query helpers and keep existing helpers unchanged | Accepted | Preserves public API while ensuring cosine checkpoints never hide or prune euclidean/dot checkpoints. |
| Keep `HnswConfig::new` defaults at startup in `app_state.rs` and `server.rs` | Rejected | Silently ignored `SearchConfig` overrides for `hnsw_m`, `hnsw_m_max0`, `hnsw_ef_construction`, and `hnsw_ef_search`. |
| Add `HnswConfig::from_search_config` with defensive floors (`m >= 2`, `m_max0 >= m`, `ef >= 1`) | Accepted | Keeps startup config aligned with `SearchConfig` without risking degenerate graph parameters (`ln(1) == 0` / zero beam width). |
| Benchmark HNSW using synthetic `'bench-tfidf'` model name | Rejected | Diverged from runtime `'tfidf'` model naming and omitted HNSW warmup, recall@10, and tombstone legs. |
| Report `hnsw_checkpoints` as `Healthy` with informational lag (`checkpoint_lag_vectors`) | Accepted | Checkpoints are persisted only on graceful shutdown and reconciled on warmup; reporting `Degraded`/`Backlogged` on normal runtime inserts/deletes raises false alerts. |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| `HnswConfig::from_search_config` | `O(1)` | `O(1)` | Startup-only construction in `app_state.rs` and `server.rs`. |
| `get_latest_hnsw_checkpoint_for_metric` | `O(log K)` / scan over `(model, dimensions, metric)` rows | `O(blob_bytes)` | Startup/warmup only; avoids restoring mismatched metric checkpoint and wasting a fallback replay. |
| `prune_old_hnsw_checkpoints_for_metric` | `O(K)` per `(model, dimensions, metric)` | `O(keep_count)` | Checkpoint-save path only; bounds stored blobs per metric without deleting other metrics. |
| `sqlite_hnsw_checkpoint_health` | `O(1)` / single `COUNT(*)` + latest row read + embedding count for that `(model, dimensions)` | `O(1)` | Health endpoint only; never runs on hot search path. |
| `warmup_hnsw` docstring | None | None | Corrected misleading `$O(1)$` claim to `$O(N)$` deserialization. |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Multiple distance metrics (`cosine` and `euclidean`) persisted under the same `(model, dimensions)` | Unit test `hnsw_checkpoints_are_isolated_and_pruned_per_metric` in `src/search/mod.rs` saves 1 euclidean + 3 cosine checkpoints, asserts euclidean survives cosine pruning (`keep_count = 2` and `1`), and verifies metric-scoped lookup returns the right row. |
| Tombstone accumulation (0% vs 24%) degrading HNSW recall or latency | `benches/search.rs` adds `bench_hnsw_vs_exact` running matching `exact_semantic`/`hnsw_semantic` and `exact_hybrid`/`hnsw_hybrid` legs plus computing/asserting `recall@10` and `returned@10` on both 0% and 24% tombstone states using `model = 'tfidf'`. |
| Missing `hnsw_checkpoints` table or empty table (`checkpoint_count == 0`) | `sqlite_hnsw_checkpoint_health` handles missing table (`no_checkpoint_table`), empty table (`no_checkpoint`), and present checkpoints (`checkpoint_present` with informational `checkpoint_lag_vectors`, `pending_count = 0`, `orphaned_count = 0`, `status = Healthy`); all three states covered by unit tests in `src/storage/sqlite_backend/health/tests.rs`. |
| Degenerate `SearchConfig` HNSW values (`m < 2`, `m_max0 < m`, `ef == 0`) | Clamped in `HnswConfig::from_search_config` (`m.max(2)`, `m_max0.max(m)`, `ef_*.max(1)`); default mapping verified by `test_from_search_config_applies_default_parameters`. |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| `sqlite_derived_index_health` now returns an additional `hnsw_checkpoints` entry | Callers asserting an exact list length or fixed index order in `derived_indexes` could fail | Added explicit tests in `src/storage/sqlite_backend/health/tests.rs` and validated full test suite | `bash docs/harness/bin/sensors.sh` (full canonical gate) |
| Potential rebase conflict with open PR `#297` (`perf/hybrid-scan-latency`) | Both touch `benches/search.rs` and `src/search/mod.rs` | Keep this branch isolated; rebase after `#297` decision if needed | Documented for operator before PR/merge |
| `docs/harness/progress.md` intentionally not modified | Avoids pushing `progress.md` over the 150-line budget (currently 146 lines) and avoids merge conflicts with `#295`/`#297` | Recorded here in the Review Canvas; live-state update happens upon integration | `doctor.sh` verifies budget and structural checks |
| Benchmark runtime uses `model = 'tfidf'` instead of `'bench-tfidf'` | Scripts comparing historical bench rows by model name would see `'tfidf'` | Aligns with actual `TfIdfEmbedder::model_name()` runtime behavior | Verified in `benches/search.rs` and smoke bench report |

## Decision

Proceed to full `sensors.sh` verification and independent read-only external review.

Reason: Changes preserve public query signatures, fix silent config/checkpoint metric bugs, expose real HNSW checkpoint health, and add real HNSW benchmark measurements without altering canonical SQLite memory invariants or production data paths.
