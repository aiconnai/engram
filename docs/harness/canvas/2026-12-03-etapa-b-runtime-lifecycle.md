# Review Canvas: etapa-b-runtime-lifecycle

Date: 2026-12-03
Owner: Ronaldo + Antigravity agent
Scope: Acquire `StorageLock` before `Storage::open` in `engram-server` and mutating `engram-cli` workflows (`V-06` / `I-01` / `I-08`), supervise background daemons and `TransportMode::Both` HTTP shutdown (`V-07`), close the HNSW commit-observer-checkpoint window (`V-08`), surface HNSW checkpoint errors (`V-09`), enforce `(model, dimensions, metric)` vector-space identity (`V-10`), and harden `engram-pdf-worker` subprocess environment isolation and concurrency (`SCHEMA_VERSION = 49` unchanged).

## Trigger

| Trigger | Evidence |
|---|---|
| Touches `src/storage/lock.rs`, `src/search/{mod.rs,hnsw_sync.rs}`, `src/mcp/http_transport/`, `src/intelligence/pdf_worker.rs`, `src/bin/server.rs`, and `src/bin/cli/main.rs` (>200 non-generated lines) | `docs/harness/GATES.md` ("Review Canvas Requirement": storage, search/index lifecycle, MCP transport, >200 non-generated lines) |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Acquire `StorageLock` on canonicalized parent `<canonical_parent>/<db_file>.lock` (`0o700` missing dirs, `0o600` `O_NOFOLLOW \| O_CLOEXEC`) BEFORE `Storage::open` in `engram-server` and mutating/watch `engram-cli` commands, while keeping read-only CLI commands unlocked | **Accepted** | Eliminates pre-lock SQLite creation/migration races (`V-06`), handles relative `..` and symlink aliases identically to `Storage::open`, and preserves non-disruptive read-only diagnostics (`maintenance status`, `list`, `search`). |
| Lock all `engram-cli` read-only commands behind `StorageLock` | **Rejected** | Breaks live diagnostics (`engram-cli maintenance status --json`, `stats`, `search`) while `engram-server` is running; SQLite WAL already supports concurrent read-only readers safely. |
| Introduce `BackgroundSupervisor` (`ShutdownToken` with `AtomicBool` + `Condvar` + `tokio::sync::watch` + `WorkerDoneGuard` completion tracking) across all `engram-server` daemons and `TransportMode::Both` HTTP transport, retaining `StorageLock` via `mem::forget` if any local writer exceeds the `5s` drain deadline | **Accepted** | Wakes sleeping periodic daemons (`3600s` intervals) and `axum` HTTP graceful shutdown immediately on `stdio` EOF or `SIGINT`/`SIGTERM`, fixes the latent `tokio::spawn` panic in `dream-phase` under synchronous `main()`, and mechanically enforces `I-08` (never releasing `StorageLock` while a local writer thread remains alive). |
| Close `V-08` + `V-10` via `HnswMutationGate` around drain batches plus `warmup_hnsw_for_model` (`(model, dimensions, metric)` verification and lightweight missing-live-ID backfill without reading non-missing BLOBs) and `checkpoint_hnsw_logged` (`V-09`) | **Accepted** | Guarantees zero omitted vectors even if a crash/checkpoint occurred between SQLite commit and in-memory observer execution, isolates equal-dimension models (`384d` `tfidf` vs `all-MiniLM-L6-v2`) and metrics (`Cosine` vs `DotProduct`), and keeps normal checkpoint warmup $O(N_{\text{ids}})$ in metadata without decoding existing vector BLOBs. |
| Clear parent environment (`env_clear()` + `LLVM_PROFILE_FILE=/dev/null`) and bound concurrent `engram-pdf-worker` spawns (`MAX_CONCURRENT_PDF_WORKERS = 4`) | **Accepted** | Prevents parent API keys/cloud secrets from leaking into untrusted PDF parser child processes, preserves `cargo-llvm-cov` compatibility under `RLIMIT_FSIZE = 0`, and caps worst-case concurrent PDF worker RSS. |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| MCP request dispatch (`stdio` / `HTTP`) | $O(0)$ (unchanged) | $O(0)$ | Supervision, lock ordering, and HNSW warmup/checkpoint run only at startup, periodic maintenance ticks, and shutdown. |
| `warmup_hnsw_for_model` (checkpoint hit) | Checkpoint restore + $O(\Delta)$ catch-up + 1 integer-ID scan ($8\text{ B}/\text{row}$) | `HashSet` lookup inside existing `HnswIndex` ($O(1)$ per live ID) | Reads vector BLOBs only for rows newer than checkpoint or missing from `hnsw.contains(&id)`. |
| `engram-pdf-worker` spawn | $O(1)$ mutex + condvar permit acquisition | At most `4` concurrent worker processes | Excess concurrent callers wait up to remaining `WALL_TIMEOUT` (`5s`) instead of spawning unbounded children. |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| `StorageLock::acquire` on non-existent nested path with `..` alias (`nested/../nested/db`) before `Storage::open` | `v06_server_acquires_storage_lock_before_creating_or_migrating_database` in `tests/runtime_lifecycle_tests.rs` |
| Live `engram-server` holding `StorageLock` while `engram-cli maintenance status --json` (allowed) vs `maintenance compact --apply` (refused) runs | `v06_cli_mutating_maintenance_respects_storage_lock_while_readonly_status_remains_allowed` in `tests/runtime_lifecycle_tests.rs` |
| `TransportMode::Both` with `3600s` daemon intervals receiving `stdio` EOF | `v07_transport_both_stdio_eof_triggers_coordinated_http_and_daemon_shutdown` verifies `< 4s` clean exit, `"Coordinated runtime shutdown complete"`, and `StorageLock` release |
| Embedding committed to SQLite before `checkpoint.created_at` without `observer` mirroring into HNSW | `v08_vector_committed_before_checkpoint_without_observer_is_recovered_on_restart` in `src/search/hnsw_sync.rs` |
| Corrupt HNSW checkpoint BLOB in SQLite or failing `hnsw_checkpoints` write | `v09_corrupt_checkpoint_blob_and_failed_checkpoint_write_are_observable_and_recoverable` in `src/search/hnsw_sync.rs` |
| Same-dimension (`4d` / `384d`) embedding model switch (`tfidf` vs `all-MiniLM-L6-v2`) or metric switch (`Cosine` vs `DotProduct`) | `v10_warmup_isolates_same_dimension_models_and_rejects_metric_mismatch` in `src/search/hnsw_sync.rs` |
| Parent secret env vars (`OPENAI_API_KEY`, etc.) and concurrent PDF extraction bursts | `build_worker_command_clears_parent_secrets_and_sets_llvm_profile_sink` and `pdf_worker_semaphore_enforces_concurrency_cap_and_releases_on_drop` in `src/intelligence/pdf_worker/tests.rs` |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Existing callers of `warmup_hnsw_from_db`, `serve_http`, `sync_hnsw_logged`, or `checkpoint_hnsw_to_db` | Compile or contract baseline failure | Keep all existing public signatures intact; add `warmup_hnsw_for_model`, `reconcile_hnsw_for_model`, `sync_hnsw_for_model_logged`, `checkpoint_hnsw_logged`, and `serve_http_with_shutdown` additively | `scripts/check-advertised-contracts.py` + full test suite |
| Coverage CI (`cargo-llvm-cov`) killing `engram-pdf-worker` with `SIGXFSZ` after `env_clear()` | `exit 153` in CI Coverage job | Explicitly set `LLVM_PROFILE_FILE=/dev/null` after `command.env_clear()` (matching `tests/pdf_worker.rs`) | `tests/pdf_worker.rs` + `intelligence::pdf_worker::tests` |
| Hung local writer thread outliving `SHUTDOWN_DRAIN_TIMEOUT` | Premature `StorageLock` drop could race a new server process (`I-08`) | Track `mutates_local_storage` per supervised worker; if any local writer fails to finish before deadline, skip final checkpoint and `std::mem::forget(storage_lock)` until OS process exit | `BackgroundSupervisor::shutdown_and_drain` in `src/bin/server.rs` |

## Decision

Proceed / split / block: **Proceed**

Reason: Establishes single-owner storage lifecycle, deterministic supervised shutdown, and recoverable model-scoped HNSW checkpoints (`V-06`..`V-10`) without schema changes (`SCHEMA_VERSION = 49`) or breaking public APIs.
