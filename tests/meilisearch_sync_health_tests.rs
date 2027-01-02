#![cfg(feature = "meilisearch")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use engram::storage::{
    DerivedIndexStatus, MeilisearchBackend, MeilisearchIndexer, SqliteBackend, StorageBackend,
};
use engram::types::{
    CreateMemoryInput, DedupMode, MemoryScope, MemoryTier, MemoryType, SearchOptions,
    StorageConfig, StorageMode,
};
use serde_json::{json, Value};

#[derive(Default)]
struct MockMeiliState {
    docs: HashMap<String, Value>,
    tasks: HashMap<u64, Value>,
    next_task_uid: u64,
    fail_next_delete: bool,
}

impl MockMeiliState {
    fn enqueue_done(&mut self) -> Value {
        self.next_task_uid += 1;
        let uid = self.next_task_uid;
        let task = json!({
            "uid": uid,
            "taskUid": uid,
            "indexUid": "memories",
            "status": "succeeded",
            "type": "documentAdditionOrUpdate",
            "details": {
                "receivedDocuments": 0,
                "indexedDocuments": 0
            },
            "duration": "PT0.001S",
            "enqueuedAt": "2026-12-29T00:00:00Z",
            "startedAt": "2026-12-29T00:00:00Z",
            "finishedAt": "2026-12-29T00:00:00Z"
        });
        self.tasks.insert(uid, task.clone());
        task
    }

    fn enqueue_failed_delete(&mut self) -> Value {
        self.next_task_uid += 1;
        let uid = self.next_task_uid;
        let task = json!({
            "uid": uid,
            "taskUid": uid,
            "indexUid": "memories",
            "status": "failed",
            "type": "documentDeletion",
            "details": {
                "providedIds": 1,
                "deletedDocuments": 0
            },
            "error": {
                "message": "simulated delete task failure",
                "code": "internal",
                "type": "internal",
                "link": "https://docs.meilisearch.com/errors#internal"
            },
            "duration": "PT0.001S",
            "enqueuedAt": "2026-12-29T00:00:00Z",
            "startedAt": "2026-12-29T00:00:00Z",
            "finishedAt": "2026-12-29T00:00:00Z"
        });
        self.tasks.insert(uid, task.clone());
        task
    }
}

async fn mock_health() -> Json<Value> {
    Json(json!({ "status": "available" }))
}

async fn mock_create_index(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
) -> (StatusCode, Json<Value>) {
    let task = state.lock().unwrap().enqueue_done();
    (StatusCode::ACCEPTED, Json(task))
}

async fn mock_get_task(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
    Path(uid): Path<u64>,
) -> (StatusCode, Json<Value>) {
    match state.lock().unwrap().tasks.get(&uid).cloned() {
        Some(t) => (StatusCode::OK, Json(t)),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "message": "task not found",
                "code": "task_not_found",
                "type": "invalid_request",
                "link": "https://docs.meilisearch.com/errors#task_not_found"
            })),
        ),
    }
}

async fn mock_settings_noop(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
) -> (StatusCode, Json<Value>) {
    let task = state.lock().unwrap().enqueue_done();
    (StatusCode::ACCEPTED, Json(task))
}

async fn mock_stats(State(state): State<Arc<Mutex<MockMeiliState>>>) -> Json<Value> {
    let count = state.lock().unwrap().docs.len();
    Json(json!({
        "numberOfDocuments": count,
        "numberOfEmbeddedDocuments": 0,
        "numberOfEmbeddings": 0,
        "rawDocumentDbSize": 0,
        "avgDocumentSize": 0,
        "isIndexing": false,
        "fieldDistribution": {}
    }))
}

async fn mock_add_documents(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut st = state.lock().unwrap();
    if let Some(arr) = payload.as_array() {
        for doc in arr {
            if let Some(id) = doc.get("id").and_then(|v| {
                v.as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_owned))
            }) {
                st.docs.insert(id, doc.clone());
            }
        }
    }
    let task = st.enqueue_done();
    (StatusCode::ACCEPTED, Json(task))
}

