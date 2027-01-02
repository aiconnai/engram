//! C7: `memory_create` / `memory_create_batch` keep the embedding row, the
//! `has_embedding` flag, the queue job and the vector index coherent, including
//! when the provider or a local write fails after the memory has committed.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use super::{memory_create, memory_create_batch};
use crate::embedding::{drain_pending_embeddings, Embedder, EmbeddingCache, TfIdfEmbedder};
use crate::error::{EngramError, Result};
use crate::mcp::handlers::HandlerContext;
use crate::search::{
    AdaptiveCacheConfig, CacheFilterParams, FuzzyEngine, SearchConfig, SearchResultCache,
};
use crate::storage::{health_check_storage, DerivedIndexHealth, DerivedIndexStatus, Storage};

const DIMS: usize = 8;

/// Deterministic embedder whose provider can be switched off to simulate an outage.
struct SwitchableEmbedder {
    inner: TfIdfEmbedder,
    down: AtomicBool,
    calls: AtomicUsize,
}

impl SwitchableEmbedder {
    fn new() -> Self {
        Self {
            inner: TfIdfEmbedder::new(DIMS),
            down: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
        }
    }

    fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }
}

impl Embedder for SwitchableEmbedder {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err(EngramError::Embedding("provider outage".to_string()));
        }
        self.inner.embed(text)
    }

    fn dimensions(&self) -> usize {
        DIMS
    }

    fn model_name(&self) -> &str {
        "switchable-test"
    }
}

fn make_ctx(embedder: Arc<SwitchableEmbedder>) -> HandlerContext {
    make_ctx_with(embedder, true)
}

fn make_ctx_with(embedder: Arc<SwitchableEmbedder>, hnsw_enabled: bool) -> HandlerContext {
    make_ctx_with_storage(
        embedder,
        hnsw_enabled,
        Storage::open_in_memory().expect("in-memory storage"),
    )
}

fn make_ctx_with_storage(
    embedder: Arc<SwitchableEmbedder>,
    hnsw_enabled: bool,
    storage: Storage,
) -> HandlerContext {
    HandlerContext {
        storage,
        embedder: embedder.clone(),
        fuzzy_engine: Arc::new(Mutex::new(FuzzyEngine::new())),
        search_config: SearchConfig {
            hnsw_enabled,
            ..SearchConfig::default()
        },
        realtime: None,
        embedding_cache: Arc::new(EmbeddingCache::default()),
        search_cache: Arc::new(SearchResultCache::new(AdaptiveCacheConfig::default())),
        hnsw_index: Arc::new(parking_lot::RwLock::new(crate::search::HnswIndex::new(
            crate::search::HnswConfig::new(DIMS, crate::search::VectorMetric::Cosine),
        ))),
        #[cfg(feature = "meilisearch")]
        meili: None,
        #[cfg(feature = "meilisearch")]
        meili_indexer: None,
        #[cfg(feature = "meilisearch")]
        meili_sync_interval: 60,
        #[cfg(feature = "langfuse")]
        langfuse_runtime: Arc::new(tokio::runtime::Runtime::new().expect("langfuse runtime")),
        progress_reporter: None,
        principal: None,
    }
}

