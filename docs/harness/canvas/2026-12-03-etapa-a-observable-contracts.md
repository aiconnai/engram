# Review Canvas: etapa-a-observable-contracts

Date: 2026-12-03
Owner: Ronaldo + Antigravity agent
Scope: Fix `engram-watcher` MCP `tools/call` contract, response confirmation, and bounded backpressure (`V-01`..`V-05`), formalize and implement `ADR-06` offline `SyncDirection::Bidirectional` + `force` (`V-13`, `V-14`), and document sync/authorization boundaries without changing `SCHEMA_VERSION = 49` or public Rust types.

## Trigger

| Trigger | Evidence |
|---|---|
| Touches `src/sync/` (`worker.rs`, `cloud.rs`, `cloud_backend.rs`) and `src/bin/watcher.rs` (>200 lines including integration tests) | `docs/harness/GATES.md` ("Review Canvas Requirement": sync, watcher/MCP client boundary, >200 non-generated lines) |

## Approaches Considered

| Approach | Decision | Reason |
|---|---|---|
| Route watcher events through `POST /v1/mcp` using canonical `"method": "tools/call"` (`memory_create`), validate JSON-RPC `id`, `error`, `ToolCallResult.isError`, and positive memory `id`, and bound queue by items (`1024`) + UTF-8 bytes (`16 MiB`) with RAII `Drop` accounting | **Accepted** | Eliminates 100% silent `-32601` loss and false-success logging while preserving best-effort non-blocking producer semantics and preventing OOM under downstream outages. |
| Add SQLite durable outbox to `engram-watcher` | **Rejected** | Changes the documented best-effort watcher contract (`ADR-08`) and adds local disk contention without product requirement. |
| Implement `SyncDirection::Bidirectional` via `mtime` comparison | **Rejected** | Clock skew cannot distinguish ancestry from independent divergence, and `VACUUM INTO` / atomic rename timestamps do not prove common lineage (`v1.0` §5.2). |
| Fail closed on live DBs in `Bidirectional`, propagate remote errors, and converge offline snapshots using SHA-256 + conditional `ETag` against an owner-only atomic baseline sidecar (`.{db}.engram-sync-baseline`, `0600`) with `force=true` required on divergence | **Accepted** | Honors `INVARIANTS.md` #27 (G1 POSIX lock safety), requires zero SQLite schema migration (`SCHEMA_VERSION = 49` unchanged), preserves public Rust signatures, and makes every `V-13`/`V-14` state transition deterministic. |

## Hot Path Complexity

| Path | Time impact | Space impact | Notes |
|---|---|---|---|
| Watcher producer `try_enqueue` | $O(1)$ atomic CAS + `mpsc::Sender::try_send` | Bounded `<= 1,024` items and `<= 16 MiB` payload bytes | Never blocks synchronous `notify` FS callback thread; rate-limits drop warnings to powers of two. |
| Watcher consumer `MemorySender::send` | 1 HTTP POST + bounded (`<= 1 MiB`) JSON parse | `<= 1 MiB` response buffer | Identical network round-trip count to baseline, now actually executing `memory_create` and verifying domain result. |
| `SyncDirection::Bidirectional` (offline) | 1 `HEAD` + 1 `GET` + SHA-256 of local & remote + conditional `PUT` or atomic `rename` | Proportional to DB snapshot size (same order as existing `CloudStorage::upload` / `download`) | Reuses validated remote `ETag` on push (`condition_override`), avoiding a duplicate `ensure_remote_object_is_replaceable` `GET` round-trip. |

## Edge Cases

| Edge case | Verification plan |
|---|---|
| `HTTP 200 OK` wrapping JSON-RPC `-32601`, `-32001`, or `ToolCallResult { isError: true }` (e.g. anonymous loopback `ReadOnly` rejecting write to `"watcher"`) | `v02_watcher_does_not_claim_success_when_unauthorized_or_rejected` (real `engram-server` + `engram-watcher` binaries) + `v02_v03_sender_validates_jsonrpc_error_tool_is_error_id_and_malformed_body` |
| Queue full vs byte budget exhausted vs consumer aborted mid-flight during shutdown | `v04_bounded_queue_enforces_item_and_byte_caps_and_releases_bytes_on_drop` and `v05_shutdown_drains_fast_work_and_aborts_stalled_work_without_byte_leak` |
| `Bidirectional` invoked against the worker's own live open SQLite database | `v13_bidirectional_refuses_live_database` verifies refusal and remote preservation |
| Two-way divergence or unlinked existing local + remote databases (`force=false` vs `force=true`) | `v13_v14_bidirectional_detects_divergence_and_unlinked_conflict_unless_forced` |
| Worker restart between remote advance and next `Bidirectional` run; remote decryption/format rejection | `v14_bidirectional_preserves_baseline_across_worker_restart_and_fails_closed_on_remote_error` |

## Breakage Risk

| Risk | Impact | Mitigation | Verification |
|---|---|---|---|
| Public Rust API or CLI/MCP inventory drift | CI `check-advertised-contracts.py` failure | Keep `SyncDirection`, `SyncWorker::sync`, `CloudStorage::upload`/`download`, and `WatcherConfig` public signatures unchanged; new helpers are `pub(super)` / binary-private | `scripts/check-advertised-contracts.py` + `sensors.sh` |
| Baseline sidecar symlink clobber or world-readable permissions | Local file tampering / metadata disclosure | Check `symlink_metadata` before read/write, create temp file with `create_new(true)` and Unix mode `0o600`, `sync_all()`, and atomic `rename` | Unit & integration tests in `src/sync/cloud_tests_failure.rs` |
| Anonymous loopback watcher deployments without `--http-api-key` | Watcher now logs explicit rejection instead of silently claiming success while losing events | Support both `config.api_key` and `ENGRAM_HTTP_API_KEY` env var in `engram-watcher`, and document auth requirements in ADR & `AI_GUIDE.md` | `v01` (with key) + `v02` (without key) integration tests |

## Decision

Proceed / split / block: **Proceed**

Reason: Fixes confirmed silent data-loss/false-success defects (`5.1`, `5.2`, `5.5`) within a focused diff while keeping Etapa B (`StorageLock`, daemon shutdown supervisor, HNSW checkpoint barrier & model identity) cleanly separated for the next PR.