async fn mock_get_documents(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
    Query(params): Query<HashMap<String, String>>,
) -> Json<Value> {
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(20);
    let offset = params
        .get("offset")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let fields: Option<Vec<&str>> = params
        .get("fields")
        .map(|s| s.split(',').filter(|f| !f.is_empty()).collect());

    let st = state.lock().unwrap();
    let mut keys: Vec<String> = st.docs.keys().cloned().collect();
    keys.sort();
    let total = keys.len();

    let results: Vec<Value> = keys
        .into_iter()
        .skip(offset)
        .take(limit)
        .filter_map(|k| st.docs.get(&k).cloned())
        .map(|doc| match (&fields, doc) {
            (Some(fs), Value::Object(map)) => {
                let mut filtered = serde_json::Map::new();
                for f in fs {
                    if let Some(v) = map.get(*f) {
                        filtered.insert((*f).to_string(), v.clone());
                    }
                }
                Value::Object(filtered)
            }
            (_, other) => other,
        })
        .collect();

    Json(json!({
        "results": results,
        "offset": offset,
        "limit": limit,
        "total": total
    }))
}

async fn mock_delete_batch(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
    Json(ids): Json<Vec<Value>>,
) -> (StatusCode, Json<Value>) {
    let mut st = state.lock().unwrap();
    if st.fail_next_delete {
        st.fail_next_delete = false;
        let task = st.enqueue_failed_delete();
        return (StatusCode::ACCEPTED, Json(task));
    }
    for id in ids {
        let key = id
            .as_i64()
            .map(|n| n.to_string())
            .or_else(|| id.as_str().map(str::to_owned));
        if let Some(k) = key {
            st.docs.remove(&k);
        }
    }
    let task = st.enqueue_done();
    (StatusCode::ACCEPTED, Json(task))
}

async fn mock_delete_one(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let mut st = state.lock().unwrap();
    st.docs.remove(&id);
    let task = st.enqueue_done();
    (StatusCode::ACCEPTED, Json(task))
}

async fn mock_search(
    State(state): State<Arc<Mutex<MockMeiliState>>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let q = body
        .get("q")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    let filter = body.get("filter").and_then(|v| v.as_str()).unwrap_or("");
    let hits_per_page = body.get("hitsPerPage").and_then(|v| v.as_u64());
    let limit = hits_per_page
        .or_else(|| body.get("limit").and_then(|v| v.as_u64()))
        .unwrap_or(50) as usize;
    let st = state.lock().unwrap();
    let mut matched = Vec::new();
    for doc in st.docs.values() {
        let content = doc
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        if !q.is_empty() && !content.contains(&q) {
            continue;
        }
        if !mock_doc_matches_filter(doc, filter) {
            continue;
        }
        let mut hit = doc.clone();
        if let Some(obj) = hit.as_object_mut() {
            obj.insert("_rankingScore".to_string(), json!(1.0));
        }
        matched.push(hit);
    }
    let total = matched.len();
    let hits: Vec<Value> = matched.into_iter().take(limit).collect();
    if let Some(hpp) = hits_per_page {
        Json(json!({
            "hits": hits,
            "query": q,
            "processingTimeMs": 0,
            "hitsPerPage": hpp,
            "page": body.get("page").and_then(|v| v.as_u64()).unwrap_or(1),
            "totalHits": total,
            "totalPages": if hpp == 0 { 0 } else { total.div_ceil(hpp as usize) }
        }))
    } else {
        Json(json!({
            "hits": hits,
            "query": q,
            "processingTimeMs": 0,
            "limit": limit,
            "offset": 0,
            "estimatedTotalHits": total
        }))
    }
}

fn mock_doc_matches_filter(doc: &Value, filter: &str) -> bool {
    if filter.trim().is_empty() {
        return true;
    }
    for clause in filter.split(" AND ") {
        let clause = clause.trim();
        if clause == "lifecycle_state != \"archived\"" {
            let ls = doc
                .get("lifecycle_state")
                .and_then(|v| v.as_str())
                .unwrap_or("active");
            if ls == "archived" {
                return false;
            }
        } else if let Some(rest) = clause.strip_prefix("workspace = \"") {
            if let Some(expected_ws) = rest.strip_suffix('"') {
                let actual_ws = doc.get("workspace").and_then(|v| v.as_str()).unwrap_or("");
                if actual_ws != expected_ws {
                    return false;
                }
            }
        }
    }
    true
}