/// (embedding rows, flag, job status) for one memory.
fn coherence(ctx: &HandlerContext, id: i64) -> (i64, i64, Option<String>) {
    ctx.storage
        .with_connection(|conn| {
            let rows = conn.query_row(
                "SELECT COUNT(*) FROM embeddings WHERE memory_id = ?",
                params![id],
                |r| r.get(0),
            )?;
            let flag = conn.query_row(
                "SELECT has_embedding FROM memories WHERE id = ?",
                params![id],
                |r| r.get(0),
            )?;
            let job = conn
                .query_row(
                    "SELECT status FROM embedding_queue WHERE memory_id = ?",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok((rows, flag, job))
        })
        .expect("coherence readback")
}

fn count(ctx: &HandlerContext, sql: &str) -> i64 {
    ctx.storage
        .with_connection(|conn| Ok(conn.query_row(sql, [], |r| r.get(0))?))
        .expect("count")
}

fn embeddings_health(ctx: &HandlerContext) -> DerivedIndexHealth {
    health_check_storage(&ctx.storage)
        .expect("health")
        .derived_indexes
        .into_iter()
        .find(|index| index.name == "embeddings")
        .expect("embeddings health")
}

fn create(ctx: &HandlerContext, content: &str, extra: Value) -> Value {
    let mut params = json!({"content": content, "memory_type": "note"});
    if let (Some(base), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
        base.extend(extra.clone());
    }
    memory_create(ctx, params)
}

#[test]
fn immediate_create_with_provider_outage_leaves_explicit_pending_job_then_converges() {
    let embedder = Arc::new(SwitchableEmbedder::new());
    let ctx = make_ctx(embedder.clone());
    embedder.set_down(true);

    let created = create(&ctx, "provider is down at create time", json!({}));
    let id = created["id"].as_i64().expect("memory is created durably");

    // Not a silent success: no embedding, no flag, an explicit pending job, a
    // backlog in health, and nothing in the vector index.
    assert_eq!(coherence(&ctx, id), (0, 0, Some("pending".to_string())));
    assert_eq!(
        embeddings_health(&ctx).status,
        DerivedIndexStatus::Backlogged
    );
    assert!(ctx.hnsw_index.read().is_empty());

    // Provider recovers; the worker drains the pending job.
    embedder.set_down(false);
    assert_eq!(
        drain_pending_embeddings(&ctx.storage, ctx.embedder.as_ref(), 10).unwrap(),
        1
    );
    assert_eq!(coherence(&ctx, id), (1, 1, Some("complete".to_string())));
    assert_eq!(embeddings_health(&ctx).status, DerivedIndexStatus::Healthy);
}

#[test]
fn immediate_create_with_failed_persistence_does_not_report_or_index_an_embedding() {
    let embedder = Arc::new(SwitchableEmbedder::new());
    let ctx = make_ctx(embedder);
    ctx.storage
        .with_connection(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER inject_flag_failure BEFORE UPDATE OF has_embedding ON memories
                 WHEN NEW.has_embedding = 1
                 BEGIN SELECT RAISE(ABORT, 'injected flag failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    let created = create(&ctx, "flag write fails after the row write", json!({}));
    let id = created["id"].as_i64().expect("memory itself is durable");

    // The row write is rolled back together with the failed flag write, the job
    // stays pending (explicit, retryable) and the vector index is not touched.
    assert_eq!(coherence(&ctx, id), (0, 0, Some("pending".to_string())));
    assert!(
        ctx.hnsw_index.read().is_empty(),
        "an embedding that was not persisted must not enter the vector index"
    );
    assert_eq!(
        embeddings_health(&ctx).status,
        DerivedIndexStatus::Backlogged
    );
}

#[test]
fn deferred_create_enqueue_is_atomic_with_the_memory_insert() {
    let embedder = Arc::new(SwitchableEmbedder::new());
    let ctx = make_ctx(embedder);
    ctx.storage
        .with_connection(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER inject_enqueue_failure BEFORE INSERT ON embedding_queue
                 BEGIN SELECT RAISE(ABORT, 'injected enqueue failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    let result = create(&ctx, "enqueue fails", json!({"defer_embedding": true}));

    assert!(result.get("error").is_some(), "create must fail: {result}");
    assert_eq!(
        count(&ctx, "SELECT COUNT(*) FROM memories"),
        0,
        "a failed enqueue must not leave a memory that no job will ever embed"
    );
}

#[test]
fn skip_dedup_of_an_embedded_memory_creates_no_second_row_or_job() {
    let embedder = Arc::new(SwitchableEmbedder::new());
    let ctx = make_ctx(embedder);

    let first = create(&ctx, "idempotent content", json!({}));
    let id = first["id"].as_i64().unwrap();
    let again = create(
        &ctx,
        "idempotent content",
        json!({"dedup_mode": "skip", "defer_embedding": true}),
    );

    assert_eq!(again["id"].as_i64(), Some(id));
    assert_eq!(coherence(&ctx, id), (1, 1, Some("complete".to_string())));
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM embedding_queue"), 1);
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM embeddings"), 1);
}

#[test]
fn semantic_provider_outage_falls_back_to_exact_dedup() {
    let embedder = Arc::new(SwitchableEmbedder::new());
    let ctx = make_ctx(embedder.clone());
    let id = create(&ctx, "existing result", json!({}))["id"]
        .as_i64()
        .unwrap();
    embedder.set_down(true);

    let skip = create(
        &ctx,
        "  EXISTING result ",
        json!({"dedup_mode": "skip", "dedup_threshold": 0.5}),
    );
    assert_eq!(skip["id"], id);
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM memories"), 1);
    assert_eq!(coherence(&ctx, id), (1, 1, Some("complete".to_string())));
}

#[test]
fn semantic_database_read_failure_does_not_fall_back_to_insert() {
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let id = create(&ctx, "corrupted similarity target", json!({}))["id"]
        .as_i64()
        .unwrap();
    ctx.storage
        .with_connection(|conn| {
            conn.execute("UPDATE memories SET content = x'ff' WHERE id = ?", [id])?;
            Ok(())
        })
        .unwrap();

    let failed = create(
        &ctx,
        "different content would bypass the exact lookup",
        json!({"dedup_mode": "merge", "dedup_threshold": 0.5}),
    );
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|error| error.contains("Database error")),
        "{failed}"
    );
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM memories"), 1);
}

#[test]
fn batch_create_completes_jobs_and_survives_provider_outage() {
    let embedder = Arc::new(SwitchableEmbedder::new());
    let ctx = make_ctx(embedder.clone());

    let ok = memory_create_batch(
        &ctx,
        json!({"memories": [
            {"content": "batch one", "memory_type": "note"},
            {"content": "batch two", "memory_type": "note", "defer_embedding": true}
        ]}),
    );
    let ids: Vec<i64> = ok["created"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    // Immediate item is embedded and completed; deferred item waits in the queue.
    assert_eq!(
        coherence(&ctx, ids[0]),
        (1, 1, Some("complete".to_string()))
    );
    assert_eq!(coherence(&ctx, ids[1]), (0, 0, Some("pending".to_string())));

    embedder.set_down(true);
    let down = memory_create_batch(
        &ctx,
        json!({"memories": [{"content": "batch three", "memory_type": "note"}]}),
    );
    let down_id = down["created"][0]["id"].as_i64().unwrap();
    assert_eq!(
        coherence(&ctx, down_id),
        (0, 0, Some("pending".to_string()))
    );

    embedder.set_down(false);
    assert_eq!(
        drain_pending_embeddings(&ctx.storage, ctx.embedder.as_ref(), 10).unwrap(),
        2
    );
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM embeddings"), 3);
    assert_eq!(
        count(
            &ctx,
            "SELECT COUNT(*) FROM memories WHERE has_embedding = 1"
        ),
        3
    );
    assert_eq!(embeddings_health(&ctx).status, DerivedIndexStatus::Healthy);
}

#[test]
fn batch_dedup_only_processes_embedding_for_items_that_inserted() {
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    // The storage API can create an unembedded memory without owning a queue
    // job. Dedup reuse/merge must not enqueue or embed that pre-existing row.
    let existing = ctx
        .storage
        .with_transaction(|conn| {
            crate::storage::create_memory(
                conn,
                &crate::types::CreateMemoryInput {
                    content: "jobless pre-existing memory".to_string(),
                    defer_embedding: true,
                    ..Default::default()
                },
            )
        })
        .unwrap();
    let skip_only = create(
        &ctx,
        "another pre-existing memory",
        json!({"workspace": "skip-only", "defer_embedding": true}),
    );
    let skip_only_id = skip_only["id"].as_i64().unwrap();

    let filters = ["default", "created", "skip-only"].map(|workspace| CacheFilterParams {
        workspace: Some(workspace.to_string()),
        tags: Some(vec!["merged".to_string()]),
        ..Default::default()
    });
    for filter in &filters {
        ctx.search_cache
            .put("batch cache probe", None, filter.clone(), vec![]);
    }

    let batch = memory_create_batch(
        &ctx,
        json!({"memories": [
            {"content": "jobless pre-existing memory", "dedup_mode": "skip", "defer_embedding": true},
            {"content": "jobless pre-existing memory", "dedup_mode": "merge", "tags": ["merged"]},
            {"content": "deferred batch insert", "workspace": "created", "defer_embedding": true},
            {"content": "deferred batch insert", "workspace": "created", "dedup_mode": "skip"},
            {"content": "immediate batch insert", "workspace": "created"},
            {"content": "immediate batch insert", "workspace": "created", "dedup_mode": "skip", "defer_embedding": true},
            {"content": "another pre-existing memory", "workspace": "skip-only", "dedup_mode": "skip"}
        ]}),
    );

    // Keep the existing batch response: successful skip and merge items still
    // appear as accepted entries, including repeated IDs in insertion order.
    assert_eq!(batch["total_created"], 7);
    assert_eq!(batch["total_failed"], 0);
    let ids: Vec<_> = batch["created"]
        .as_array()
        .unwrap()
        .iter()
        .map(|memory| memory["id"].as_i64().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            existing.id,
            existing.id,
            ids[2],
            ids[2],
            ids[4],
            ids[4],
            skip_only_id
        ]
    );
    assert_eq!(batch["created"][1]["tags"], json!(["merged"]));
    assert_eq!(coherence(&ctx, existing.id), (0, 0, None));
    assert_eq!(coherence(&ctx, ids[2]), (0, 0, Some("pending".to_string())));
    assert_eq!(
        coherence(&ctx, ids[4]),
        (1, 1, Some("complete".to_string()))
    );
    let cached = filters.map(|filter| ctx.search_cache.get_exact("batch cache probe", &filter));
    assert_eq!(cached.map(|result| result.is_some()), [false, false, true]);
}

// Separate SQLite opens and indexes model two processes sharing a WAL DB.
fn peer_contexts() -> (
    tempfile::TempDir,
    Arc<SwitchableEmbedder>,
    HandlerContext,
    HandlerContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("peer.db");
    let config: crate::types::StorageConfig =
        serde_json::from_value(json!({"db_path": path, "auto_sync": false})).unwrap();
    let embedder = Arc::new(SwitchableEmbedder::new());
    let reader = make_ctx_with_storage(
        embedder.clone(),
        true,
        Storage::open(config.clone()).unwrap(),
    );
    let peer = make_ctx_with_storage(
        Arc::new(SwitchableEmbedder::new()),
        true,
        Storage::open(config).unwrap(),
    );
    (dir, embedder, reader, peer)
}

#[test]
fn deferred_exact_skip_recovers_peer_hnsw_only_when_needed() {
    deferred_exact_dedup_recovers_peer_hnsw("skip");
}

#[test]
fn deferred_exact_merge_recovers_peer_hnsw_with_update_only_effects() {
    deferred_exact_dedup_recovers_peer_hnsw("merge");
}

fn deferred_exact_dedup_recovers_peer_hnsw(mode: &str) {
    use crate::mcp::handlers::search::memory_search;
    use crate::realtime::{EventType, RealtimeManager};

    let (_dir, embedder, mut ctx, peer) = peer_contexts();
    let realtime = RealtimeManager::new();
    ctx.realtime = Some(realtime.clone());
    let anchor = create(&ctx, "shared search anchor", json!({}))["id"]
        .as_i64()
        .unwrap();
    let content = "shared search target from peer";
    let target = create(&peer, content, json!({}))["id"].as_i64().unwrap();
    assert!(ctx.hnsw_index.read().contains(&anchor));
    assert!(!ctx.hnsw_index.read().contains(&target));

    // Signed TF-IDF hashing can yield negative similarity even for related
    // text in this small test dimension. Keep the anchor eligible regardless.
    let args = json!({"query": content, "workspace": "default", "strategy": "semantic", "rerank": false, "min_score": -1.0});
    let before = memory_search(&ctx, args.clone());
    assert_eq!(before.as_array().unwrap().len(), 1, "{before}");
    assert_eq!(before[0]["memory"]["id"], anchor);
    let hits = ctx.search_cache.stats().exact_hits;
    assert_eq!(memory_search(&ctx, args.clone()), before);
    assert_eq!(ctx.search_cache.stats().exact_hits, hits + 1);

    let dedup = json!({"dedup_mode": mode, "defer_embedding": true, "tags": ["second"]});
    let before_calls = embedder.calls.load(Ordering::SeqCst);
    let updated = create(&ctx, content, dedup.clone());
    assert_eq!(updated["id"], target, "{updated}");
    assert_eq!(embedder.calls.load(Ordering::SeqCst), before_calls);
    assert_eq!(
        coherence(&ctx, target),
        (1, 1, Some("complete".to_string()))
    );
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM memories"), 2);
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM embedding_queue"), 2);
    assert_eq!(
        count(
            &ctx,
            "SELECT COUNT(*) FROM enrichment_events WHERE event_type='memory_created'"
        ),
        2
    );
    let merged = mode == "merge";
    assert_eq!(
        count(
            &ctx,
            "SELECT COUNT(*) FROM enrichment_events WHERE event_type='memory_updated'"
        ),
        i64::from(merged)
    );
    assert_eq!(
        count(&ctx, "SELECT COUNT(*) FROM memory_versions"),
        2 + i64::from(merged)
    );
    let events = realtime.get_events_after(0);
    assert_eq!(events.len(), 1 + usize::from(merged));
    if merged {
        assert_eq!(events[1].event_type, EventType::MemoryUpdated);
        assert_eq!(events[1].memory_id, Some(target));
    }

    let after = memory_search(&ctx, args.clone());
    assert!(
        after
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["memory"]["id"] == target),
        "recovered search should include the peer's target: {after}"
    );
    assert!(ctx.hnsw_index.read().contains(&target));
    if !merged {
        let hits = ctx.search_cache.stats().exact_hits;
        let calls = embedder.calls.load(Ordering::SeqCst);
        assert_eq!(create(&ctx, content, dedup)["id"], target);
        assert_eq!(memory_search(&ctx, args), after);
        assert_eq!(ctx.search_cache.stats().exact_hits, hits + 1);
        assert_eq!(embedder.calls.load(Ordering::SeqCst), calls);
    }
}

#[test]
fn deferred_exact_skip_does_not_recover_an_old_embedding_for_pending_content() {
    use crate::embedding::persist_computed_embedding;

    let (_dir, _embedder, ctx, peer) = peer_contexts();
    let old_content = "before peer rewrite";
    let new_content = "after peer rewrite";
    let mut old = vec![0.0; DIMS];
    old[0] = 1.0;
    let mut updated = vec![0.0; DIMS];
    updated[1] = 1.0;
    let id = create(&ctx, old_content, json!({"defer_embedding": true}))["id"]
        .as_i64()
        .unwrap();
    assert!(ctx
        .storage
        .with_transaction(|conn| persist_computed_embedding(
            conn,
            id,
            old_content,
            &old,
            ctx.embedder.model_name()
        ))
        .unwrap());
    ctx.hnsw_index.write().insert(id, &old);
    let result = memory_update(&peer, json!({"id": id, "content": new_content}));
    assert_eq!(result["id"], id, "{result}");
    assert_eq!(coherence(&ctx, id), (1, 0, Some("pending".to_string())));
    let params = json!({"dedup_mode": "skip", "defer_embedding": true});

    // The old embedding is still in SQLite, but is invalid for the new content.
    assert!(ctx.hnsw_index.write().remove(&id));
    assert_eq!(create(&ctx, new_content, params.clone())["id"], id);
    assert!(!ctx.hnsw_index.read().contains(&id));

    // Another local index may not yet have removed its stale same-ID node.
    ctx.hnsw_index.write().insert(id, &old);
    assert!(peer
        .storage
        .with_transaction(|conn| persist_computed_embedding(
            conn,
            id,
            new_content,
            &updated,
            peer.embedder.model_name()
        ))
        .unwrap());
    assert_eq!(create(&ctx, new_content, params)["id"], id);
    let hits = ctx.hnsw_index.read().search(&updated, 5, None);
    assert!(
        hits.iter().any(|hit| hit.id == id && hit.similarity > 0.99),
        "{hits:?}"
    );
}

// --- Vector index stays in sync with delete / update -------------------------

use super::{memory_delete, memory_delete_batch, memory_update};

fn index_hits(ctx: &HandlerContext, id: i64) -> bool {
    let embedding = ctx
        .storage
        .with_connection(|conn| crate::embedding::get_embedding(conn, id))
        .expect("read embedding")
        .expect("embedding row");
    ctx.hnsw_index
        .read()
        .search(&embedding, 10, None)
        .iter()
        .any(|c| c.id == id)
}

#[test]
fn memory_delete_removes_the_memory_from_the_vector_index() {
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let id = create(&ctx, "delete me from the vector index", json!({}))["id"]
        .as_i64()
        .unwrap();
    assert!(ctx.hnsw_index.read().contains(&id));
    assert!(index_hits(&ctx, id));

    memory_delete(&ctx, json!({"id": id}));
    assert!(!ctx.hnsw_index.read().contains(&id));
    assert!(ctx
        .hnsw_index
        .read()
        .search(&[0.0; DIMS], 10, None)
        .is_empty());
}

#[test]
fn memory_delete_batch_removes_every_deleted_memory_from_the_vector_index() {
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let a = create(&ctx, "batch delete alpha", json!({}))["id"]
        .as_i64()
        .unwrap();
    let b = create(&ctx, "batch delete beta", json!({}))["id"]
        .as_i64()
        .unwrap();
    let keep = create(&ctx, "batch delete keeper", json!({}))["id"]
        .as_i64()
        .unwrap();

    memory_delete_batch(&ctx, json!({"ids": [a, b]}));
    let index = ctx.hnsw_index.read();
    assert!(!index.contains(&a) && !index.contains(&b));
    assert!(index.contains(&keep));
}

#[test]
fn memory_delete_batch_cannot_commit_an_item_reported_as_failed() {
    use crate::storage::queries::{get_memory_readonly, get_sync_delta};
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let keep = create(&ctx, "keep failed deletion", json!({}))["id"]
        .as_i64()
        .unwrap();
    let remove = create(&ctx, "valid deletion", json!({}))["id"]
        .as_i64()
        .unwrap();
    ctx.storage
        .with_connection(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_first_head BEFORE UPDATE ON sync_state
             WHEN (SELECT memory_id FROM memory_events ORDER BY id DESC LIMIT 1) =
                  (SELECT MIN(id) FROM memories)
             BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let result = memory_delete_batch(&ctx, json!({"ids": [keep, remove]}));
    assert_eq!(result["total_failed"], 1, "{result}");
    assert_eq!(result["deleted"], json!([remove]), "{result}");
    ctx.storage
        .with_connection(|conn| {
            assert_eq!(get_memory_readonly(conn, keep)?.id, keep);
            let page = get_sync_delta(conn, 2)?;
            assert_eq!(page.deleted, [remove]);
            assert_eq!(page.to_version, 3);
            Ok(())
        })
        .unwrap();
    assert!(ctx.hnsw_index.read().contains(&keep));
    assert!(!ctx.hnsw_index.read().contains(&remove));
}

#[test]
fn memory_delete_cascade_removes_the_chain_from_the_vector_index() {
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let id = create(&ctx, "cascade root", json!({}))["id"]
        .as_i64()
        .unwrap();
    memory_delete(&ctx, json!({"id": id, "cascade_chain": true}));
    assert!(!ctx.hnsw_index.read().contains(&id));
}

#[test]
fn content_update_drops_the_stale_vector_until_the_new_embedding_is_drained() {
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let id = create(&ctx, "original content before the edit", json!({}))["id"]
        .as_i64()
        .unwrap();
    assert!(ctx.hnsw_index.read().contains(&id));

    memory_update(
        &ctx,
        json!({"id": id, "content": "completely different words now"}),
    );
    assert!(
        !ctx.hnsw_index.read().contains(&id),
        "the stale vector must not be served after a content change"
    );

    // Metadata-only updates keep the (still valid) vector.
    let other = create(&ctx, "metadata only edit target", json!({}))["id"]
        .as_i64()
        .unwrap();
    memory_update(&ctx, json!({"id": other, "importance": 0.9}));
    assert!(ctx.hnsw_index.read().contains(&other));
}

#[test]
fn memory_create_does_not_populate_the_vector_index_when_hnsw_is_disabled() {
    let ctx = make_ctx_with(Arc::new(SwitchableEmbedder::new()), false);
    let id = create(&ctx, "hnsw is opt-in, do not index me", json!({}))["id"]
        .as_i64()
        .unwrap();
    // The embedding is still persisted for the exact SQLite scan ...
    let has_embedding: bool = ctx
        .storage
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT has_embedding FROM memories WHERE id = ?",
                params![id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(has_embedding);
    // ... but the in-memory HNSW index is left untouched.
    assert!(ctx.hnsw_index.read().is_empty());
}

#[test]
fn expiry_cleanup_refreshes_hot_search_and_vector_index_after_commit() {
    use crate::mcp::handlers::search::memory_search;

    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let created = create(
        &ctx,
        "ttlcleanup target",
        json!({"tier":"daily","ttl_seconds":3600}),
    );
    let id = created["id"].as_i64().unwrap();
    let args =
        json!({"query":"ttlcleanup", "workspace":"default", "strategy":"keyword", "rerank":false});
    let warm = memory_search(&ctx, args.clone());
    assert_eq!(warm[0]["memory"]["id"], id);
    assert!(ctx.hnsw_index.read().contains(&id));
    assert_eq!(super::cleanup_expired(&ctx, json!({}))["deleted"], 0);
    let hits = ctx.search_cache.stats().exact_hits;
    assert_eq!(memory_search(&ctx, args.clone()), warm);
    assert_eq!(ctx.search_cache.stats().exact_hits, hits + 1);
    ctx.storage
        .with_transaction(|conn| {
            conn.execute(
                "UPDATE memories SET expires_at='2000-01-01T00:00:00Z' WHERE id=?",
                [id],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(super::cleanup_expired(&ctx, json!({}))["deleted"], 1);
    assert_eq!(memory_search(&ctx, args.clone()), json!([]));
    assert!(!ctx.hnsw_index.read().contains(&id));
    let mut cold = args;
    cold["skip_cache"] = json!(true);
    assert_eq!(memory_search(&ctx, cold), json!([]));
}

#[test]
fn foreign_model_is_not_mirrored_on_deferred_dedup() {
    for mode in ["skip", "merge"] {
        let (_dir, _embedder, ctx, peer) = peer_contexts();
        let content = "same dimension different embedding model";
        let id = create(&peer, content, json!({}))["id"].as_i64().unwrap();
        peer.storage
            .with_connection(|conn| {
                assert_eq!(
                    conn.execute(
                        "UPDATE embeddings SET model='other-model' WHERE memory_id=?1",
                        [id]
                    )?,
                    1
                );
                Ok(())
            })
            .unwrap();
        assert!(!ctx.hnsw_index.read().contains(&id));
        let result = create(
            &ctx,
            content,
            json!({"dedup_mode":mode, "defer_embedding":true}),
        );
        assert_eq!(result["id"], id);
        assert!(!ctx.hnsw_index.read().contains(&id), "mode={mode}");
    }
}

#[test]
fn garden_evicts_merged_and_compressed_vectors_after_commit() {
    use crate::mcp::handlers::autonomous::{memory_garden, memory_garden_preview};
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let ids = [
        "summer afternoon garden celery tomato",
        "summer afternoon garden celery potato",
        &"long content ".repeat(400),
    ]
    .map(|text| {
        create(&ctx, text, json!({"importance":0.9}))["id"]
            .as_i64()
            .unwrap()
    });
    let preview = memory_garden_preview(&ctx, json!({}));
    assert!(preview.get("error").is_none(), "{preview}");
    // A failed event write rolls back the entire pass. Neither the survivor
    // nor the deleted source may be evicted before that commit succeeds.
    ctx.storage
        .with_connection(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER refuse_garden BEFORE INSERT ON memory_events
            WHEN json_extract(NEW.data, '$.action') = 'garden_delete'
            BEGIN SELECT RAISE(ABORT, 'rollback garden'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(memory_garden(&ctx, json!({"dry_run": false}))
        .get("error")
        .is_some());
    ctx.storage
        .with_connection(|conn| {
            conn.execute_batch("DROP TRIGGER refuse_garden")?;
            Ok(())
        })
        .unwrap();
    assert!(ids.iter().all(|id| ctx.hnsw_index.read().contains(id)));
    let report = memory_garden(&ctx, json!({"dry_run": false}));
    assert_eq!(report["memories_merged"], 1, "{report}");
    assert_eq!(report["memories_compressed"], 1, "{report}");
    assert!(ids.iter().all(|id| !ctx.hnsw_index.read().contains(id)));
}

#[test]
fn garden_late_eviction_keeps_the_completed_drain_vector() {
    use crate::mcp::handlers::autonomous::{memory_garden, refresh_garden_vectors};
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let id = create(
        &ctx,
        &"garden clipping ".repeat(400),
        json!({"importance":0.9}),
    )["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        memory_garden(&ctx, json!({"dry_run": false}))["memories_compressed"],
        1
    );
    // The drain commits and publishes before a delayed garden notification.
    crate::embedding::drain_pending_embeddings_observed(
        &ctx.storage,
        ctx.embedder.as_ref(),
        10,
        &|key, _| super::create::index_embedding(&ctx, key),
    )
    .unwrap();
    assert!(ctx.hnsw_index.read().contains(&id));
    refresh_garden_vectors(&ctx, &[id]);
    assert!(
        ctx.hnsw_index.read().contains(&id),
        "late eviction removed new vector"
    );
}

#[test]
fn garden_late_observer_cannot_republish_superseded_content() {
    use crate::mcp::handlers::autonomous::memory_garden;
    let ctx = make_ctx(Arc::new(SwitchableEmbedder::new()));
    let text = "garden clipping ".repeat(400);
    let id = create(&ctx, &text, json!({"importance":0.9}))["id"]
        .as_i64()
        .unwrap();
    assert!(ctx.hnsw_index.read().contains(&id));
    assert_eq!(
        memory_garden(&ctx, json!({"dry_run": false}))["memories_compressed"],
        1
    );
    // Delivery of the pre-garden callback after the new pending job exists.
    super::create::index_embedding(&ctx, id);
    assert!(
        !ctx.hnsw_index.read().contains(&id),
        "obsolete vector resurrected"
    );
}

#[test]
fn drain_publication_invalidates_cached_pending_misses() {
    use crate::mcp::handlers::search::memory_search;
    for enabled in [true, false] {
        let ctx = make_ctx_with(Arc::new(SwitchableEmbedder::new()), enabled);
        let text = "garden publication";
        let id = create(&ctx, text, json!({"defer_embedding":true}))["id"]
            .as_i64()
            .unwrap();
        let args = json!({"query":text,"workspace":"default","strategy":"semantic","rerank":false});
        assert_eq!(memory_search(&ctx, args.clone()), json!([]));
        let hits = ctx.search_cache.stats().exact_hits;
        assert_eq!(memory_search(&ctx, args.clone()), json!([]));
        assert_eq!(ctx.search_cache.stats().exact_hits, hits + 1);
        crate::embedding::drain_pending_embeddings_observed(
            &ctx.storage,
            ctx.embedder.as_ref(),
            10,
            &|key, _| {
                crate::search::hnsw_sync::publish_drained_embedding(
                    &ctx.storage,
                    enabled.then_some(ctx.hnsw_index.as_ref()),
                    &ctx.search_cache,
                    ctx.embedder.model_name(),
                    key,
                )
            },
        )
        .unwrap();
        let mut cold = args.clone();
        cold["skip_cache"] = json!(true);
        let fresh = memory_search(&ctx, cold);
        assert_eq!(fresh[0]["memory"]["id"], id, "{fresh}");
        assert_eq!(memory_search(&ctx, args), fresh, "hnsw={enabled}");
    }
}

#[test]
fn peer_model_replacement_is_excluded_from_graph_and_exact_fallback() {
    use crate::mcp::handlers::search::memory_search;
    let (_dir, _, mut ctx, peer) = peer_contexts();
    let text = "model boundary regression";
    let id = create(&ctx, text, json!({}))["id"].as_i64().unwrap();
    let args = json!({"query":text,"workspace":"default","strategy":"semantic","rerank":false,"skip_cache":true});
    assert_eq!(memory_search(&ctx, args.clone())[0]["memory"]["id"], id);
    assert!(ctx.hnsw_index.read().contains(&id));
    peer.storage
        .with_connection(|conn| {
            assert_eq!(
                conn.execute(
                    "UPDATE embeddings SET model='peer-model' WHERE memory_id=?",
                    [id]
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    for enabled in [true, false] {
        ctx.search_config.hnsw_enabled = enabled;
        assert_eq!(
            memory_search(&ctx, args.clone()),
            json!([]),
            "hnsw={enabled}"
        );
    }
}

#[test]
fn peer_completion_invalidates_linear_miss_on_deferred_skip() {
    use crate::mcp::handlers::search::memory_search;
    let (_dir, embedder, mut ctx, peer) = peer_contexts();
    ctx.search_config.hnsw_enabled = false;
    let text = "linear peer completion";
    let opts = json!({"dedup_mode":"skip","defer_embedding":true});
    let id = create(&ctx, text, opts.clone())["id"].as_i64().unwrap();
    let args = json!({"query":text,"workspace":"default","strategy":"semantic","rerank":false});
    assert_eq!(memory_search(&ctx, args.clone()), json!([]));
    let hits = ctx.search_cache.stats().exact_hits;
    assert_eq!(create(&ctx, text, opts.clone())["id"], id);
    assert_eq!(memory_search(&ctx, args.clone()), json!([]));
    assert_eq!(ctx.search_cache.stats().exact_hits, hits + 1);
    drain_pending_embeddings(&peer.storage, peer.embedder.as_ref(), 10).unwrap();
    let calls = embedder.calls.load(Ordering::SeqCst);
    assert_eq!(create(&ctx, text, opts)["id"], id);
    assert_eq!(embedder.calls.load(Ordering::SeqCst), calls);
    assert!(!ctx.hnsw_index.read().contains(&id));
    let hot = memory_search(&ctx, args.clone());
    let mut cold = args;
    cold["skip_cache"] = json!(true);
    let fresh = memory_search(&ctx, cold);
    assert_eq!(fresh[0]["memory"]["id"], id);
    assert_eq!(hot, fresh);
}

#[test]
fn deferred_skip_evicts_positive_cache_after_peer_invalidates_vector() {
    use crate::mcp::handlers::search::memory_search;
    for enabled in [true, false] {
        for rewrite in [false, true] {
            let (_dir, embedder, mut ctx, peer) = peer_contexts();
            ctx.search_config.hnsw_enabled = enabled;
            let text = "old peer cached semantic result";
            let id = create(&ctx, text, json!({}))["id"].as_i64().unwrap();
            let args =
                json!({"query":text,"workspace":"default","strategy":"semantic","rerank":false});
            let before = memory_search(&ctx, args.clone());
            assert_eq!(before[0]["memory"]["id"], id, "{before}");
            let hits = ctx.search_cache.stats().exact_hits;
            assert_eq!(memory_search(&ctx, args.clone()), before);
            assert_eq!(ctx.search_cache.stats().exact_hits, hits + 1);
            let current = if rewrite {
                let new = "peer rewrite awaiting fresh embedding";
                assert_eq!(
                    memory_update(&peer, json!({"id":id,"content":new}))["id"],
                    id
                );
                new
            } else {
                peer.storage
                    .with_connection(|conn| {
                        assert_eq!(
                            conn.execute(
                                "UPDATE embeddings SET model='peer-model' WHERE memory_id=?",
                                [id]
                            )?,
                            1
                        );
                        Ok(())
                    })
                    .unwrap();
                text
            };
            let calls = embedder.calls.load(Ordering::SeqCst);
            assert_eq!(
                create(
                    &ctx,
                    current,
                    json!({"dedup_mode":"skip","defer_embedding":true})
                )["id"],
                id
            );
            assert_eq!(embedder.calls.load(Ordering::SeqCst), calls);
            let hot = memory_search(&ctx, args.clone());
            let mut cold = args;
            cold["skip_cache"] = json!(true);
            let fresh = memory_search(&ctx, cold);
            assert_eq!(fresh, json!([]));
            assert_eq!(hot, fresh, "enabled={enabled} rewrite={rewrite}");
        }
    }
}

#[test]
fn peer_rewrite_invalidates_keyword_miss_with_or_without_deferred_skip() {
    use crate::mcp::handlers::search::memory_search;
    for skip in [true, false] {
        let (_dir, embedder, ctx, peer) = peer_contexts();
        let id = create(&ctx, "original unrelated record", json!({}))["id"]
            .as_i64()
            .unwrap();
        let args = json!({"query":"peerfreshword","workspace":"default","strategy":"keyword","rerank":false});
        assert_eq!(memory_search(&ctx, args.clone()), json!([]));
        let hits = ctx.search_cache.stats().exact_hits;
        assert_eq!(memory_search(&ctx, args.clone()), json!([]));
        assert_eq!(ctx.search_cache.stats().exact_hits, hits + 1);
        let current = "peerfreshword awaiting embedding";
        assert_eq!(
            memory_update(&peer, json!({"id":id,"content":current}))["id"],
            id
        );
        if skip {
            let calls = embedder.calls.load(Ordering::SeqCst);
            assert_eq!(
                create(
                    &ctx,
                    current,
                    json!({"dedup_mode":"skip","defer_embedding":true})
                )["id"],
                id
            );
            assert_eq!(embedder.calls.load(Ordering::SeqCst), calls);
        }
        let hot = memory_search(&ctx, args.clone());
        let mut cold = args;
        cold["skip_cache"] = json!(true);
        let fresh = memory_search(&ctx, cold);
        assert_eq!(fresh[0]["memory"]["id"], id, "{fresh}");
        assert_eq!(hot, fresh, "skip={skip}");
    }
}
