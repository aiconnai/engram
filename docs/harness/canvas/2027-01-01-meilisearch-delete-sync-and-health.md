# Review Canvas: meilisearch-delete-sync-and-health

Date: 2027-01-01
Owner: engram-agent (for human operator review)
Scope: Reconcile orphan/deleted/expired memories from SQLite into the Meilisearch mirror during full and incremental sync, offload blocking Meilisearch SDK calls from async tasks, and verify Meilisearch health against real SQLite live counts instead of fabricating equality.

## Trigger

| Trigger | Evidence |
|---|---|
| >200 non-generated lines changed | `67209574`: 5 files, `+804/-22` (including 532-line offline Axum integration test suite `tests/meilisearch_sync_health_tests.rs`). |
| MCP tool surface / handler behavior | Updates `meilisearch_status` in `src/mcp/handlers/misc/meilisearch.rs` to verify health against SQLite live count and include `derived_indexes`. |
| Sync & derived-index health behavior | Modifies `MeilisearchBackend`, `MeilisearchIndexer` (`run_full_sync`, `run_incremental_sync`, `health_check`), and `health.rs`. |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Fabricate `source_count == num_docs` inside standalone `MeilisearchBackend::health_check()` | Rejected | Masks missing/orphaned documents and reports false `Healthy` even when the mirror diverges from SQLite. |
| Provide `health_check_against_sqlite(live_count)` and mark standalone `health_check()` with `source_verified = "false"` / `drift_unknown = "true"` | Accepted | Preserves `StorageBackend::health_check` trait signature while preventing fabricated parity claims. |
| Add a live Meilisearch container requirement for tests | Rejected | Introduces flaky network/Docker dependency into CI and offline lanes. |
| Build an in-process Axum mock Meilisearch server in `tests/meilisearch_sync_health_tests.rs` | Accepted | Exercises real `meilisearch-sdk 0.32` HTTP serialization, task polling, pagination, delete batching, and health responses deterministically offline. |
| Call blocking `self.meilisearch.index_memories`/`delete_memory_ids` directly inside async functions | Rejected | Can starve or panic Tokio runtime threads when `meilisearch_sdk` uses an internal `rt.block_on`. |
| Wrap blocking Meilisearch and SQLite calls in `tokio::task::spawn_blocking` | Accepted | Keeps async sync tasks safe under multi-threaded and current-thread Tokio runtimes. |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| `list_indexed_ids` | `O(M)` paginated by `MEILISEARCH_ID_BATCH_SIZE = 1000` | `O(M)` (`Vec<MemoryId>`) | Full-sync reconciliation only; fetches only the `id` field. |
| `delete_memory_ids` | `O(D)` batched by `1000` | `O(1)` extra per batch | Deletes soft-deleted, expired, and orphan IDs via batch endpoint. |
| `run_incremental_sync` delete query | `O(D_since + E_expired)` SQLite query | `O(D_since + E_expired)` (`HashSet<MemoryId>`) | Uses 1-second overlap (`last_sync.saturating_sub(1)`) to avoid skipping same-second updates/deletes. |
| `meilisearch_status` MCP handler | `O(1)` SQLite `COUNT(*)` + Meilisearch stats call | `O(1)` | Diagnostic handler only; never runs on core memory read/write path. |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| Soft-delete (`valid_to` set via RFC3339 or SQLite `datetime('now')`) vs TTL expiry (`expires_at <= now`) with 1-second timestamp overlap | All SQLite `valid_to` / `expires_at` comparisons normalized with `datetime(...)`; covered by `incremental_sync_removes_soft_deleted_memory_from_search`, `incremental_sync_propagates_sqlite_datetime_now_soft_delete`, and `expired_daily_memory_is_removed_by_incremental_and_full_sync` in `tests/meilisearch_sync_health_tests.rs`. |
| Meilisearch `wait_for_task` returns `Ok(Task::Failed { .. })` | `ensure_task_succeeded` rejects non-`Succeeded` tasks in `index_memory`, `index_memories`, `delete_memory`, and `delete_memory_ids`; covered by `failed_delete_task_returns_error_and_preserves_watermark_for_retry` (including sleep past 1s overlap window). |
| Orphan documents present in Meilisearch after direct SQLite removal | `run_full_sync` calls `list_indexed_ids` before reading live SQLite IDs to avoid deleting concurrently indexed documents; covered by `full_sync_removes_orphan_documents_missing_from_sqlite`. |
| Standalone `MeilisearchBackend::health_check()` and drift reporting | `health.healthy` is derived from all `derived_indexes` being `Healthy` (with `error` populated on `Unavailable`/`Degraded`/`Backlogged`); SQLite-backed checks label `verification_mode = "count_parity"`; isolated checks set `source_verified = "false"` / `drift_unknown = "true"`. |
| `DocumentIdRow::parse_id` accepting integer or string IDs | `parse_id` handles both JSON integer and numeric string forms safely without panics. |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Feature-gated code (`#[cfg(feature = "meilisearch")]`) breaking default build or `CI_REQUIRED_FEATURES` build | Compile or clippy failure depending on feature flags | Verify both `sensors.sh` (includes `meilisearch`) and default-feature `cargo clippy` | Run both checks explicitly in Step 3 |
| Timestamp format mismatch between SQLite `valid_to` / `expires_at` strings and `chrono::Utc::now().to_rfc3339()` | Could miss soft-deleted/expired rows in SQLite string comparisons | Fixed by normalizing comparisons with `datetime(...)` in `meilisearch_indexer.rs` and `mcp/handlers/misc/meilisearch.rs` | Covered by `incremental_sync_propagates_sqlite_datetime_now_soft_delete` |
| `meilisearch_status` response adds `derived_indexes` and changes `health_error` fallback | Existing MCP clients ignoring unknown keys stay compatible; strict JSON snapshots would see the extra key | Keeps existing keys (`configured`, `reachable`, `index_stats`, `healthy`, `health_error`) intact | `sensors.sh` runs MCP reference check + protocol tests |
| `docs/harness/progress.md` intentionally not modified | Avoids pushing `progress.md` over the 150-line budget (currently 146 lines) and avoids merge conflicts with `#295`/`#297` | Recorded here in the Review Canvas; live-state update happens upon integration | `doctor.sh` verifies budget and structural checks |

## Decision

Proceed to full `sensors.sh` verification, default-feature parity check, and independent read-only external review.

Reason: Eliminates silent mirror staleness on deletes/expiries and stops fabricating Meilisearch parity in health checks, with deterministic offline integration tests and zero overlap with open PRs `#295` and `#297`.