fn spawn_mock_meili() -> (
    String,
    Arc<Mutex<MockMeiliState>>,
    std::thread::JoinHandle<()>,
) {
    let state = Arc::new(Mutex::new(MockMeiliState::default()));
    let state_router = state.clone();
    let app = Router::new()
        .route("/health", get(mock_health))
        .route("/indexes", post(mock_create_index))
        .route("/tasks/:uid", get(mock_get_task))
        .route(
            "/indexes/memories/settings/filterable-attributes",
            put(mock_settings_noop),
        )
        .route(
            "/indexes/memories/settings/sortable-attributes",
            put(mock_settings_noop),
        )
        .route("/indexes/memories/stats", get(mock_stats))
        .route(
            "/indexes/memories/documents",
            get(mock_get_documents)
                .post(mock_add_documents)
                .put(mock_add_documents),
        )
        .route(
            "/indexes/memories/documents/delete-batch",
            post(mock_delete_batch),
        )
        .route("/indexes/memories/documents/:id", delete(mock_delete_one))
        .route("/indexes/memories/search", post(mock_search))
        .with_state(state_router);

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock meili");
    let addr = std_listener.local_addr().expect("mock local_addr");
    std_listener.set_nonblocking(true).expect("set_nonblocking");
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("mock tokio runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).expect("tokio listener");
            let _ = axum::serve(listener, app).await;
        });
    });

    (format!("http://{addr}"), state, handle)
}

fn make_sqlite_backend() -> (tempfile::TempDir, Arc<SqliteBackend>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = StorageConfig {
        db_path: dir.path().join("memories.db").to_string_lossy().to_string(),
        storage_mode: StorageMode::Local,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 100,
    };
    let backend = Arc::new(SqliteBackend::new(cfg).expect("sqlite backend"));
    (dir, backend)
}

fn input_with(content: &str, tier: MemoryTier, ttl_seconds: Option<i64>) -> CreateMemoryInput {
    CreateMemoryInput {
        content: content.to_string(),
        memory_type: MemoryType::Note,
        tags: vec!["meili-test".to_string()],
        metadata: HashMap::new(),
        importance: Some(0.5),
        scope: MemoryScope::Global,
        workspace: Some("default".to_string()),
        tier,
        defer_embedding: true,
        ttl_seconds,
        dedup_mode: DedupMode::Allow,
        dedup_threshold: None,
        event_time: None,
        event_duration_seconds: None,
        trigger_pattern: None,
        summary_of_id: None,
        media_url: None,
    }
}

#[test]
fn incremental_sync_removes_soft_deleted_memory_from_search() {
    let (url, _state, _handle) = spawn_mock_meili();
    let (_dir, sqlite) = make_sqlite_backend();
    let meili = Arc::new(MeilisearchBackend::new(&url, None).expect("meili backend"));
    let indexer = MeilisearchIndexer::new(sqlite.clone(), meili.clone(), 60);

    let keep = sqlite
        .create_memory(input_with(
            "alpha persistent memory",
            MemoryTier::Permanent,
            None,
        ))
        .unwrap();
    let remove = sqlite
        .create_memory(input_with(
            "beta temporary note",
            MemoryTier::Permanent,
            None,
        ))
        .unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(indexer.run_full_sync()).unwrap();

    assert_eq!(
        meili
            .search_memories("beta", SearchOptions::default())
            .unwrap()
            .len(),
        1
    );

    sqlite.delete_memory(remove.id).unwrap();
    rt.block_on(indexer.run_incremental_sync()).unwrap();

    let beta_hits = meili
        .search_memories("beta", SearchOptions::default())
        .unwrap();
    assert!(
        beta_hits.is_empty(),
        "soft-deleted memory must disappear from Meilisearch after incremental sync"
    );

    let alpha_hits = meili
        .search_memories("alpha", SearchOptions::default())
        .unwrap();
    assert_eq!(alpha_hits.len(), 1);
    assert_eq!(alpha_hits[0].memory.id, keep.id);
}

#[test]
fn expired_daily_memory_is_removed_by_incremental_and_full_sync() {
    let (url, state, _handle) = spawn_mock_meili();
    let (_dir, sqlite) = make_sqlite_backend();
    let meili = Arc::new(MeilisearchBackend::new(&url, None).expect("meili backend"));
    let indexer = MeilisearchIndexer::new(sqlite.clone(), meili.clone(), 60);

    let daily = sqlite
        .create_memory(input_with(
            "expiring daily memo",
            MemoryTier::Daily,
            Some(3600),
        ))
        .unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(indexer.run_full_sync()).unwrap();
    assert!(state
        .lock()
        .unwrap()
        .docs
        .contains_key(&daily.id.to_string()));

    // Force expiration in SQLite in the past.
    sqlite
        .storage()
        .with_connection(|conn| {
            conn.execute(
                "UPDATE memories SET expires_at = '2020-01-01T00:00:00Z' WHERE id = ?1",
                rusqlite::params![daily.id],
            )?;
            Ok(())
        })
        .unwrap();

    rt.block_on(indexer.run_incremental_sync()).unwrap();
    assert!(
        !state
            .lock()
            .unwrap()
            .docs
            .contains_key(&daily.id.to_string()),
        "expired daily memory must be deleted on incremental sync"
    );

    // Re-insert directly into mock Meilisearch and verify full sync reconciles it away too.
    state.lock().unwrap().docs.insert(
        daily.id.to_string(),
        json!({"id": daily.id, "content": "stale"}),
    );
    rt.block_on(indexer.run_full_sync()).unwrap();
    assert!(
        !state
            .lock()
            .unwrap()
            .docs
            .contains_key(&daily.id.to_string()),
        "expired daily memory must be deleted on full sync"
    );
}

