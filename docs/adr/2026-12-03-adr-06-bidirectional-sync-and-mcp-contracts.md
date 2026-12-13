# ADR-SYNC-20261203-1: Observable MCP Watcher Delivery, Bounded Queue, and Offline Bidirectional Sync (ADR-02 / ADR-06 / ADR-08)

- **Status**: Accepted (`2026-12-03`, owner decision `A3` + Etapa A)
- **Baseline**: `engram-core 0.24.1` (`SCHEMA_VERSION = 49`, `d3f5a6be51094249a0c48278931d849172b2abb0`)
- **Affected modules**: `src/bin/watcher.rs`, `src/sync/worker.rs`, `src/sync/cloud.rs`, `src/sync/cloud_backend.rs`

## Context

Static and empirical inspection of `engram-core 0.24.1` identified three observable contract mismatches:

1. **Watcher MCP wire mismatch and masked failure (`I-01`, `V-01`..`V-03`)**:
   `engram-watcher` posted JSON-RPC `"method": "memory_create"` to `POST /v1/mcp` and logged `"Memory created successfully"` whenever `resp.status().is_success()` held. Because `/v1/mcp` routes tool invocations through `"method": "tools/call"` and wraps JSON-RPC `-32601` and `ToolCallResult { isError: true }` inside `HTTP 200 OK`, every watcher event failed without creating a memory while reporting success.
2. **Unbounded watcher event queue (`I-12`, `V-04`, `V-05`)**:
   `engram-watcher` used `tokio::sync::mpsc::unbounded_channel` in front of a serial `10s`-timeout HTTP consumer, allowing unbounded memory growth during downstream outages.
3. **`SyncDirection::Bidirectional` and `force` contract gap (`ADR-06`, `V-13`, `V-14`)**:
   `SyncWorker::do_sync` ignored `_force: bool`, discarded `cloud.metadata()` and local `mtime`, and executed `push_database` in both `Ok` and `Err` branches—even when remote held newer data, when remote failed transiently, or when both installations had diverged independently.

## Decisions

### 1. Canonical MCP `tools/call` + Domain Confirmation (`ADR-02`)

- `engram-watcher` sends `"method": "tools/call"` with `params = { "name": "memory_create", "arguments": { ... } }` and `Bearer` authentication (`config.api_key` or `ENGRAM_HTTP_API_KEY`).
- Success is recorded **only** when HTTP status is `200 OK`, response payload is `<= 1 MiB`, `jsonrpc == "2.0"`, `response.id` equals the monotonic `request_id`, `response.error` is absent, `ToolCallResult.isError != Some(true)`, and the returned JSON text contains a positive integer `id` without `"error"`.

### 2. Best-Effort Bounded Queue with RAII Byte Accounting (`ADR-08`)

- Watcher delivery remains **best-effort** (no local durability outbox added as a side effect).
- Producers enqueue non-blockingly (`try_send`) onto a bounded channel (`1,024` items and `16 MiB` UTF-8 payload budget). Each `QueuedEvent` releases its reserved byte count in `Drop`, preventing accounting leaks when items are consumed, rejected, or aborted after the `500 ms` shutdown drain window.

### 3. Offline Baseline-Verified `SyncDirection::Bidirectional` + `force` (`ADR-06`, `ADR-07`)

Cloud operations are separated explicitly by guarantee:

| Capability | Contract |
|---|---|
| Live snapshot backup (`SyncDirection::Push` on open DB) | Consistent `VACUUM INTO` copy uploaded with conditional `If-None-Match` / `If-Match` (`ETag`). |
| Offline snapshot restore (`SyncDirection::Pull`) | Refuses live databases and hot `-wal`/`-shm`/`-journal` sidecars (`INVARIANTS.md` #27); validates encryption/plaintext format; installs via `fsync` + atomic `rename`. |
| Offline snapshot convergence (`SyncDirection::Bidirectional`) | Single-object convergence across offline snapshots using a verified sync baseline (`sha256` + `ETag`) stored in worker memory and atomically in owner-only `.{db}.engram-sync-baseline` (`0600`, symlinks refused). Not a row-level multi-writer merge. |
| Incremental WAL recovery (`wal_replication` / `wal_recovery`) | Separate explicit subsystem operating on offline staging files with `ReplayLimits` (`64 GiB` / `100M` pages). |

For `SyncDirection::Bidirectional(force)`:

1. **Live database**: Fails closed immediately (`refuse_live_database`), because bidirectional sync must be able to pull when remote advanced and replacing an open SQLite file violates `INVARIANTS.md` #27.
2. **Remote error / unreadable ciphertext (`V-14`)**: Propagates the error and records `sync_state.last_error`; never falls through to `push_database` and never advances the baseline on unconfirmed writes.
3. **Bootstrap**:
   - Local exists, remote absent (`404`) -> conditional `Push` (`If-None-Match: *`) + record baseline.
   - Local absent, remote exists -> validated `Pull` + record baseline.
   - Neither exists -> explicit error.
4. **Both exist**:
   - `local_sha256 == remote_sha256` -> converged (`0` bytes transferred; baseline refreshed).
   - Shared baseline exists and **only remote changed** -> validated `Pull` + update baseline.
   - Shared baseline exists and **only local changed** -> conditional `Push` (`If-Match: <observed_etag>`) + update baseline.
   - **Both changed since baseline** OR **no shared baseline exists** -> fails closed with a `bidirectional sync conflict` error when `force == false`; when `force == true`, resolves in favor of local via conditional `Push` (`If-Match: <observed_etag>`) and records the new baseline.

### 4. Authorization Guard Scope Clarification

- RFC 0010 permission-mode enforcement (`ENGRAM_PERMISSION_MODE` / principal mode in `src/mcp/permission.rs`) is an **opt-in** layer on top of transport principal authentication (`TransportPrincipal`).
- On HTTP (`/mcp`, `/v1/mcp`), unauthenticated loopback (`AnonymousLoopback`) is always confined to `ReadOnly` on workspace `"default"`; writing to `"watcher"` or any non-default workspace over HTTP requires an authenticated bearer principal (`--http-api-key` / `ENGRAM_HTTP_API_KEY` or stored token with write scope).
