# Changelog

All notable changes to Engram will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Older entries preserve historical release wording. Do not reuse benchmark,
competitor, package-version, or hosted-service language from this changelog as
public marketing copy without re-verifying it against current source, releases,
package registries, and dated external sources.

## [Unreleased]

### Changed

- Search computes the cosine query norm once per vector scan. BM25 now ranks IDs and scores before reading each finalist’s content and tags in the same SQLite snapshot.
- Vector search reads stored embeddings without copying them first and reuses one decoding buffer across rows. After the first vector, this saves two allocations per vector in exact scans and when scoring HNSW candidates. When SQLite statistics are stale, HNSW eligibility checks no longer rescan stored vectors for each memory, and the sample check no longer rescans memories for each sampled ID with the `tags.exists` filter. Other filters can still cause scans, depending on the available indexes and the plan SQLite chooses.
- Search normalizes original scores within the reranking window and rewards entity links only when a name or alias matches the query. Recalibrate absolute score thresholds. The retrieval filter `min_score` runs before reranking, so the returned score can be lower.
- Heuristic and multi-signal reranking reorder at most the first 100 hits and preserve the tail. Pages ending within the first 200 results share a candidate window. Deeper pages can shift as the window expands. For hybrid and semantic searches with the same filters and page size, only offset zero can adopt a similar query’s cached ordering. Later pages use the exact query while that listing remains cached.
- Python and TypeScript expose additional search options. Legacy federation helpers operate locally. Scope search honors explicit non-negative limits, rejects invalid limits and treats null or omission as unbounded.
- The six Python `federation_*` methods (`federation_add_peer`, `federation_remove_peer`, `federation_list_peers`, `federation_search`, `federation_share`, `federation_sync_status`) emit `DeprecationWarning` on each call. Code or tests run with `-W error` now fail there. Each message names the local MCP tool behind the method. The Python SDK has no public replacement methods, so filter the warning if you still need the call.
- On a cache miss, `memory_search` retrieves a window of at least 200 candidates even for small pages, and hybrid fusion requests twice that window from each of keyword and vector search. Tags and policies load in batches. Selective filters can route directly to exact vector search. Latency depends on filter selectivity and corpus size.
- Heuristic reranking divides non-negative retrieval scores by the best positive score in the window, preserving the relative gap between close matches. If any score is negative, the minimum becomes the zero point. One or two hits keep their order. Recheck absolute thresholds after upgrading.
- Entity matching recognizes unspaced CJK text and names inside dotted paths such as `.github/workflows` and `.env`. Names and aliases distinguish `.NET` from `net` even in phrases such as `.NET Core` and `net core`. A dot inside a compound such as `ASP.NET` remains a word separator.
- The search cache defaults to 64 MiB of estimated entry data and 1,000 entries, whichever limit is reached first. Oversized entries are skipped. Adopted semantic listings keep the source expiration time. Negative feedback discards all adopted variants of the same query in the specified workspace and blocks semantic reuse for those filters across page sizes until the source expires. Feedback still applies after writes or eviction remove a listing. Automatic cleanup preserves feedback. The cache tracks up to 1,024 adoptions and 1,024 rejections separately from the listing budget. Each full history keeps the records whose source listings expire last, including when feedback arrives late. When expiration times tie, the oldest registration is evicted first. An explicit full cache clear resets both.
- HNSW uses a bounded selectivity estimate to avoid graph searches unlikely to yield enough filtered candidates.
- DuckDB graph connections disable `common_subplan` to keep recursive traversal over attached SQLite tables working with DuckDB 1.5.6.
- Entity matching during reranking distinguishes `C++`, `C#` and `.NET` from the ordinary words `C` and `net`.
- Keyword search loads tags for its hits in batches instead of one query per hit.

### Fixed