#[test]
fn full_sync_removes_orphan_documents_missing_from_sqlite() {
    let (url, state, _handle) = spawn_mock_meili();
    let (_dir, sqlite) = make_sqlite_backend();
    let meili = Arc::new(MeilisearchBackend::new(&url, None).expect("meili backend"));
    let indexer = MeilisearchIndexer::new(sqlite.clone(), meili.clone(), 60);

    let live = sqlite
        .create_memory(input_with("live memory", MemoryTier::Permanent, None))
        .unwrap();
    state.lock().unwrap().docs.insert(
        "99999".to_string(),
        json!({"id": 99999, "content": "orphan ghost"}),
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(indexer.run_full_sync()).unwrap();

    let st = state.lock().unwrap();
    assert!(st.docs.contains_key(&live.id.to_string()));
    assert!(
        !st.docs.contains_key("99999"),
        "orphan document absent from SQLite must be pruned by full sync"
    );
}

#[test]
fn health_check_reports_real_sqlite_drift_and_never_fabricates_source_count() {
    let (url, state, _handle) = spawn_mock_meili();
    let (_dir, sqlite) = make_sqlite_backend();
    let meili = Arc::new(MeilisearchBackend::new(&url, None).expect("meili backend"));
    let indexer = MeilisearchIndexer::new(sqlite.clone(), meili.clone(), 60);

    // 1. Synced (0 == 0)
    let h_synced = indexer.health_check().unwrap();
    assert!(h_synced.healthy);
    assert!(h_synced.error.is_none());
    let idx = &h_synced.derived_indexes[0];
    assert_eq!(idx.status, DerivedIndexStatus::Healthy);
    assert_eq!(idx.source_count, 0);
    assert_eq!(idx.indexed_count, 0);
    assert_eq!(
        idx.details.get("source_verified").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        idx.details.get("verification_mode").map(String::as_str),
        Some("count_parity")
    );

    // 2. Backlogged: 1 live in SQLite, 0 in Meilisearch
    sqlite
        .create_memory(input_with("pending doc", MemoryTier::Permanent, None))
        .unwrap();
    let h_backlogged = indexer.health_check().unwrap();
    assert!(!h_backlogged.healthy);
    assert!(h_backlogged.error.is_some());
    let idx = &h_backlogged.derived_indexes[0];
    assert_eq!(idx.status, DerivedIndexStatus::Backlogged);
    assert_eq!(idx.source_count, 1);
    assert_eq!(idx.indexed_count, 0);
    assert_eq!(idx.pending_count, 1);
    assert_eq!(idx.orphaned_count, 0);

    // 3. Degraded: 2 docs in Meilisearch, 1 live in SQLite
    state
        .lock()
        .unwrap()
        .docs
        .insert("1".to_string(), json!({"id": 1, "content": "a"}));
    state
        .lock()
        .unwrap()
        .docs
        .insert("2".to_string(), json!({"id": 2, "content": "orphan"}));
    let h_degraded = indexer.health_check().unwrap();
    assert!(!h_degraded.healthy);
    assert!(h_degraded.error.is_some());
    let idx = &h_degraded.derived_indexes[0];
    assert_eq!(idx.status, DerivedIndexStatus::Degraded);
    assert_eq!(idx.source_count, 1);
    assert_eq!(idx.indexed_count, 2);
    assert_eq!(idx.pending_count, 0);
    assert_eq!(idx.orphaned_count, 1);

    // 4. Isolated MeilisearchBackend::health_check() never fabricates source_count == num_docs
    let h_isolated = meili.health_check().unwrap();
    assert!(h_isolated.healthy);
    assert!(h_isolated.error.is_none());
    let idx = &h_isolated.derived_indexes[0];
    assert_eq!(idx.source_count, 0);
    assert_eq!(idx.indexed_count, 2);
    assert_eq!(
        idx.details.get("source_verified").map(String::as_str),
        Some("false")
    );
    assert_eq!(
        idx.details.get("drift_unknown").map(String::as_str),
        Some("true")
    );
}

#[test]
fn incremental_sync_propagates_sqlite_datetime_now_soft_delete() {
    let (url, state, _handle) = spawn_mock_meili();
    let (_dir, sqlite) = make_sqlite_backend();
    let meili = Arc::new(MeilisearchBackend::new(&url, None).expect("meili backend"));
    let indexer = MeilisearchIndexer::new(sqlite.clone(), meili, 60);

    let session_chunk = sqlite
        .create_memory(input_with(
            "session chunk deleted via datetime('now')",
            MemoryTier::Permanent,
            None,
        ))
        .unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(indexer.run_full_sync()).unwrap();
    assert!(state
        .lock()
        .unwrap()
        .docs
        .contains_key(&session_chunk.id.to_string()));

    // Matches `src/intelligence/session_indexing.rs::delete_session`.
    sqlite
        .storage()
        .with_connection(|conn| {
            conn.execute(
                "UPDATE memories SET valid_to = datetime('now') WHERE id = ?1",
                rusqlite::params![session_chunk.id],
            )?;
            Ok(())
        })
        .unwrap();

    rt.block_on(indexer.run_incremental_sync()).unwrap();
    assert!(
        !state
            .lock()
            .unwrap()
            .docs
            .contains_key(&session_chunk.id.to_string()),
        "soft-delete written with SQLite datetime('now') must be removed by incremental sync"
    );
}

#[test]
fn failed_delete_task_returns_error_and_preserves_watermark_for_retry() {
    let (url, state, _handle) = spawn_mock_meili();
    let (_dir, sqlite) = make_sqlite_backend();
    let meili = Arc::new(MeilisearchBackend::new(&url, None).expect("meili backend"));
    let indexer = MeilisearchIndexer::new(sqlite.clone(), meili, 60);

    let doc = sqlite
        .create_memory(input_with("retry delete doc", MemoryTier::Permanent, None))
        .unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(indexer.run_full_sync()).unwrap();
    assert!(state.lock().unwrap().docs.contains_key(&doc.id.to_string()));

    sqlite.delete_memory(doc.id).unwrap();
    state.lock().unwrap().fail_next_delete = true;

    let err = rt
        .block_on(indexer.run_incremental_sync())
        .expect_err("failed Meilisearch delete task must return Err");
    assert!(
        err.to_string().contains("did not succeed"),
        "unexpected error message: {err}"
    );
    assert!(
        state.lock().unwrap().docs.contains_key(&doc.id.to_string()),
        "doc must still exist in mock after failed delete task"
    );

    // Wait past the 1-second overlap window to prove the watermark did NOT advance on failure.
    std::thread::sleep(std::time::Duration::from_millis(2100));

    rt.block_on(indexer.run_incremental_sync()).unwrap();
    assert!(
        !state.lock().unwrap().docs.contains_key(&doc.id.to_string()),
        "retry after failed delete task must still observe and remove the soft-deleted doc"
    );
}

#[test]
fn count_memories_applies_list_options_workspace_and_archive_filters() {
    use engram::types::ListOptions;

    let (url, state, _handle) = spawn_mock_meili();
    let meili = MeilisearchBackend::new(&url, None).expect("meili backend");
    {
        let mut st = state.lock().unwrap();
        st.docs.insert(
            "1".into(),
            json!({"id": 1, "content": "a1", "workspace": "tenant-a", "lifecycle_state": "active"}),
        );
        st.docs.insert(
            "2".into(),
            json!({"id": 2, "content": "a2", "workspace": "tenant-a", "lifecycle_state": "active"}),
        );
        st.docs.insert(
            "3".into(),
            json!({"id": 3, "content": "a3", "workspace": "tenant-a", "lifecycle_state": "archived"}),
        );
        st.docs.insert(
            "4".into(),
            json!({"id": 4, "content": "b1", "workspace": "tenant-b", "lifecycle_state": "active"}),
        );
    }

    assert_eq!(
        meili
            .count_memories(ListOptions {
                workspace: Some("tenant-a".into()),
                ..Default::default()
            })
            .expect("count tenant-a active"),
        2,
        "count_memories must filter by workspace and exclude archived by default"
    );
    assert_eq!(
        meili
            .count_memories(ListOptions {
                workspace: Some("tenant-a".into()),
                include_archived: true,
                ..Default::default()
            })
            .expect("count tenant-a all"),
        3
    );
    assert_eq!(
        meili
            .count_memories(ListOptions {
                workspace: Some("tenant-b".into()),
                ..Default::default()
            })
            .expect("count tenant-b active"),
        1
    );
}