- Failed query embeddings fall back to uncached keyword results. With `explain`, the response includes the degradation reason.
- Vector search loads content and tags for finalists in one snapshot and checks incomplete filtered HNSW results against exact search when candidates remain unexamined. With HNSW enabled, filters that leave few eligible memories go directly to exact search instead of through discarded HNSW rounds. Other filtered searches that fall back can still be slower than exact search alone. Before direct routing, a synthetic debug run with five eligible hits among 4,109 two-dimensional vectors had a median vector search time of 31.0 ms with HNSW plus fallback versus 0.13 ms for exact search alone. See the [test conditions](docs/harness/canvas/2026-12-21-search-sdk-fixes.md#selective-hnsw-fallback).
- Python `garden(dry_run=True)` and TypeScript `garden({ dryRun: true })` return the preview report instead of applying changes. Its shape differs from the maintenance result.

## [0.24.1] - 2026-12-19

Patch release over `v0.24.0` (`f4be2c401789917c0bb1d27469ac0d992d8d712d`) covering security advisories, `StorageLock` and runtime lifecycle hardening, watcher/sync/deduplication/decay/maintenance reliability, and `chrono`/`duckdb` feature hygiene. External registry publication (`crates.io`, PyPI, npm, Homebrew) remains a separate per-channel release-owner decision.

### Security

- **Wave 3A+3C `chrono`/`duckdb` feature hygiene and governed `RUSTSEC-2026-0543` renewal (`#291`, `2026-12-19`)** — Trimmed default `chrono` features (disabling no-op `oldtime` and `wasmbind`, removing `chrono`'s `js-sys`/`wasm-bindgen` dependency edges in `Cargo.lock` and `fuzz/Cargo.lock`) in `engram-core` and `engram-types`, removed the unused `chrono` feature from optional `duckdb`, and renewed the single governed `cargo-deny` exception for `RUSTSEC-2026-0543` (`patched = []`, `arrow-array` mandatory dependency) through `2027-03-19` (`advisory-db` `5b2b785`, `1662` advisories). No public Rust API change; `W3B` (`chrono -> jiff`, `v0.25.0`) remains deferred.
- **Deduplication (`#290`)** — Named agents need a write grant on the duplicate's stored scope (default `global`) or an ancestor. Stored tokens cannot borrow an `agent_id`. Unauthorized matches are neither disclosed nor merged. `memory_create` denies the call; exact-only `memory_create_batch` reports the denied item in `failed[]` and continues.
- **Global checkpoints (`#290`)** — `sync_state` requires access to all workspaces, even for your own checkpoint. Stored tokens cannot access another agent's checkpoint without system administration permission. `update_version` requires write permission.
- **`serde_json` advisory remediation (`RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`)** — Updated `serde_json` `1.0.149` → `1.0.157` in `Cargo.lock` and `fuzz/Cargo.lock` without adding advisory exceptions, closing `RawValue` map validation bypass (`RUSTSEC-2026-0649`) and untrusted `Value` parsing stack overflow (`RUSTSEC-2026-0650`).
- **Isolated `engram-pdf-worker` subprocess environment and bounded worker concurrency (`Etapa B`)** — `pdf_worker::build_worker_command` now clears inherited parent environment variables (`env_clear()` with `LLVM_PROFILE_FILE=/dev/null` for coverage builds) so API keys and cloud credentials never enter PDF parser child processes, and `extract_with_command` bounds concurrent worker subprocesses (`MAX_CONCURRENT_PDF_WORKERS = 4`) while creating missing `StorageLock` parent directories as `0700` and lock files with `0600` (`O_NOFOLLOW | O_CLOEXEC`).
- **Wave 2 ONNX tokenizer upgrade and `RUSTSEC-2024-0436` retirement (`#286`)** — Upgraded optional `tokenizers` `0.23.1` → `1.0.0-rc.5` (pure-Rust `normalizers`, `bpe`, `unigram`, `wordpiece`, `wordlevel`, `unicode-scripts`, and `regex`) in `onnx-embed` / `local-embeddings` (`canonicalize_file` + `from_json` preserving legacy `"1.0"` and canonical `"2.0"` HuggingFace `tokenizer.json` compatibility), removed `paste` (`1.0.15`), `macro_rules_attribute`, and C `onig`/`onig_sys` from `Cargo.lock`, emptied `.cargo/audit.toml` (`ignore = []`), retired `RUSTSEC-2024-0436` from `docs/security/advisory-exceptions.toml` (`2` → `1` governed record), and made `scripts/check-security-exceptions.py` fail closed if `paste` re-enters `Cargo.lock`.
- **Wave 1 PDF parser surface reduction and `RUSTSEC-2026-0192` retirement (`#285`)** — Upgraded `lopdf` `0.42.0` → `0.47.0` (`default-features = false`), removed `pdf-extract` and `ttf-parser` (`0.25.1`) plus six transitive font/PostScript parser crates from `Cargo.toml`/`Cargo.lock`, enforced a `64 MiB` per-stream decompression cap (`LoadOptions::with_max_decompressed_size` + `extract_text_with_limit`) alongside bounded PDF `/MediaBox` page-tree validation (direct, indirect, and inherited via `/Parent` with cycle and depth guards) in `document_ingest.rs`, retired the governed `RUSTSEC-2026-0192` exception (`3` → `2` records), and made `scripts/check-security-exceptions.py` fail closed if `ttf-parser` re-enters `Cargo.lock`.
- **Ed25519 / Curve25519 AVX-512 advisory remediation (`#285`, `RUSTSEC-2026-0620`)** — Upgraded optional `ed25519-dalek` `2.1` → `3.0.0` (`curve25519-dalek` `4.1.3` → `5.1.0`) in `snapshot` and `attestation`, preserving RFC 8032 deterministic 32-byte keys / 64-byte signatures and `ZeroizeOnDrop` on `SigningKey`.
- **Dependency advisory remediation (`#284`, `RUSTSEC-2026-0592`)** — Updated `url` `2.5.8` → `2.5.9` (`form_urlencoded` `1.2.2` → `1.2.3`) in `Cargo.lock` so `Url::origin()` and `url::quirks::origin()` no longer recurse unboundedly on nested `blob:` URLs.
- **Workspace-confined context-quality queries (`#282`)** — `detect_conflicts`, `find_near_duplicates`, and `generate_quality_report` now confine candidate pairing and report conflict/duplicate counts strictly to the target `workspace` (preventing cross-workspace tag-overlap or identical-text pairing and cross-workspace report count exposure).
- **Time-bounded `chrono` maintenance advisory exception (`#281`, `RUSTSEC-2026-0543`)** — Recorded a governed `cargo-deny` exception in `docs/security/advisory-exceptions.toml` and `deny.toml` through `2026-12-31` while upstream `chrono` / `jiff` / `time` migration and `duckdb`/`arrow` transitive paths are evaluated.

### Changed

- **Delta sync (`#290`)** — Apply each page idempotently and persist `to_version` with the replica, even for empty pages. Continue until the cursor stops advancing. Rebuild from a consistent snapshot after a restore, history gap, unrecoverable deletion ID or cursor ahead of the head. Fetching does not acknowledge a page. `sync_state` permits explicit rewinds within `0..=head`.
- **Decay (`#290`)** — `memory_decay` previews up to 500 candidates by default and refuses to apply more than 1,000. `memory_lifecycle_update` decay affects only the target ID. Both update policy scores, not lifecycle state.
- **Maintenance (`#290`)** — TTL, retention and garden deletions publish per-ID tombstones transactionally. Retention preview rolls back the same stages as apply. A tracked read can invalidate a garden plan by changing the access timestamp; retry explicitly after a conflict.
- **SDK canonical source directory metadata (`#280`)** — Updated `sdks/python/pyproject.toml` (`Repository = "https://github.com/aiconnai/engram/tree/main/sdks/python"`) and `sdks/typescript/package.json` (`repository.directory = "sdks/typescript"`) so `engram-client` `0.7.0` packages point directly to their canonical monorepo subdirectories.

### Fixed

- **Exclusive `StorageLock` ordering, supervised runtime shutdown, and model-scoped HNSW checkpoint recovery (`Etapa B`, `V-06`..`V-10`)** — `engram-server` and mutating/watch `engram-cli` commands (`maintenance compact/rebuild/queue-hygiene --apply`, `import markdown --confirm`, non-dry-run `snapshot load`, and `mine --watch`) now acquire `StorageLock` on the canonicalized database parent path before `Storage::open` creates or migrates SQLite while keeping read-only CLI commands unlocked; `engram-server` supervises background workers (`memory-cleanup`, `embedding-drain`, `compression-scheduler`, `dream-phase` without bare `tokio::spawn` panics, `cloud-sync`, `meili-indexer`, `websocket-server`, and `TransportMode::Both` HTTP via `serve_http_with_shutdown`) with bounded shutdown drain and `StorageLock` retention if a local writer stalls; and HNSW warmup/checkpointing now enforces `(model, dimensions, metric)` identity (`warmup_hnsw_for_model`), backfills pre-checkpoint SQLite vectors missed before observer insertion (`V-08`), guards drain-to-checkpoint quiescence, and logs/surfaces checkpoint persistence failures (`checkpoint_hnsw_logged`, `V-09`).
- **Observable MCP watcher delivery, bounded queue, and offline `Bidirectional` sync (`#287`, `ADR-02` / `ADR-06` / `ADR-08`)** — Fixed `engram-watcher` calling `POST /v1/mcp` with `"method": "memory_create"` (which returned JSON-RPC `-32601` inside `HTTP 200 OK` while logging false success) to send canonical `"method": "tools/call"` (`memory_create`) with `ENGRAM_HTTP_API_KEY` fallback and verify exact `id` correlation, absence of JSON-RPC `error` / `ToolCallResult.isError`, and positive created memory `id`; replaced `unbounded_channel` in `engram-watcher` with a non-blocking bounded queue (`1,024` items / `16 MiB` UTF-8 payload cap with RAII `Drop` byte accounting and rate-limited drop telemetry); and implemented `ADR-06` for `SyncDirection::Bidirectional` + `force` in `src/sync/worker.rs` (refusing live open SQLite databases per `INVARIANTS.md` #27, propagating remote errors without falling through to push, converging offline snapshots via SHA-256 + conditional `ETag` against an atomic `0600` baseline sidecar, and rejecting unlinked or two-way divergence unless `force=true`).
- **Context-quality SQL aligned with `SCHEMA_VERSION = 49` and normal soft-delete bookkeeping (`#282`)** — Fixed `detect_conflicts`, `find_near_duplicates`, `find_semantic_duplicates`, and `generate_quality_report` queries that referenced legacy `deleted_at` and `tags` columns (breaking `quality_report`, `quality_find_duplicates`, `quality_find_conflicts`, and `quality_resolve_conflict(resolution="delete_both")`), routed `detect_conflicts` reads through `get_memory_readonly` so conflict scans do not inflate `access_count`, routed `ResolutionType::DeleteBoth` through `delete_memory_if_active` (`valid_to`, `crossrefs` invalidation, `MemoryEventType::Deleted`, and `sync_state.pending_changes`), and stopped swallowing storage errors in `auto_consolidate::run_consolidation`.
- **Bulk archival bookkeeping parity (`#279`, `B-3`/`B-4`)** — Routed `retention.rs` (`max_memories`), `consolidation_offline.rs`, and `conflicts.rs` (`KeepA`/`KeepB`) bulk archival through `archive_memory_if_active` -> `update_memory_lifecycle_state`, recording `version + 1`, `memory_versions`, `MemoryEventType::Updated`, and `sync_state.pending_changes` without altering `engram-core`'s public Rust API.
- **Top-level `BEGIN IMMEDIATE` and commit-failure rollback guards (`#279`, `#282`)** — `SavepointGuard` (`consolidation_offline.rs`) and `ResetTxGuard` (`sync/worker.rs`) now issue `BEGIN IMMEDIATE` when `conn.is_autocommit()` is true (acquiring the SQLite write lock up front with `busy_timeout`) while preserving nested `SAVEPOINT` semantics inside outer transactions, and roll back cleanly if `COMMIT` or `RELEASE SAVEPOINT` fails.

## [0.24.0] - 2026-11-14

Published as the signed `v0.24.0` GitHub Release (commit `f4be2c401789917c0bb1d27469ac0d992d8d712d`, `2026-11-14`); closes security advisories `GHSA-8xxr-p5q8-c7cg` and `GHSA-6q7w-w273-gq6p`. Registry publication to `crates.io`, PyPI, npm, and Homebrew remains a separate decision.

### Security

- **`palace_visualize` saving is a filesystem write** — a call with `output_path` now requires `scoped_write` within `ENGRAM_EXPORT_BASE_DIR`, otherwise `maintenance`, like `memory_export_markdown`, and `permission_mode_status` exposes `output_path` in `write_flag_params`. Paths outside the export base are refused before any directory is created, `..` components are rejected unconditionally, active SQLite artifacts are refused both before directory creation and after parent canonicalization across CLI and MCP callers, symlinks and multi-link files (`nlink > 1`) are rejected, and outputs are published via an owner-only (`0600`) sibling temp file and atomic rename.
- **`GET /v1/events` is workspace-scoped for restricted principals** — a keyless (anonymous loopback) stream opened without `workspace` now receives `default` events only instead of every workspace's events and content previews.
- **Context assembly and graph expansion stay in scope** — `memory_build_context`, `memory_get_injection_prompt`, and `memory_prepare_context` normalize and authorize `workspace`, `workspaces`, and `filters.workspace` consistently with central MCP permission checks, keep restricted principals within their allowed workspace, advance `depth` 2–3 graph frontiers only through authorized in-scope memories, and filter `include_graph` `crossrefs` so foreign-workspace edges are never exposed.
- **Keyless HTTP and CORS align on `Host` and `Origin`** — without an API key, `/mcp`, `/v1/mcp` and `/v1/events` answer `403` to requests whose `Host` or `Origin` does not name this machine (DNS rebinding, cross-site requests). `ENGRAM_HTTP_ALLOWED_HOSTS` extends the `Host` allowlist; blank `ENGRAM_CORS_ORIGINS` normalizes to unset, empty comma tokens and empty `Origin` headers are rejected, and both `CorsLayer` preflight (`OPTIONS`) and keyless checks accept case-insensitive loopback `Origin` URIs (`localhost`, `127.0.0.1`, `[::1]`, any port) by default; see [MCP_AUTH](docs/MCP_AUTH.md).
- **Multimodal path confinement and handler scope guards (`A-5`, `A-6`, `A-7`, `Q-A`)** — `memory_search_by_image` requires `ENGRAM_MEDIA_BASE_DIR` in `read_only`/`scoped_write` modes (escalating to `maintenance` when unset or blank), all media path validators refuse active SQLite artifacts before canonicalization, `memory_digest` authorizes inner `context_build_bundle` calls, `harness_status` restricts `include_git` to unrestricted writers, and `memory_agent_status` scopes `total_memories` to the target workspace.
- **Bundled SQLite 3.54.1 (RUSTSEC-2026-0459, CVE-2026-119375)** — `rusqlite` 0.31 → 0.41.1 and `libsqlite3-sys` 0.28.0 → 0.39.1 in the root and `fuzz/` lockfiles. The previous bundled SQLite 3.45.0 could return uninitialized page-cache memory for a database opened with a `-wal` of a different page size. No schema, MCP or SDK change; `rusqlite` keeps the same feature surface (`cache` and `fallible_uint` are now explicit opt-ins).
- **Markdown filesystem import (RISK-0011)** — scoped writers require an administrator-configured root; unconfined reads require maintenance even during review. Bounded directory-relative reads reject links, special files and SQLite artifacts before opening regular files. Existing IDs are authorized by their stored workspace, cross-workspace ID overwrites against an explicit target `workspace` are rejected, and confirmed batches authorize/classify/apply within one transaction. Pre-commit failures roll back; completion uncertainty is explicit. See [compatibility notes](docs/migrations/v0.24.0-markdown-import-security.md).
- **Markdown filesystem export** — `memory_export_markdown` is a write operation: scoped writers need an administrator-configured `ENGRAM_EXPORT_BASE_DIR`; unconfined destinations require maintenance privileges. Linux/macOS directory-relative writes reject unsafe components, symlinks, hard links, active SQLite artifacts and directory ACLs, and publish private temporary files by atomic rename. Other platforms fail closed. See [compatibility notes](docs/migrations/v0.24.0-markdown-export-security.md).
- **Batch tools enforce per-item workspaces** — `memory_create_batch` and `memory_ingest_fact_batch` authorize every item's `workspace` (central check, gRPC pre-check and handlers), closing a cross-workspace write introduced by the search/auth hardening commit `e04d3307`. Batch item arrays are derived from the catalog schema and fail closed on unreadable nested `workspace` claims.
- **Resource subscriptions are principal-aware** — `resources/subscribe` and `resources/unsubscribe` apply the same workspace policy as `resources/read`.
- **`memory_search_suggest` is workspace-scoped** — restricted principals get spelling corrections built only from their own workspace vocabulary.
- **`permission_denial_for_mode` fails closed** for unknown tools.
- **One `tools/call` unwrap point** — HTTP and gRPC unwrap the envelope once and authorize the same bare arguments the dispatcher sees; `name`/`arguments` keys inside real tool arguments are no longer treated as an envelope. A caller's per-call `_permission_mode` self-restriction is still applied by the dispatcher, so its denial stays in the tool result (HTTP 200).
- **Log redaction (RISK-0002)** — sync/cloud, hooks, multimodal, `engram-server` HTTP/WebSocket transport startup errors, and the watcher (including its daemon) no longer log bucket/object keys, workspace and tool names, filesystem paths, `engram_url`, dry-run memory content, subprocess stderr or raw error text; errors are logged by class (`ENGRAM_LOG_ERROR_DETAIL=1` restores detail for debugging).
- **Cryptographic release-tag verification (`R3`)** — Added `scripts/verify-release-tag.sh` and `docs/releases/allowed-signers`, wired into `.github/workflows/sdk-release.yml` across `preflight`, `publish-python`, and `publish-npm` with anti-self-authorization and anti-ref-shadowing (materializing both verifier script and trust store from canonical `refs/remotes/origin/main` via `--end-of-options`), and hardened `scripts/sign-candidate-manifest.sh` option/PEM/leading-dash guards.
- **Lifecycle, policy, compression, and server hook authorization (`Unit 1`, `Unit 3`)** — Added 12 lifecycle/policy/compression by-ID tools (`memory_set_lifecycle`, `memory_lifecycle_update`, `memory_score`, `memory_promote`, `memory_explain`, `memory_reconcile_conflict`, `memory_promote_to_permanent`, `memory_boost`, `memory_set_expiration`, `memory_compress`, `memory_decompress`, `memory_compress_for_context`) to `ID_SCOPED_TOOLS` with in-transaction `ensure_memory_access` checks and single-ID `decay` scoping; `engram-server` lifecycle hooks now enforce `_permission_mode` / `ENGRAM_PERMISSION_MODE`, require `Permission::Write` on `ResourceType::Memory`, reject unauthorized fallback to `"default"`, and skip `PostToolUse` reinforcement on error responses.
- **Dependency advisories** — zip 9.0.5 and duckdb 1.10506.1 (RUSTSEC-2026-0367/0368/0369), tokio 1.53.3 (RUSTSEC-2026-0386), rustls-webpki 0.103.16, webpki-roots 1.0.11 and ctutils 0.4.6 (RUSTSEC-2026-0382/0381/0385), rustix 1.1.6 (RUSTSEC-2026-0486), quinn-proto 0.11.19 (RUSTSEC-2026-0523/0524), and quinn-udp 0.5.16 (RUSTSEC-2026-0538); crypto-bigint 0.5 removed from the graph (RUSTSEC-2026-0387) by not enabling `aws-sdk-s3/sigv4a`.

### Added

- **RFC 0009, 0010, and 0011 Implemented** — Promoted and wired MCP Contract Validation (`docs/rfcs/0009-mcp-contract-validation.md`), Permission Modes (`docs/rfcs/0010-permission-modes.md`), and Deterministic Model Routing (`docs/rfcs/0011-model-routing.md`, `governance/models.toml`, `scripts/select-model.py`).
- **MCP Error Normalizer (`G-6`, `G-7`, `G-10`)** — Added `src/mcp/error_normalizer.rs` and upgraded `context/blocks.rs`, `compression.rs`, `dream.rs`, `memory_crud/read_update_delete.rs`, and `search.rs` so wrong-typed `id`/`limit`/`offset` parameters and domain errors emit RFC 0006 structured `ToolError` payloads (`invalid_params`, `memory_not_found`, `validation_error`).
- **Zero-Drift Python & TypeScript SDKs (`v0.7.0`, `G-2`, `G-4`, `G-5`)** — Aligned all Python and TypeScript SDK resource methods with the MCP server tool registry, routed `resources/*` calls over JSON-RPC (`_rpc_call` / `rpcCall`), ratcheted `docs/quality/sdk-contract-drift-baseline.json` from 161 entries down to `0` (`known_drift: []`), and added TypeScript `isError: true` structured `EngramError(message, code, details)` plus `timeout`/`connection_error` parity.
- **Server Lifecycle Hooks & Cloud Sync Worker (`#237`, `C6`)** — Wired `SessionStartHandler`, `PostToolUseHandler`, and `SyncWorker::start_background` into `engram-server` startup and shutdown lifecycle.

### Changed

- Search (from `e04d3307`): catalog default `limit` is 20, `offset` and `include_archived` are accepted, `SearchOptions.offset` is public, and `memory_search_by_identity` / `memory_session_search` are read-only. Python and TypeScript SDKs default `search` to limit 20 and accept `offset` (Python also `include_archived`).
- **HNSW is opt-in** — `hnsw_enabled` defaults to `false` until the benchmark required by RFC 0003 exists; enable it with `ENGRAM_HNSW_ENABLED` / `--hnsw-enabled`. When off, no index is built at startup or maintained on writes. HNSW widening stops after two empty hydration rounds.
- Snapshot loader reads archive entry names from the central directory and rejects undecodable names.
- DuckDB bundled engine 1.4.4 → 1.5.6; `sqlite-vec` is a dev-dependency (benchmarks only).
- CI pins cargo-audit 0.22.0 and cargo-outdated 0.19.0 (`--locked`); the TypeScript live lane uses Node 24; the docs job runs the public-claims, advertised-contracts and release-version checks.
- `bump-version.py` verifies lockfiles and `__version__` and adds a read-only `--release-plan` mode.
- Miri smoke uses 256 deterministic Unicode oracle cases; native tests retain all 20,000 cases and the explicit adversarial matrix runs in both modes.
- **Breaking cache-clear response:** `memory_cache_clear` now returns `{success, entries_cleared}` for global, explicit-workspace and principal-bound calls. Consumers reading `cleared`, `scope` or `workspace` must migrate; `search_cache_clear` keeps its existing response. See the [migration guide](docs/migrations/v0.24.0-cache-clear.md).
- **Workspace-scoped `media_assets` schema migration `v49` (`#235`)** — Rebuilt `media_assets` with composite `PRIMARY KEY (workspace, file_hash)` and `idx_media_assets_workspace_memory` so identical media bytes ingested in different workspaces remain strictly isolated.
- **Bounded multimodal media reads (`#236`)** — Enforced `MAX_MEDIA_FILE_BYTES = 50 MiB` (`open_bounded_media_file` + `Read::take`) before hashing or reading media files in `src/storage/media_ops.rs` and `src/mcp/handlers/multimodal.rs`.
- **Cloud sync supply chain & atomic snapshot upload (`#239`, `#240`, `G1`)** — Upgraded `aws-sdk-s3` (`1.129.0`), `aws-config` (`1.8.15`), and `rustls` (`0.23.46`), removing `RUSTSEC-2026-0253`, `RUSTSEC-2026-0346`, and `RUSTSEC-2026-0349` from the default/cloud dependency graph; isolated `CloudStorage::upload` snapshots into unique sibling tempfiles (`Invariante #27`).
- **SQLite read-path & entity extraction performance (`P1`, `G1`)** — Sampled `sqlite3_total_changes64` around `Storage::with_connection` to skip redundant `-wal`/`-shm` `lstat` syscalls when no writes occurred (`memory_get/by_id` `15.18 µs`), added concurrent `with_read_connection` Criterion benchmarks (`readers_readonly_8` `2.94 ms`, 226× faster than write-serialized `readers_8`), and optimized `EntityExtractor` (`entity_extractor_new` `1.82 ns`, `extract_mixed` `4.50 µs`, 4.75× faster).
- **WAL replay/recovery hardening (C2)** — Replay validates every frame before touching the target: a 64 GiB byte budget (`ReplayLimits`, injectable via the new `*_with_limits` variants), page caps, the SQLite WAL checksum chain, salts and ordering. Recovery stages to an owner-only (0600) file beside the target and replaces the target atomically only after fsync and `integrity_check`. Rust API: new public fields `WalDelta::chain_seed` and `WalDeltaPack::chain` (both `#[serde(default)]`) and a new `WalReplicationError::ReplayBudgetExceeded` variant. Struct literals and exhaustive matches need updating. **Fail-closed:** delta packs created before this change have no chain context and are refused at replay. Uncompressed packs are now subject to the 64 MiB per-pack decode cap.
- **Storage concurrency (C2)** — Each migration step runs in its own `BEGIN IMMEDIATE` transaction with a version recheck, so concurrent opens no longer double-apply steps and a failed step is rolled back. `Storage::with_transaction` now uses IMMEDIATE transactions, so a writer waits up to `busy_timeout` instead of failing with "database is locked". A database whose schema version is newer than this build's `SCHEMA_VERSION` is still refused without changes (now pinned by a regression test).
- **Workspace authorization for restricted principals (C1)** — Restricted principals (anonymous loopback HTTP/gRPC and namespaced tokens) are refused, with `permission_denied` and `details.reason = "tool_not_workspace_scoped"`, on the 65 by-ID tools that take no `workspace` parameter (for example `memory_related`, `memory_traverse`, `graph_query`, `memory_get_full`), which previously ran unscoped. Tool-catalog metadata tools such as `discover_tools` stay allowed. stdio and keyed HTTP clients are unaffected. Memory IDs are authorized against the persisted row's workspace.
- **Unknown tools under a restricted permission mode (C1)** — Calling an unknown tool name when the principal or environment permission mode is below `admin` now returns `permission_denied` (admin required) instead of `tool_not_found`.
- **Bounded time inputs (C3, Q2F)** — `session_index.ttl_days` must be within `0..=36500` (negative values used to fall back to 24 h and now return an error). Second- and day-based TTL, age and lookback inputs (`context_record_artifact` `ttl_seconds`/`stale_after_seconds`, `memory_boost` `duration_seconds`, `memory_archive_old` `max_age_days`, `memory_get_working_memory` `since_minutes`, `memory_set_expiration`) are bounded to about 100 years and rejected with an error instead of panicking. A natural-language lookback out of range applies no date filter and sets `ignored_date_filter`.
- **Byte-bounded truncation (C3)** — Text truncation is char-boundary safe and bounded in bytes: session chunk truncation (`truncate_with_marker`) now guarantees `len() <= max_chars` in bytes, so multibyte text keeps fewer characters than before.
- **`replication_recover` on a live database (G1)** — When the source is the active database, recovery restores the latest state only (from a `VACUUM INTO` snapshot); frame- or time-based point-in-time recovery from the live database is refused. Copy the database first if PITR is needed.
- **`memory_ingest_media` retry dedup (C6)** — Re-ingesting the same file bytes in the same (normalized) workspace returns the existing live memory with `deduplicated: true` and ignores the retry's content, tags and importance; deleted memories are not revived. With schema `v49` (`#235`), `media_assets` is scoped by `(workspace, file_hash)`.
- **`defer_embedding = true` enqueues (C7)** — Every producer (MCP `memory_create`, CLI create and interactive create, snapshot load, dream promotion) now enqueues a background embedding job; previously such memories were never embedded while health reported Healthy. With `false`, the memory is embedded right after commit and no stale pending job is left behind. `rebuild_derived_indexes` repairs memories flagged as pending without a job row.
- **Storage errors are surfaced (Q2F)** — `delete_crossref` returns statement errors instead of `Ok`, and `list_memories` / `memory_list` fail with an error naming the undecodable row id (`undecodable memory row (id N)`) instead of silently omitting it.
- **`engram-cli mcp install` (Q2F, final fixes)** — Refuses to overwrite a client config that is not a strict-JSON object (or whose `mcpServers` is not an object) unless `--force` is given, keeps every backup under a unique name (an identical backup is reused), writes atomically (temp file + rename), and exits non-zero if any target fails. The temp file and backups carry the config's permission bits (0600 for a new config), and a symlinked config is written through to its target so the link survives.
- **Breaking Markdown import safe review-mode default (`C1`, RFC 0004)** — `engram-cli import markdown`, Rust `ImportOptions::default()`, Python `client.vault.vault_import()`, and TypeScript `client.vault.import()` now default to non-mutating review/dry-run mode (`confirm=false`), matching the MCP `memory_import_markdown` contract (which now also reports `"dry_run": !confirm`). Pass `--confirm` (CLI) or `confirm=True` / `{ confirm: true }` (Rust/SDKs) to apply changes (`--dry-run` remains accepted on the CLI as a deprecated alias).
- **Retention policy validation & enforcement (PR review, `Unit 3`)** — `retention_policy_set` validates `max_age_days`, `compress_after_days` and `auto_delete_after_days` within `1..=36500`, `max_memories > 0`, `compress_max_importance` in `0.0..=1.0`, `compress_min_access >= 0`, and valid `MemoryType` names in `exclude_types`, while preserving existing `compress_max_importance` / `compress_min_access` on partial updates. `retention_policy_apply` enforces `max_age_days`, scopes `compress_after_days` strictly to the policy's workspace, honors `exclude_types` across all stages, and skips legacy out-of-range rows without blocking other workspaces.
- **AAAK `lossless` round trip (PR review)** — `lossless` compression is verified on every call: when dictionary substitution would not decompress to the exact input (text that already contains shorthands such as `w/` or `e.g.`, word forms the dictionary cannot restore, surrounding whitespace), the input is stored unchanged under a new `[AAAK:v1:verbatim]` header, which `decompress` returns as-is.
- **Multimodal output capture (PR review)** — A read error on `ffprobe`/`ffmpeg` output, or a reader that does not finish, now fails the call with `<bin> <stream> capture failed: ...` instead of returning empty or silently truncated output.
- **Observability (O1)** — HTTP responses carry an `x-request-id` header (a caller-supplied value is echoed only if it is 1-64 chars of `[A-Za-z0-9._-]`). `mcp_success_total` no longer counts JSON-RPC errors or `isError` tool results returned with HTTP 200. Logs carry error classes instead of error text, paths or panic payloads unless `ENGRAM_LOG_ERROR_DETAIL=1` is set; the gRPC transport no longer returns the handler panic payload in its `Internal` status message.

### Fixed

- **`memory_consolidate_batch` no longer reports merges it never made** — consolidation only proposes actions, but `dry_run=false` (and the auto-consolidation scheduler) returned `duplicate_merged`/`conflict_resolved` actions as if applied, recorded the run as non-dry, and emitted `consolidation` enrichment events with status `completed`. Every report is now a dry run, the response adds `applied: false` and a `note`, no enrichment events are emitted, and the scheduler logs proposals. Actually applying merges is not implemented yet.
- **`memory_embedding_migrate` no longer fakes a migration** — without `dry_run` it computed embeddings, discarded them, relabelled `embedding_model` to `target_model`, swallowed errors and returned `success: true`. It now returns an error and changes nothing; `dry_run=true` still counts affected memories and reports storage errors instead of `0`. Use `memory_rebuild_embeddings` to queue re-embedding with the active model. Both Python `embedding_migrate(dry_run=True, target_model=...)` and TypeScript `admin.embeddingMigrate({ dryRun: true, targetModel })` expose the count mode and raise/throw `EngramError` when `dry_run` is omitted or `false`; the TypeScript SDK declares `engines.node >= 22.12.0` to match its test/type toolchain.
- Markdown entity grouping safely encodes internal tags (`session:`, `category:`, `file:`, etc.) and reserved names instead of rejecting the workspace. Export uses POSIX fsync with one final strong flush per device, avoiding repeated macOS device flushes; public Markdown wrappers propagate structured errors.
- Markdown export excludes expired memories and ineligible references, reads data/relations in one snapshot, propagates decode/query errors, sorts ties deterministically and marks incoming relations explicitly. No success is reported for an incomplete batch; atomicity is per file.
- `memory_cache_clear` returns `{success, entries_cleared}` for every scope.
- `permission_mode_status` reports write-flag escalation (`write_flag_params`, `required_mode_with_write_flags`, `allowed_with_write_flags`).
- Harness: `check-live-state.sh` requires the newest PASS review while the active task has none and matches review versions by exact slug; `harness-risk-register.sh` allocates ids past RISK-0008 and validates under Psych 4.
- The HNSW index is reconciled with SQLite (expiry, supersede, merge, GC, content rewrites) on drain/cleanup cycles and compacts tombstones live; warmup no longer replays stale vectors or checkpointed deleted ids.
- Deleted (single, cascade, batch) and content-edited memories are removed from the in-memory HNSW index, saving the index no longer persists removed vectors, and HNSW semantic search widens its bounded candidate fetch so `limit` holds after filtering.
- `dream_consolidation_status` and `dream_insights` were documented as always available but require `dream-phase`; tool feature gating now has a single source (`catalog::required_features`).
- `CrossEncoderReranker` returns an explicit "not implemented" error instead of fabricating scores, and model routing no longer reports the placeholder as operational.
- SDK release workflow no longer hardcodes `v0.22.0` / `0.5.0`: it derives the core tag and SDK versions from the manifests and re-checks them after environment approval; `sdks/typescript/package-lock.json` synced to 0.7.0.
- SDK artifact metadata maps the npm registry channel to TypeScript compatibility and excludes its own output on retries, so generation works for both channels and is repeatable.
- Quality-candidate scripts no longer use empty `except` blocks; the Rust risk inventory parser returns one tuple shape.
- Hierarchical scope trees now attach children to their direct parents, preserving sibling branches and orphan roots; previously every stored scope could be returned as a separate root.
- **PDF worker coverage profile under `RLIMIT_FSIZE = 0`** — Integration tests now spawn `engram-pdf-worker` with `LLVM_PROFILE_FILE=/dev/null` so coverage-instrumented builds do not fail with `SIGXFSZ` on exit.
- **macOS `SQLITE_READONLY` (`1544`) `-shm` race retry (`#238`)** — `Storage::with_connection` and `Storage::with_read_connection` now retry transient `SQLITE_READONLY` (`1544`) errors when concurrent readers open `-shm` in WAL mode on macOS.
- **SQLite artifact permission hardening dropped POSIX locks (G1)** — Restricting permissions on the database, WAL and SHM files used open/close on the live files, which drops the process's POSIX locks and could lose WAL frames. Permissions are now set by path (`fchmodat` without following symlinks), and caller-controlled paths that resolve to the active database are refused.
- **Unicode and hex panics & mutation-loop termination (`C3`, `R1`)** — Search compaction, context grouping, gardening, compression budget checks and attestation hex parsing no longer panic on multibyte text or short hex input; `src/text_util.rs` delegates UTF-8 boundary search to stdlib methods and uses slice-head destructuring in `LowercaseIndex::find_window`, eliminating all four `cargo-mutants` timeout loops.
- **Offline consolidation, document ingest, storage, and sync hardening (`S1`, `Units 1–5`)** — Fixed `OfflineConsolidator` RFC3339 cutoff/timestamp formatting, added read-only `dry_run` preview to `memory_consolidate`, wrapped per-group consolidation in SQL `SAVEPOINT`s, attached the `'consolidated'` tag on archive, and excluded `transcript_chunk` / expired / soft-deleted / empty-word-set rows. Fixed `DocumentIngestor` character-based word-boundary chunking with high overlap, Markdown block/GFM table extraction, intra-document chunk deduplication, and split-UTF-8 `BoundedPdfText` buffering. Clamped `StoragePool::new(":memory:", N)` to 1 connection, prevented integer overflow in `Storage::compact` free-space checks, bounded/deduplicated `SyncWorker` `last_error` across crash loops, enforced active-DB inode guards on sync push/pull, added `TempDownloadGuard` in `CloudStorage`, retried `EINTR` in `multimodal/process.rs`, wired `realtime`/`meilisearch` into `engram-server`, and made harness `merge_gate_ci.py` fail closed (`CiRefusal`) on `GitError`.

### Removed

- S3 multi-region access point (SigV4a) signing.
- **Turso/libSQL backend (breaking Rust/build change)** — Completed the v0.24.0 sunset from [ADR-STORAGE-20260816-1](docs/adr/2026-08-16-turso-backend-deprecation-and-sunset.md). Removed the `turso` Cargo feature, optional `libsql` dependency, `storage::turso_backend` module, and `TursoBackend` / `TursoConfig` exports. Builds requesting `--features turso` and Rust imports of those types must change. SQLite WAL remains the canonical store, with optional S3/R2 backup sync through the existing `cloud` feature. The legacy backend had a separate schema runner; existing Turso databases are not automatically converted or guaranteed to open as Engram SQLite databases. See the [migration guide](docs/migrations/turso-sunset.md).

### Docs

- Public claims corrected: measured latency (FTS5 p50 3.2 ms, hybrid p50 250 ms at 100K×384d) instead of "sub-millisecond"; nonexistent model "native adapters" and unsourced competitor tool counts removed; gRPC and ONNX marked optional; tool counts are 301 catalog / 254 default build.
- RFC, ADR, plan and spec statuses record their implementation evidence; ROADMAP tool names corrected and cross-host federation marked not implemented.
- Shared decision-triage guide trimmed for publication.
- Optional server variables documented (`ENGRAM_CLEANUP_INTERVAL`, `ENGRAM_GRPC_BIND_ADDRESS`, `ENGRAM_WS_*`, `MEILISEARCH_*`); vector-search docs corrected (HNSW opt-in, sqlite-vec benchmarks only); Rust risk inventory regenerated without the removed Turso backend.

---

## [0.23.0] - 2026-08-19

### Added

- **RFC 0007: Dream Phase Memory Consolidation** — Background and on-demand sleep-time memory consolidation (`DreamResource`, `dream_run_now`, `dream_create_plan`, `dream_list_candidates`, `dream_evaluate_plan`, `dream_apply_plan`) with automated deduplication and decay scoring.
- **RFC 0008: Actionable Retrieval Digest (`memory_digest`)** — Structured memory synthesis section generator extracting top-salience decisions, active graph relations, and session next-actions with strict token budgeting.
- **MCP 2025-11-25 Dynamic Resource Subscriptions** — Full implementation of `resources/subscribe` and `resources/unsubscribe` RPC handlers, `ResourceSubscriptionManager`, and `notifications/resources/updated` / `notifications/resources/list_changed` events.
- **Streaming Response Protocol (Tier 3)** — Real-time multi-stage progress reporting (`ProgressReporterExt`, `CallbackProgressReporter`, `RealtimeEvent::progress`) for long-running retrieval operations.
- **Realtime SSE Streaming & EventsResource** — Server-Sent Events client in Python and TypeScript SDKs (`EventsResource`) supporting auto-reconnect, exponential backoff, sequence recovery (`Last-Event-ID`), and typed event streams.
- **In-Browser WebAssembly Engine (`engram-wasm`)** — Pure-Rust WebAssembly compilation for client-side BM25 scoring, 384-dimensional TF-IDF vector embeddings, Named Entity Recognition, and Graph shortest-path computation directly in the browser on GitHub Pages.
- **Google Antigravity Integration** — Official integration pattern and runnable hook in `examples/google-antigravity/` demonstrating cross-session memory and digest synthesis.
- **Automated Versioning Tooling (`scripts/bump-version.py`)** — Unified CLI tool for 5-plane decoupled version management, matrix refresh, and consistency validation.

### Changed

- **TypeScript SDK Modularization** — Modularized architecture (`client.ts`, `council.ts`, `errors.ts`, `resources/`, `types.ts`) with seamless backward-compatible re-exports in `index.ts`.
- **Advertised Contracts AST Inspector** — Upgraded `scripts/check-advertised-contracts.py` to inspect modular TypeScript SDK classes and interfaces without requiring a single monolithic file.
- **Default MCP tool surface** — Default `tools/list` advertises a curated ~15-tool Essential profile plus `discover_tools` instead of the full tool set. Hosts can configure `ENGRAM_TOOL_TIER=standard` or `ENGRAM_TOOL_TIER=all`.

---

## [0.22.0] - 2026-06-19


### Changed

- **0.22.0 release prep** — PR #90 cleanup is now reflected in release notes: SDK
  client API consistency (`filter_` handling, request IDs, lifecycle safety,
  and option parity) plus Cargo cleanup in `Cargo.toml`/`Cargo.lock` to keep
  feature-gated, API-facing behavior coherent after the 0.21.2 baseline.
- **AgentShield loop scaffold** — Added a bounded weekly/manual security scan
  loop with a repository skill, state handoff, local Make/just target, and
  explicit high-severity AgentShield gate.
- **Lifecycle hook contracts** — `PostToolUseHandler` now only reinforces
  explicit memory policy metadata and no longer exposes the unfinished
  `auto_memory` placeholder field; `Stop` dispatch now uses the exported
  `StopHandler`.
- **Public documentation claim hygiene** — Qualified hosted/cloud references,
  package-channel lag, schema snapshots, release guidance, and benchmark-style
  examples so public copy distinguishes verified facts from deployment patterns.

---

## [0.21.2] - 2026-06-16

### Changed

- **Release notes source** — GitHub Release bodies now come from the reviewed
  `CHANGELOG.md` section for the requested tag instead of GitHub-generated
  notes, preventing reruns from expanding old PR lists.
- **Release automation hygiene** — Release preflight now blocks existing tags
  unless `overwrite_assets=true` is explicitly requested, and Homebrew formula
  updates skip no-op commits while checking for the tap token up front.
- **Public claims hygiene** — README, roadmap, and release docs now use more
  conservative wording and document which public-use claims still need
  publication-time fact-checking.

---

## [0.21.1] - 2026-06-15

### Added

- **Consensus workflow skill (`memory_council`)** — Added MCP tool wiring and dispatch for
  `memory_council` plus SDK-level reusable wrappers in Python and TypeScript.
  - New MCP handler in `src/mcp/handlers/council.rs` for running prompts through
    llm-council and optional persistence as checkpoint memory.
  - New `CouncilSkill` helper in `sdks/python/engram_client/integrations/council.py`
    and `sdks/typescript/src/index.ts`, with `ask()` / `ask_with_persistence()`
    (`askWithPersistence()` in TS) APIs.
  - Documentation updates across root README, SDK READMEs, AI guide, and repo
    integration guide.

### Changed

- **MCP HTTP auth/rate-limit order** — Bearer authentication now runs before
  MCP request rate limiting. Unauthorized requests return `401` without
  consuming rate-limit tokens, which may shift rejected traffic from
  `mcp_rate_limited_total` to `mcp_unauthorized_total`.
- **Public documentation claim hygiene** — README, roadmap, and AI guide now use
  conservative wording for supported transports, strategy notes, schema version,
  and performance or competitor positioning.
- **Documentation organization** — Integration guides and benchmark result
  snapshots are organized under clearer public documentation paths.

### Fixed

- **Required GitHub checks for documentation PRs** — PR check routing now keeps
  required status contexts reportable even for docs-focused changes.

---

## [0.21.0] - 2026-05-10

### Added

- **Lifecycle hooks wired into the MCP server** (#11). `EngramHandler` now
  carries an `Option<Arc<HookManager>>` and fires `PostToolUse` after every
  `tools/call` dispatch (populating `tool_name` and `tool_output` in the hook
  context). `enable_hooks()` registers default handlers for `SessionStart`,
  `PostToolUse`, `Stop`, `SessionEnd`. Activated by `--features hooks`.
- **Dream Phase**: periodic background memory consolidation (#12).
  - New module `engram::dream` (feature `dream-phase`) with `run_once_workspace`,
    `run_once_all`, and `spawn_scheduler`.
  - CLI flag `--dream-interval-seconds` (env `ENGRAM_DREAM_INTERVAL`) on
    `engram-server`; 0 disables, > 0 spawns the scheduler.
  - MCP tool `dream_run_now` for manual trigger.
  - Migration v35: `dream_runs` history table.
  - Migration v36: `dream_locks` table with TTL-based advisory locking.
  - Digest emission: each successful workspace pass writes a
    `MemoryType::Summary` tagged `dream-digest`, `distillate` (ready for
    `SessionStart` hook injection).
  - `DreamLockGuard` (RAII) guarantees lock release on panic-unwind.
  - Scheduler uses `tokio::task::spawn_blocking` (runtime-agnostic).
- **`memory_smart_retrieve` MCP tool** (#13): intent-aware unified
  retrieval. Classifies the query (Lookup / Exploration / Context / Path)
  and routes to the matching combination of `memory_search`,
  `memory_related`, and `memory_get_project_context`, merging by memory id.
  Returns audit fields `intents_used` and `strategies_called`. Heuristic
  classifier supports English and Portuguese.
- **`engram::app_state::AppState`** in the lib as forward infrastructure
  for handler state migration.

### Fixed

- **Server binary now builds** (#14). The previously broken
  `src/bin/app_state.rs` (invalid `super::` paths, missing `fn main`) is
  promoted to `engram::app_state` and `src/bin/server.rs` no longer
  references the would-be sibling binary as a module. `cargo build`
  (default features) is clean.
- Feature-gated residual `crate::dream::*` references in
  `src/storage/queries.rs::insert_dream_run` and the MCP handler module so
  `cargo build` succeeds with **and** without `--features dream-phase`.

### Internal

- New Cargo features: `hooks` (lifecycle) and `dream-phase` (consolidation).
- New lib module: `engram::hooks` (feature-gated).
- New lib module: `engram::dream` (feature-gated).

---

## [0.20.0] - 2026-05-10

### Added

- **Lifecycle hooks module** (`src/hooks/`, feature: `hooks`) — `HookManager` with register/trigger dispatch and `LifecycleHook` enum (`SessionStart`, `UserPromptSubmit`, `PostToolUse`, `Stop`, `SessionEnd`). Handlers are currently stubs; MCP server wiring tracked in #11.
- **Advanced metadata filter syntax** (RML-932) — `AND`/`OR` combinators and comparison operators (`eq`, `neq`, `gt`, `gte`, `lt`, `lte`, `contains`, `not_contains`, `exists`) for `memory_list` and `memory_search`.
- **`discover_tools` meta-tool** (T2) — tiered tool filtering so harnesses can fetch only the surface they need; complements the new tool-tier annotations on every `ToolDef` (T1).
- **`session_land` handoff tool** (T3) + **`session-handoff` MCP prompt** (T4) — structured session handover between agents.
- **`memory_export_markdown` tool** (T5) — export memories as portable markdown.
- **`memory_build_context` enhancements** (T6) — `depth` and `timeframe` parameters.
- **`recent_activity` MCP tool** (T11) — surfaces recently changed memories for session restoration.
- Documentation for progressive discovery, session handoff, markdown export, and recent_activity (T12).

### Changed

- `misc.rs` decomposed into focused modules (T7–T10).

### Fixed

- Dockerfile updated to `rust:latest` for `edition2024` dependencies.
- `context_tests::include_types` assertion stabilized.
- Multimodal review findings from v0.19.0 addressed.
- RML-932 review findings on advanced metadata filters addressed.

### SDKs

- **Python SDK 0.5.0 (breaking)** — migrated from `httpx.Client` to `httpx.AsyncClient`. All 73 public methods are now `async def` and require `await`. `EngramError` is exported from the package root. JSON-RPC `id` is now a coroutine-safe counter (`itertools.count`). Optional-param guards normalized to `is not None`. Minimum Python bumped to **3.10**.
- **TypeScript SDK 0.5.0** — added typed response interfaces (`Memory`, `SearchResult`, `SearchResponse`, `Stats`); `federationShare` now calls the correct MCP tool (`memory_federation_share`); `checkAccess` honors the `permission` option; orphaned return-type lines fixed.

### Internal

- New `hooks` Cargo feature flag (default off).
- Rust benchmark suite documented with performance targets across all six suites (memory ops, search, traversal, community detection, entity extraction, MCP dispatch); `bench_memory_create` rewritten with proper `with_transaction` scoping and `black_box(&input)`; switched to `u32` rand to avoid `i64::MIN` panic.

---

## [0.19.0] - 2026-03-19

### Added

- **Multimodal Memory Types (Phase O)** — First-class support for image, audio, and video memories feature-gated under `--features multimodal`
  - `MemoryType::Image`, `MemoryType::Audio`, `MemoryType::Video` variants added to the type system
  - `is_multimodal()` method on `MemoryType` for quick type checks
  - `media_url: Option<String>` field on `Memory`, `CreateMemoryInput`, and `UpdateMemoryInput`
  - Schema migration v34: additive nullable `media_url TEXT` column + sparse index on `memories` table

- **CLIP Embedding Provider** (`src/embedding/clip.rs`, feature: `multimodal`)
  - `MultimodalEmbedder` trait extending `Embedder` with `embed_image_sync()` and `multimodal_provider_name()`
  - `ClipEmbedder` — description-mediated cross-modal embedder: image bytes → VisionProvider description → text embedding (no ONNX model required)
  - `create_clip_embedder()` factory function; env-key driven via `OPENAI_API_KEY`
  - `CLIP_PROVIDER_NAME` constant; registered in `create_embedder()` under the `"clip"` key

- **Cloud Media Sync** (`src/storage/image_storage.rs`, features: `multimodal` + `cloud`)
  - `sync_to_cloud(conn, config, dry_run)` — queries `media_assets` table, uploads local files to S3/R2, updates `file_path` to cloud URL
  - `MediaSyncReport` struct with `assets_examined`, `assets_uploaded`, `assets_failed`, `errors`, `dry_run` fields
  - `build_cloud_key(memory_id, file_hash, mime_type)` and `build_cloud_url()` helpers
  - `is_cloud_url()` guard to skip already-synced assets
  - `memory_sync_media` MCP tool — triggers cloud sync with optional `dry_run` parameter

- **Cross-Modal Image Search** (`src/mcp/handlers/multimodal.rs`, feature: `multimodal`)
  - `memory_search_by_image` MCP tool — find semantically similar memories given an image path
  - Automatic strategy selection: `clip` (CLIP embedding via vision description) or `description` (text fallback)
  - `strategy_used` field in response indicates which path was taken
  - Full reranking pipeline applied to results

### Changed

- `MemoryType` match arms in `src/search/rerank.rs` updated with `Image | Audio | Video` returning default relevance score `0.05`

### Schema

- **v34**: `ALTER TABLE memories ADD COLUMN media_url TEXT` (nullable, additive) + sparse index `idx_memories_media_url`

### MCP Tools Added

| Tool | Feature Gate | Description |
|------|-------------|-------------|
| `memory_search_by_image` | `multimodal` | Cross-modal similarity search from an image file |
| `memory_sync_media` | `multimodal` + `cloud` | Upload local media assets to S3/R2 cloud storage |

### Tests

- 797 tests passing (up from 787 in v0.18.0)
- New tests: multimodal memory type CRUD, media_url round-trip, CLIP embedder type checks, cloud key/URL helpers, sync dry-run, cross-modal search handler

---

## [0.18.0] - 2026-03-19

### Added

- **gRPC Transport (Phase N)** — tonic-based gRPC server alongside the existing stdio/HTTP transports
  - `proto/mcp.proto` — protobuf schema for MCP JSON-RPC; keeps params/results as JSON strings for stability as the 200+ tool catalogue evolves
  - `src/mcp/grpc_transport.rs` — `GrpcMcpService` implementing the generated `McpService` trait; bridges to `McpHandler`, bearer-token auth via gRPC metadata, server-streaming `Subscribe` RPC via `RealtimeManager`
  - `TransportMode::Grpc` variant added to the server CLI; new flags `--grpc-port` (env `ENGRAM_GRPC_PORT`, default `50051`) and `--grpc-api-key` (env `ENGRAM_GRPC_API_KEY`)
  - `build.rs` — compiles `proto/mcp.proto` with `tonic-build` only when the `grpc` feature is active, keeping default builds clean
  - Feature-gated: `--features grpc` (deps: `tonic 0.12`, `prost 0.13`, `tonic-build 0.12`)

### Usage

```bash
# gRPC transport only (default port 50051)
engram-server --transport grpc

# gRPC with custom port and auth
engram-server --transport grpc --grpc-port 50051 --grpc-api-key my-secret

# HTTP + gRPC simultaneously
engram-server --transport http --http-port 3100 &
engram-server --transport grpc --grpc-port 50051
```

### Tests

- 12 unit tests in `src/mcp/grpc_transport.rs` covering proto/handler conversion, auth, event-type parsing, and round-trip call
- 7 integration test scenarios in `tests/grpc_transport.rs`:
  - `initialize` returns server info
  - `tools/list` returns full tool catalogue
  - `memory_create` via `tools/call` returns ID
  - `memory_search` via `tools/call` returns results
  - Missing token returns `UNAUTHENTICATED`
  - Correct token succeeds
  - Unknown method returns `-32601` error response

### Feature Flags

| Feature | Description | New? |
|---------|-------------|------|
| `grpc` | gRPC transport (tonic 0.12 + prost 0.13) | Yes |

---

## [0.17.0] - 2026-03-19

### Added
- **Engram Watcher — Proactive Context Capture Daemon**
  - Separate binary `engram-watcher` for background monitoring of the developer's working environment
  - **File system watcher** (`src/watcher/fs_watcher.rs`) — monitors directories for file changes using the `notify` crate, debounced events (configurable, default 500ms), extension filtering, glob-based ignore patterns (.git, node_modules, target)
  - **Browser history watcher** (`src/watcher/browser.rs`) — polls Chrome, Firefox, and Safari history databases (SQLite), handles locked DBs via temp file copy, URL substring exclusion patterns
  - **Application focus watcher** (`src/watcher/app_focus.rs`) — tracks active window and attention time via platform-specific APIs, configurable minimum focus duration, app exclusion list
  - **TOML configuration** (`~/.config/engram/watcher.toml`) — per-watcher enable/disable, paths, intervals, exclusion patterns, engram-server URL and API key
  - **Daemon lifecycle** — graceful shutdown via Ctrl-C, `--dry-run` mode for testing without side effects, `--verbose` for debug logging
  - **HTTP transport** — communicates with engram-server via JSON-RPC 2.0 POST to `/v1/mcp`, bearer auth, 10s timeout, best-effort delivery (queue and retry when server unavailable)
  - **Privacy-first** — all processing local, no data leaves the machine except to the configured engram-server
  - Feature-gated: `--features watcher` (deps: `notify`, `toml`, `tempfile`, `reqwest`)

### Tests
- 8 integration tests in `tests/watcher_integration.rs` covering file creation/modification detection, extension filtering, ignore patterns, app focus tracking, config TOML round-trip, and memory content formatting
- 29 unit tests across watcher modules

---

## [0.16.0] - 2026-03-19

### Added
- **Phase L — Agent Portability & Knowledge Packaging**
  - Portable `.egm` snapshot format (ZIP archive with manifest, memories, entities, graph edges)
  - `SnapshotBuilder` with fluent API — filter by workspace, tags, date range, importance, memory types
  - `SnapshotLoader` with 4 load strategies: Merge, Replace, Isolate, Dry Run
  - AES-256-GCM encryption for encrypted snapshots
  - Ed25519 signing for tamper-evident snapshots
  - Provenance tracking: `snapshot_origin` and `snapshot_loaded_at` columns on loaded memories
- **Knowledge Attestation**
  - Append-only attestation chain with SHA-256 content hashing
  - `AttestationChain` — log, verify, and audit document ingestion
  - `MerkleTree` — generate and verify cryptographic proofs of individual records
  - Export formats: JSON, CSV, Merkle proof
  - Ed25519 optional signing of attestation records
- **7 new MCP tools** (feature-gated: `agent-portability`)
  - `snapshot_create` — build .egm archives with optional encryption/signing
  - `snapshot_load` — load archives with strategy selection
  - `snapshot_inspect` — read metadata without loading
  - `attestation_log` — record document ingestion with optional signing
  - `attestation_verify` — check if document has been attested
  - `attestation_chain_verify` — verify full chain integrity
  - `attestation_list` — list records with JSON/CSV/Merkle proof export
- **CLI subcommands** (feature-gated: `agent-portability`)
  - `engram-cli snapshot create/load/inspect`
  - `engram-cli attest log/verify/chain-verify/list`
- **Auto-attestation hooks** (best-effort, errors logged not propagated)
  - `memory_scan_project` — attests each discovered instruction file
  - `memory_ingest_document` — attests ingested documents
  - `snapshot_load` — attests loaded .egm archives

### Tests
- 10 integration tests in `tests/snapshot_attestation.rs` covering the full Phase L
  workflow: build, inspect, isolate load, provenance columns, attestation chain verify,
  encrypted wrong-key rejection, signed snapshot flag, list with filter, dry-run, and
  merge deduplication
- 38 unit tests across snapshot and attestation modules

---

## [0.15.0] - 2026-03-10

### Added (Endless Mode — O(N) Context Management)
- `memory_archive_tool_output`: Archives full tool outputs to memory, returns compressed ~500-token summary for active context. Transforms O(N²) context window scaling to O(N) by keeping summaries in working memory and full outputs in archive.
- `memory_get_archived_output`: Retrieves full archived tool output by ID for on-demand recall.
- `memory_get_working_memory`: Assembles all compressed tool observations for a session into a token-budgeted working memory block with archive references. Token budget now enforced across both observations and archive refs (P2 fix).
- `PostToolUse` Claude Code hook (`~/.claude/hooks/engram-endless-mode.sh`): automatic archiving after every Bash/Read/WebFetch/WebSearch tool use.

### Added (Claude-Mem Parity - Developer Experience)
- `memory_get_injection_prompt`: Assembles relevant memories into a ready-to-inject system prompt block with configurable token budget and proportional truncation
- `memory_search_compact` + `memory_expand`: Two-phase token-efficient retrieval — search returns id+title+tags only, expand fetches full content on demand
- `memory_get_public`: Returns memory with `<private>...</private>` sections stripped, safe for multi-agent sharing
- `memory_get`: Added `strip_private` parameter to optionally strip private content inline
- `memory_observe_tool_use`: Stores tool call observations as episodic memories with automatic compression for session continuity

### Fixed
- UTF-8 safe truncation: replaced all raw byte-slice truncations (`&s[..N]`) with `safe_truncate()` that walks back to a valid char boundary — prevents panics on emoji, CJK, and accented input in `memory_observe_tool_use`, `memory_get_injection_prompt`, `memory_archive_tool_output`, and `memory_get_working_memory`
- Token budget enforcement in `memory_get_working_memory`: archive refs are now counted against the budget before splitting the remainder across observations
- Clippy: fixed `items_after_test_module`, `manual_char_comparison`, and unused import

### Tests
- 7 unit tests for `safe_truncate` covering ASCII, multibyte emoji (😀), CJK (日), exact boundary, zero, empty, and within-limit cases
- 7 unit tests for `strip_private_content` covering all privacy filtering edge cases

---

## [0.14.0] - 2026-03-09

### Added

#### Phase M: DuckDB CQRS Graph Architecture
- **DuckDB OLAP Engine** — SQLite handles writes, DuckDB reads for analytical graph queries
  - `TemporalGraph` struct attaches to SQLite read-only via DuckDB's SQLite scanner
  - Graceful fallback: attempts SQL/PGQ (duckpgq) extension, works without it
  - `refresh()` re-attaches to pick up new SQLite writes
  - Feature-gated behind `duckdb-graph` flag (~50MB binary size impact)
- **Temporal Time-Travel** — query the knowledge graph at any historical point
  - `snapshot_at(scope, timestamp)` — edges valid at a specific moment
  - `graph_diff(scope, t1, t2)` — added/removed/changed edges between timestamps
  - `relationship_timeline(scope, from_id, to_id)` — full edit history of a relationship
- **Multi-Hop Path-Finding** — discover hidden connections across the graph
  - `find_connection(scope, start, end, max_hops)` — recursive CTE shortest path
  - `find_neighbors(scope, node, depth)` — all reachable nodes within N hops
  - Cycle prevention via path tracking
- **Hierarchical Scope Isolation** — `scope_path` for multi-tenant graph queries
  - Prefix-based matching (e.g., `global/mbras%` captures all sub-scopes)
  - Added to both SQLite temporal ops and DuckDB queries
  - `graph_entities` table for DuckDB property graph vertex mapping
- **3 MCP Tools:** `memory_graph_path`, `memory_temporal_snapshot`, `memory_scope_snapshot`
- **Schema v33:** `scope_path` column on `temporal_edges`, `graph_entities` table

### Changed
- Temporal edge operations now accept optional `scope_path` parameter (backward compatible)

---

## [0.13.0] - 2026-03-09

### Added

#### Phase L: Agent Portability & Knowledge Packaging
- **Engram Snapshots (.egm)** — portable knowledge package format
  - `SnapshotBuilder` with filters: workspace, tags, date range, importance, memory types
  - `SnapshotLoader` with 4 strategies: Merge (skip duplicates), Replace (clear first), Isolate (new workspace), Dry Run
  - ZIP archives containing: manifest.json, memories.json, entities.json, graph_edges.json, README.md
  - AES-256-GCM encryption for encrypted snapshots
  - Ed25519 signing for tamper detection
  - Provenance tracking via `snapshot_origin` and `snapshot_loaded_at` columns
  - MCP tools: `snapshot_create`, `snapshot_load`, `snapshot_inspect`
  - CLI: `engram-cli snapshot create|load|inspect`
- **Knowledge Attestation** — cryptographic proof of document ingestion
  - Blockchain-style chained records (SHA-256 hashing, Ed25519 optional signing)
  - Merkle tree proofs for selective verification
  - Chain verification detecting any tampered records
  - Export formats: JSON, CSV, Merkle proof
  - MCP tools: `attestation_log`, `attestation_verify`, `attestation_chain_verify`, `attestation_list`
  - CLI: `engram-cli attest log|verify|chain-verify|list`
- Feature flag: `agent-portability` (included in `full`)
- Schema v32: `snapshot_origin`/`snapshot_loaded_at` columns + `attestation_log` table
- 38 new tests (15 snapshot + 23 attestation)

### Fixed
- Clippy warnings: `single_match` in compression/evolution handlers, `map_or` → `is_some_and` in SSE

### Changed
- Expanded MCP tool surface for agent portability workflows
- Expanded test coverage for snapshot and attestation behavior

---

## [0.12.0] - 2026-03-09

### Added

#### Multi-Agent Memory Sharing
- **Scope-based access grants** — `scope_grants` table (schema v31) with agent-to-scope permission mapping (`read`, `write`, `admin`)
- **Ancestor-aware permission checks** — `check_scope_access()` traverses the scope hierarchy; an org-level grant satisfies user-level checks
- **Scope-filtered hybrid search** — `SearchOptions.scope_path` parameter filters BM25, semantic, and RRF results to the given scope and descendants
- MCP tools: `memory_grant_access`, `memory_revoke_access`, `memory_list_grants`, `memory_check_access`
- 14 new tests for scope grants

#### Advanced SSE (Resumable Streams)
- **Sequential event IDs** — `AtomicU64` counter stamps every SSE event with a monotonic `seq_id`
- **Ring buffer replay** — 500-event in-memory buffer enables reconnecting clients to catch up on missed events
- **`Last-Event-Id` support** — Standard HTTP header parsed on reconnect; missed events replayed as initial burst
- **Retry directive** — `retry: 3000` tells clients to reconnect after 3 seconds
- 18 new tests for SSE resumability

#### engram-wasm Crate
- **New `engram-wasm/` crate** — Pure-Rust algorithms compiled to WebAssembly via `wasm-bindgen`
- **Modules**: BM25 scoring, TF-IDF vectorization + cosine similarity, graph traversal (BFS, shortest path, connected components), Reciprocal Rank Fusion, regex-based entity extraction
- **JSON I/O** — All WASM exports accept/return JSON strings for easy JavaScript interop
- 54 tests

#### Cross-Host Federation
- **Federation client** (`src/federation/client.rs`) — HTTP client that calls remote engram servers via JSON-RPC 2.0
- **Federation manager** (`src/federation/manager.rs`) — Registry of remote peers with health checks, auto-reconnect, connection pooling
- **Federated search** (`src/federation/search.rs`) — Fan-out search across local + remote peers with RRF merge and configurable timeout
- **Federated share** — Push memories to remote peers via `memory_share` over HTTP
- MCP tools: `federation_add_peer`, `federation_remove_peer`, `federation_list_peers`, `federation_search`, `federation_share`, `federation_sync_status`
- Feature flag: `federation`
- 12 new tests

### Fixed
- **Turso runtime nesting** — Wrapped all 22 `block_on` calls with `tokio::task::block_in_place`; tests use `multi_thread` flavor
- **CI release workflow** — Added `workflow_dispatch` trigger, `RELEASE_VERSION` env var, `HOMEBREW_TAP_TOKEN` for cross-repo push
- **Doctest import path** — Fixed `SynthesisStrategy` import in `synthesis.rs`

### Changed
- Schema v31: `scope_grants` table
- Expanded test coverage across engram-core and engram-wasm

---

## [0.11.0] - 2026-03-09

### Added — Cognitive Evolution & Platform Excellence (Phases E-K)

This release implements two major roadmap rounds spanning 7 new phases, 46+ new MCP tools, and schema v17 → v30.

#### Phase E: Memory Compression & Consolidation (RML-1207..1211)

Feature flag: `compression`

- **Semantic Structured Compression** — SimpleMem-inspired 30x token reduction via filler removal, SVO extraction, and deduplication (`src/intelligence/compression_semantic.rs`)
- **Online Semantic Synthesis** — Intra-session dedup with Jaccard overlap detection (`src/intelligence/synthesis.rs`)
- **Sleep-time Consolidation** — LightMem-inspired offline batch consolidation (`src/intelligence/consolidation_offline.rs`)
- **Active Context Compression** — Token-budget aware adaptive compression (`src/intelligence/context_compression.rs`)
- MCP tools: `memory_compress`, `memory_decompress`, `memory_compress_for_context`, `memory_consolidate`, `memory_synthesis`

#### Phase F: Agentic Memory Evolution (RML-1212..1215)

Feature flag: `agentic-evolution`

- **Historical Memory Update** — A-Mem-inspired auto-update with contradiction/supplement detection (`src/intelligence/memory_update.rs`)
- **Retrieval Utility Scoring** — MemRL-inspired Q-value utility with temporal decay (`src/search/utility.rs`)
- **Emotional & Reflective Memory** — Rule-based sentiment analysis + reflection engine (`src/intelligence/emotional.rs`)
- MCP tools: `memory_detect_updates`, `memory_utility_score`, `memory_sentiment_analyze`, `memory_sentiment_timeline`, `memory_reflect`

#### Phase G: Advanced Graph Intelligence (RML-1216..1219)

Feature flag: `advanced-graph`

- **Graph Conflict Detection & Resolution** — contradiction, cycle, and orphan detection (`src/graph/conflicts.rs`)
- **Temporal Coactivation / Hebbian Learning** — "Neurons that fire together wire together" edge strengthening (`src/graph/coactivation.rs`)
- **Semantic Triplet Matching** — SPARQL-like SPO pattern matching with transitive inference (`src/graph/triplets.rs`)
- MCP tools: `memory_detect_conflicts`, `memory_resolve_conflict`, `memory_coactivation_report`, `memory_query_triplets`, `memory_add_knowledge`

#### Phase H: Autonomous Memory Agent (RML-1220..1223)

Feature flag: `autonomous-agent` (depends on compression + agentic-evolution + advanced-graph)

- **Proactive Memory Acquisition** — Gap detection + interest tracking (`src/intelligence/proactive.rs`)
- **Autonomous Pruning & Gardening** — 4-pass pipeline: dedup, compress, prune, link (`src/intelligence/gardening.rs`)
- **Memory Agent Loop** — Observe→decide→act tick-based agent (`src/intelligence/agent_loop.rs`)
- New binary: `engram-agent` (run/status/garden/suggest)
- MCP tools: `memory_agent_start`, `memory_agent_stop`, `memory_agent_status`, `memory_agent_metrics`, `memory_agent_configure`, `memory_garden`, `memory_garden_preview`, `memory_garden_undo`, `memory_suggest_acquisition`, `memory_proactive_scan`

#### Phase I: Retrieval Excellence (RML-1224..1231, RML-1242..1243)

Feature flags: `retrieval-excellence`, `ollama`, `cohere`, `voyage`, `onnx-embed`, `neural-rerank`

- **Multi-Provider Embeddings** — EmbeddingProvider trait + registry supporting Ollama, Cohere, Voyage AI, ONNX Runtime (`src/embedding/provider.rs`, `ollama.rs`, `cohere.rs`, `voyage.rs`, `onnx.rs`)
- **MMR Diversity-Aware Retrieval** — Maximal Marginal Relevance for result diversity (`src/search/mmr.rs`)
- **Semantic Query Cache** — Cosine-similarity DashMap cache with TTL and LRU (`src/search/semantic_cache.rs`)
- **Cross-Encoder Neural Reranking** — ONNX Runtime ms-marco-MiniLM reranker (`src/search/neural_rerank.rs`)
- **Search Explainability** — Per-result scoring breakdown with signal contributions (`src/search/explain.rs`)
- **Relevance Feedback Loop** — Useful/irrelevant signals with Laplace-smoothed boost (`src/search/feedback.rs`)
- MCP tools: `memory_cache_stats`, `memory_cache_clear`, `memory_embedding_providers`, `memory_embedding_migrate`, `memory_explain_search`, `memory_feedback`, `memory_feedback_stats`

#### Phase J: Context Engineering (RML-1225, RML-1232..1234)

Feature flag: `context-engineering`

- **Automatic Fact Extraction** — Rule-based SPO triple extraction with 80% compression target (`src/intelligence/fact_extraction.rs`)
- **Memory-Aware Prompt Construction** — 3 strategies (Greedy/Balanced/Recency) with token counting (`src/intelligence/context_builder.rs`)
- **Self-Editing Memory Blocks** — 3-tier blocks with edit log (`src/storage/memory_blocks.rs`)
- MCP tools: `memory_extract_facts`, `memory_list_facts`, `memory_fact_graph`, `memory_build_context`, `memory_prompt_template`, `memory_token_estimate`, `memory_block_get`, `memory_block_edit`, `memory_block_list`, `memory_block_create`

#### Phase K: Temporal Graph & Platform Maturity (RML-1226, RML-1235..1237)

Feature flag: `temporal-graph`

- **Temporal Knowledge Graph** — edges with validity periods, contradiction detection, snapshot-at-time (`src/graph/temporal.rs`)
- **Hierarchical Memory Scoping** — 5-level scope: Global > Org > User > Session > Agent (`src/storage/scoping.rs`)
- **Standardized Benchmark Suite** — LOCOMO, LongMemEval, MemBench frameworks (`src/bench/`)
- New binary: `engram-bench` (LOCOMO/LongMemEval/MemBench suites)
- MCP tools: `memory_temporal_create`, `memory_temporal_invalidate`, `memory_temporal_snapshot`, `memory_temporal_contradictions`, `memory_temporal_evolve`, `memory_scope_set`, `memory_scope_get`, `memory_scope_list`, `memory_scope_inherit`, `memory_scope_isolate`

### Changed

- Schema: v17 → v30 (14 additive migrations)
- Feature flags: 12 new (`compression`, `agentic-evolution`, `advanced-graph`, `autonomous-agent`, `retrieval-excellence`, `ollama`, `cohere`, `voyage`, `onnx-embed`, `neural-rerank`, `context-engineering`, `temporal-graph`)
- Binaries: 2 new (`engram-agent`, `engram-bench`)
- Expanded MCP tool surface across 7 phases
- Expanded test coverage across the new memory modules

---

## [0.8.1] - 2026-03-09

### Added — Reactive Infrastructure (Phase 11)

- **Emergent Graph** — Auto-generated semantic, temporal, and co-occurrence links with community detection
- **Document Ingestion** — Markdown and PDF ingestion with chunking and metadata
- Bumped from 0.7.0 with Round 1 infrastructure additions

---

## [0.7.0] - 2026-03-09

### Added

- **SSE event streaming** — `GET /v1/events` endpoint for real-time push notifications via Server-Sent Events
  - Subscribe to memory create/update/delete events over HTTP
  - Filter by `event_types` and `workspace` query parameters
  - Bearer token authentication, 30s keep-alive
  - Supports `Last-Event-Id` resume (future)
  - 17 unit tests
- **Agent registry** — Multi-agent federation foundation with namespace isolation
  - Schema v17: `agents` table with capabilities, namespaces, heartbeat, lifecycle status
  - 7 storage queries: register (upsert), deregister (soft delete), heartbeat, get, list, update capabilities, get by namespace
  - 6 MCP tools: `agent_register`, `agent_deregister`, `agent_heartbeat`, `agent_list`, `agent_get`, `agent_capabilities`
  - Namespace-based isolation for multi-tenant agent environments
  - 18 unit tests + 9 integration tests
- **MCP dispatch benchmark** — Criterion benchmark suite measuring dispatch latency for 5 representative tool paths
- **Benchmark baseline scripts** — `scripts/bench-baseline.sh` and `scripts/bench-compare.sh` for managing Criterion baselines

### Changed

- Schema: v16 → v17 (additive: `agents` table with indexes)
- `serve_http()` now accepts `Option<RealtimeManager>` for SSE support
- `RealtimeManager` always created in server (not gated on WebSocket port)
- Expanded MCP tool surface with agent registry tools

---

## [0.6.0] - 2026-03-09

### Added

- **MCP 2025-11-25 protocol upgrade** — Updated from 2024-11-05 to 2025-11-25 with backward compatibility
- **Tool annotations** — MCP tools classified with readOnlyHint, destructiveHint, idempotentHint per MCP spec
- **MCP Resources** — 5 resource URI templates: `engram://memory/{id}`, `engram://workspace/{name}`, `engram://workspace/{name}/memories`, `engram://stats`, `engram://entities`
- **MCP Prompts** — 4 guided workflow prompts: create-knowledge-base, daily-review, search-and-organize, seed-entity
- **Streamable HTTP transport** — Axum-based HTTP transport with `--transport http|stdio|both`, bearer token auth, CORS
- **Server modularization** — Extracted 6200-line server.rs into 11 domain handler modules
- **Semantic duplicate detection** — `memory_find_semantic_duplicates` MCP tool
  - Cosine similarity over embeddings for LLM-powered dedup
  - Configurable threshold, workspace scoping, bounded by limit
- **Procedural memory tracking** — Phase 1 complete
  - `memory_get_timeline`: query episodic memories by time range
  - `memory_get_procedures`: query procedural memories by trigger pattern/success rate
  - `memory_record_procedure_outcome`: increment success/failure counters
- **Retention policies** — automated memory lifecycle management
  - Schema v16: `retention_policies` table
  - 5 MCP tools: `retention_policy_set/get/list/delete/apply`
  - 3-phase apply: auto-compress → max memory enforcement → hard age limit
  - Background compression scheduler (configurable interval)
  - Dry-run mode for previewing policy effects
- **Python SDK** (`sdks/python/`) — `engram-client` 0.1.0 for PyPI
- **TypeScript SDK** (`sdks/typescript/`) — `engram-client` 0.1.0 for npm

### Changed

- MCP protocol: v2024-11-05 → v2025-11-25
- CI: Criterion benchmark tracking with regression alerts (15% PR threshold, 20% nightly)
- Schema: v15 → v16 (additive: `retention_policies` table)

---

## [0.5.0] - 2026-02-13

### Added - Meilisearch Integration (Phase 7)

All 10 planned phases (0-9) are now complete.

#### Phase 7: Meilisearch Backend (ENG-58)

**MeilisearchBackend** - Full `StorageBackend` implementation backed by Meilisearch:
- All 18 core trait methods implemented (CRUD, batch, search, tags, workspaces, stats)
- Meilisearch filter syntax for scope, workspace, tier, tags, lifecycle state
- Facet distribution for tag/workspace listing
- Configurable via `--meilisearch-url` and `--meilisearch-api-key` CLI args
- Feature-gated behind `--features meilisearch` (not in defaults)
- Graph operations intentionally unsupported (Meilisearch has no graph model)

**MeilisearchIndexer** - SQLite → Meilisearch sync engine:
- Full sync with paginated reads (100 items/batch)
- Incremental sync using `updated_at` timestamp tracking
- Configurable interval via `--meilisearch-sync-interval` (default: 60s)
- Background thread with automatic startup

**MCP Tools** (4 new, feature-gated):
- `meilisearch_search` - Search via Meilisearch backend directly
- `meilisearch_reindex` - Trigger full re-sync from SQLite
- `meilisearch_status` - Index stats and health check
- `meilisearch_config` - Current Meilisearch configuration

**Environment Variables:**
- `MEILISEARCH_URL` - Meilisearch server URL
- `MEILISEARCH_API_KEY` - API key (optional)
- `MEILISEARCH_INDEXER` - Enable background sync (default: false)
- `MEILISEARCH_SYNC_INTERVAL` - Sync interval in seconds (default: 60)

### Fixed
- `count_memories` now applies all filters (tags, type, metadata, scope, workspace, tier, archived, expired) instead of only workspace
- `metadata_value_to_param` visibility changed to `pub(crate)` for reuse in count query
- Resolved 20 clippy `await_holding_lock` warnings in Turso backend by switching to `tokio::sync::RwLock`

### Changed
- Published to crates.io as `engram-core` (lib name remains `engram` for API compatibility)
- Expanded MCP tool surface for Meilisearch support

## [0.4.0] - 2026-02-12

### Added - Salience & Context Quality (Phases 8-9)

This release adds intelligent memory prioritization through salience scoring and comprehensive context quality management.

#### Phase 8: Salience & Session Memory (ENG-66 to ENG-77)

**Salience Scoring** - Dynamic memory relevance based on multiple signals:
- `salience_get` - Get salience score with component breakdown (recency, frequency, importance, feedback)
- `salience_set_importance` - Set user importance score
- `salience_boost` - Boost memory salience temporarily/permanently
- `salience_demote` - Demote memory salience
- `salience_decay_run` - Run temporal decay, update lifecycle states (Active → Stale → Archived)
- `salience_stats` - Get salience distribution statistics
- `salience_history` - Get salience score history for a memory
- `salience_top` - Get top memories by salience score

**Salience Formula:**
```
Salience = (Recency * 0.3) + (Frequency * 0.2) + (Importance * 0.3) + (Feedback * 0.2)
```

**Session Context** - Conversation-scoped memory tracking:
- `session_context_create` - Create a new session context
- `session_context_add_memory` - Add memory to session with relevance score and role
- `session_context_remove_memory` - Remove memory from session
- `session_context_get` - Get session with linked memories
- `session_context_list` - List all sessions with filtering
- `session_context_search` - Search within a specific session
- `session_context_update_summary` - Update session summary
- `session_context_end` - End session context
- `session_context_export` - Export session for archival

**Schema v14:**
- `salience_history` table with component scores for trend tracking
- `session_memories` table with relevance scoring and context roles
- `sessions` table extended with `summary`, `context`, and `ended_at`

#### Phase 9: Context Quality (ENG-48 to ENG-66)

**Quality Scoring** - 5-component weighted quality assessment:
- `quality_score` - Get quality breakdown (clarity, completeness, freshness, consistency, source_trust)
- `quality_report` - Generate comprehensive workspace quality report
- `quality_improve` - Get actionable suggestions to improve quality

**Quality Formula:**
```
Quality = (Clarity * 0.25) + (Completeness * 0.20) + (Freshness * 0.20) + 
          (Consistency * 0.20) + (Source_Trust * 0.15)
```

**Near-Duplicate Detection** - Text similarity using character n-gram Jaccard index:
- `quality_find_duplicates` - Find near-duplicate memories above threshold
- `quality_get_duplicates` - Get pending duplicate candidates for review

**Conflict Detection** - Identify contradictions, staleness, and semantic overlaps:
- `quality_find_conflicts` - Detect conflicts for a memory
- `quality_get_conflicts` - Get unresolved conflicts
- `quality_resolve_conflict` - Resolve conflicts (keep_a, keep_b, merge, keep_both, delete_both, false_positive)

**Source Trust** - Credibility scoring by origin:
- `quality_source_trust` - Get/update trust score for source types
- Default trust: user (0.9) > seed (0.7) > extraction (0.6) > inference (0.5) > external (0.5)

**Schema v15:**
- `quality_score`, `validation_status` columns on memories
- `quality_history` table with component breakdown
- `memory_conflicts` table for contradiction tracking
- `source_trust_scores` table for credibility management
- `duplicate_candidates` table for deduplication cache

### Changed
- Schema version updated to v15
- 26 new MCP tools (17 Phase 8 + 9 Phase 9)

---

## [0.3.0] - 2026-01-30

### Added - Context Engineering Platform (Phases 1-5)

This release transforms Engram from a memory storage system into a **context engineering platform** with cognitive memory types, compression, observability, and lifecycle management.

#### Phase 1: Cognitive Memory Types (ENG-33)
- `memory_create_episodic` - Create event-based memories with temporal context
- `memory_create_procedural` - Create workflow/how-to pattern memories
- `memory_get_timeline` - Query memories by time range
- `memory_get_procedures` - List learned procedures
- New memory types: `Episodic`, `Procedural`, `Summary`, `Checkpoint`
- Schema fields: `event_time`, `event_duration_seconds`, `trigger_pattern`, `procedure_success_count`, `procedure_failure_count`, `summary_of_id`

#### Phase 2: Context Compression Engine (ENG-34)
- `memory_summarize` - Create summary from multiple memories
- `memory_soft_trim` - Trim content preserving head (60%) + tail (30%)
- `context_budget_check` - Check token usage against budget with tiktoken-rs
- `memory_get_full` - Get original content from summary memory
- `memory_archive_old` - Batch archive old low-importance memories
- Token counting with explicit error handling (no silent fallbacks)
- Support for GPT-4, GPT-4o, Claude model encodings

#### Phase 3: Langfuse Integration (ENG-35) - Feature-gated
Requires `--features langfuse` to compile.
- `langfuse_connect` - Configure Langfuse API credentials
- `langfuse_sync` - Background sync traces to memories (returns task_id)
- `langfuse_sync_status` - Check async task status
- `langfuse_extract_patterns` - Extract patterns without saving (preview mode)
- `memory_from_trace` - Create memory from specific trace ID
- Dedicated Tokio runtime for async Langfuse operations
- Pattern extraction: successful prompts, error patterns, user preferences, tool usage

#### Phase 4: Search Result Caching (ENG-36)
- `search_cache_stats` - Cache hit rate, entry count, current threshold
- `search_cache_clear` - Clear cache with optional workspace filter
- `search_cache_feedback` - Report positive/negative result quality
- Adaptive similarity threshold (0.85-0.98) based on feedback
- Embedding-based similarity lookup for semantically similar queries
- TTL-based expiration (default 5 minutes)
- Automatic invalidation on memory create/update/delete

#### Phase 5: Memory Lifecycle Management (ENG-37)
- `lifecycle_status` - Get active/stale/archived counts by workspace
- `lifecycle_run` - Trigger lifecycle cycle (dry_run supported)
- `memory_set_lifecycle` - Manually set lifecycle state
- `lifecycle_config` - Get/set lifecycle configuration
- Lifecycle states: `Active`, `Stale` (30 days), `Archived` (90 days)
- Archived memories excluded from search/list by default

### Changed
- Schema version updated to v13
- Added MCP tools for salience and context quality workflows
- Updated ROADMAP.md with completion status
- Updated README.md with new tool documentation

### Fixed
- Enabled Phase 1 cognitive memory tools in MCP router (were commented out)
- Fixed 6 compiler warnings (unused imports/variables)

## [0.2.0] - 2026-01-28

### Added - Memora Feature Parity

This release brings Engram to full feature parity with [Memora](https://github.com/limaronaldo/memora), adding 24 new MCP tools.

#### Batch Operations
- `memory_create_batch` - Create multiple memories in a single transaction
- `memory_delete_batch` - Delete multiple memories efficiently

#### Tag Utilities
- `memory_tags` - List all tags with usage counts and timestamps
- `memory_tag_hierarchy` - View tags as hierarchical tree (slash-separated paths)
- `memory_validate_tags` - Check tag consistency, find duplicates and orphans

#### Import/Export
- `memory_export` - Export memories to JSON format for backup/migration
- `memory_import` - Import memories from JSON with deduplication support

#### Maintenance Tools
- `memory_rebuild_embeddings` - Regenerate missing embeddings
- `memory_rebuild_crossrefs` - Rebuild cross-reference links

#### Special Memory Types
- `memory_create_section` - Create hierarchical section memories
- `memory_checkpoint` - Create session state checkpoints
- `memory_boost` - Temporarily increase memory importance

#### Event System
- `memory_events_poll` - Poll for change events (create, update, delete, etc.)
- `memory_events_clear` - Clean up old events
- New `memory_events` table for tracking all changes

#### Advanced Sync
- `sync_version` - Get current sync version and checksum
- `sync_delta` - Get changes since a specific version
- `sync_state` - Get/update per-agent sync state
- `sync_cleanup` - Clean up old sync data
- New `agent_sync_state` table for tracking agent sync progress

#### Multi-Agent Sharing
- `memory_share` - Share a memory with another agent
- `memory_shared_poll` - Poll for memories shared with this agent
- `memory_share_ack` - Acknowledge receipt of shared memory
- New `shared_memories` table for tracking shares

#### Search Variants
- `memory_search_by_identity` - Search by entity name or alias
- `memory_session_search` - Search within session transcript chunks

#### Image Handling
- `memory_upload_image` - Upload image file and attach to memory
- `memory_migrate_images` - Migrate base64 images to file storage
- New `image_storage` module for local file management

#### Content Utilities
- `memory_soft_trim` - Intelligent content truncation preserving context
- `memory_list_compact` - Compact memory listing with previews
- `memory_content_stats` - Get content statistics (words, sentences, etc.)
- New `content_utils` module for text processing

### Changed
- Schema version updated to 10
- Added `dirs` dependency for cross-platform data directories

### Documentation
- Added `IMPROVEMENTS.md` with detailed feature documentation
- Full comparison with Memora feature set

## [0.1.0] - 2025-01-23

### Added

#### Core Infrastructure
- SQLite storage with WAL mode for crash recovery
- Connection pooling with read/write separation
- Database migrations system
- Memory versioning and history tracking

#### Search
- Hybrid search combining BM25 keyword and vector semantic search
- BM25 full-text search with relevance scoring
- Vector similarity search using sqlite-vec
- Fuzzy search with typo tolerance (Levenshtein distance)
- Search result explanations
- Advanced metadata query syntax
- Aggregation queries (count, group by, date histograms)
- Adaptive search strategy selection

#### Embeddings
- TF-IDF embeddings (default, no external dependencies)
- OpenAI embeddings support
- Async embedding queue with batch processing
- Background embedding computation

#### Cloud Sync
- S3-compatible cloud storage (AWS S3, Cloudflare R2, MinIO)
- Background sync with debouncing
- AES-256 encryption for cloud storage
- Conflict resolution with three-way merge
- Cloud-safe storage mode

#### Authentication & Authorization
- Multi-user support with namespace isolation
- API key authentication
- Permission-based access control
- Audit logging

#### Knowledge Graph
- Automatic cross-reference discovery
- Confidence decay for stale relationships
- Rich relation metadata
- Point-in-time graph queries
- Graph visualization with vis.js
- DOT and GEXF export formats
- Community detection (label propagation)
- Graph statistics and centrality metrics

#### AI-Powered Features
- Smart memory suggestions from conversation context
- Automatic memory consolidation (duplicate detection)
- Memory quality scoring
- Natural language command parsing
- Auto-capture mode for proactive memory

#### Real-time
- WebSocket support for live updates

#### Protocol Support
- MCP (Model Context Protocol) server
- HTTP REST API
- CLI interface

### Security
- Encrypted cloud storage
- API key management
- Permission system

---

## Version History

- **0.24.1** - Patch release over 0.24.0: security advisories (`serde_json`, `lopdf`/`ttf-parser`, `tokenizers`/`paste`, `ed25519-dalek`, `url`, `chrono`/`duckdb` hygiene & governed renewal), `StorageLock` & runtime lifecycle hardening, watcher/sync reliability, and deduplication/global-checkpoint/decay/maintenance fixes
- **0.24.0** - Comprehensive improvement program (Waves 0–6): WAL/SQLite hardening, workspace authorization, zero-drift Python & TypeScript SDKs (0.7.0), RFCs 0009–0011, and read-path/entity extraction performance
- **0.23.0** - Dream Phase memory consolidation (RFC 0007), actionable retrieval digest (RFC 0008), MCP resource subscriptions, SSE streaming, and WebAssembly engine
- **0.22.0** - SDK/client consistency cleanup, release hygiene hardening, and
  docs consistency updates
- **0.21.2** - Release-note source control, release immutability guard, and public claims hygiene
- **0.21.1** - Release notes, public documentation claim hygiene, and docs/CI cleanup
- **0.21.0** - Lifecycle hooks wired into MCP server, Dream Phase, smart retrieval, and server build fixes
- **0.20.0** - Progressive MCP discovery, session handoff, markdown export, advanced filters, and SDK updates
- **0.19.0** - Multimodal memory support, media sync, and cross-modal image search
- **0.11.0** - Cognitive Evolution & Platform Excellence (Phases E-K), schema v30
- **0.8.1** - Reactive Infrastructure (Phase 11) — Emergent graph, document ingestion
- **0.7.0** - SSE Event Streaming, Agent Registry (Phase 11)
- **0.6.0** - MCP Modernization (Phase 10) — Resources, Prompts, HTTP transport
- **0.5.0** - Meilisearch Integration (Phase 7)
- **0.4.1** - Published as engram-core on crates.io
- **0.4.0** - Salience & Context Quality (Phases 8-9)
- **0.3.0** - Context Engineering Platform (Phases 1-5)
- **0.2.0** - Early feature parity milestone
- **0.1.0** - Initial release with full feature set

[0.24.1]: https://github.com/aiconnai/engram/compare/v0.24.0...v0.24.1
[0.24.0]: https://github.com/aiconnai/engram/compare/v0.21.2...v0.24.0
[0.23.0]: https://github.com/aiconnai/engram/compare/v0.22.0...v0.23.0
[0.22.0]: https://github.com/aiconnai/engram/compare/v0.21.2...v0.22.0
[0.21.2]: https://github.com/aiconnai/engram/compare/v0.21.1...v0.21.2
[0.21.1]: https://github.com/aiconnai/engram/compare/v0.21.0...v0.21.1
[0.21.0]: https://github.com/aiconnai/engram/compare/v0.20.0...v0.21.0
[0.20.0]: https://github.com/aiconnai/engram/compare/v0.19.0...v0.20.0
[0.19.0]: https://github.com/aiconnai/engram/compare/v0.11.0...v0.19.0
[0.11.0]: https://github.com/aiconnai/engram/compare/v0.8.1...v0.11.0
[0.8.1]: https://github.com/aiconnai/engram/compare/v0.7.0...v0.8.1
[0.7.0]: https://github.com/aiconnai/engram/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/aiconnai/engram/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/aiconnai/engram/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/aiconnai/engram/releases/tag/v0.4.1
[0.4.0]: https://github.com/aiconnai/engram/releases/tag/v0.4.0
[0.3.0]: https://github.com/aiconnai/engram/releases/tag/v0.3.0
[0.2.0]: https://github.com/aiconnai/engram/releases/tag/v0.2.0
[0.1.0]: https://github.com/aiconnai/engram/releases/tag/v0.1.0
